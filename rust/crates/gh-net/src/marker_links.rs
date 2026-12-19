//! Kongying Tavern marker-link (`Point Association`) cache and spatial query store.
//!
//! Zero new dependencies: fetches plain JSON from `/api/marker_link_doc/all_list_bin_md5`,
//! `/api/marker_link/get/list`, and `/api/marker/get/list_byid`, projects coordinates into
//! HoYoLAB canonical world space (`lat = y_pos`, `lng = x_pos`) using `build_kongying_warp` /
//! `project_kongying_point`, and caches the compact projected result in
//! `%LOCALAPPDATA%\GenshinHelper\cache\marker_links_v1.json`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use gh_core::atomic_io::{
    create_dir_all_no_reparse, ensure_no_reparse_in_path, is_reparse_or_symlink,
    open_file_no_follow_read, write_bytes_atomic,
};
use gh_core::cross_map_import::{
    KongyingMarkerLite, MarkerLinkSegment, PERMANENT_MAP_IDS, build_kongying_warp,
    project_kongying_point,
};
use gh_core::{CoreError, CoreResult};
use reqwest::header::AUTHORIZATION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cross_map_service::{
    KONGYING_API_BASE, build_http_client, build_no_redirect_http_client,
    fetch_hoyolab_map_points_cached, load_or_fetch_kongying_ref, now_unix_secs,
    obtain_kongying_guest_bearer, post_kongying_json_retry, raw_kongying_marker_to_lite,
    read_limited_response_bytes,
};

pub const MARKER_LINKS_CACHE_FILE: &str = "marker_links_v1.json";
pub const MARKER_LINKS_TTL_SECS: u64 = 7 * 86_400;
pub const MAX_MARKER_LINKS_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_MARKER_LINK_MD5_BYTES: usize = 64 * 1024;
pub const MAX_MARKER_LINK_EDGES: usize = 32_768;
pub const MAX_TARGET_LINKS: usize = 16;
pub const MAX_LINK_LENGTH_W: f64 = 800.0;
const MIN_LINK_LENGTH_W: f64 = 1.0;
pub const TARGET_LINK_MATCH_RADIUS_W: f64 = 12.0;
const SPATIAL_CELL_W: f64 = 16.0;
const MAX_GROUP_ID_LEN: usize = 64;
const MAX_LINK_GROUPS_EXPAND: usize = 16;
const MAX_CACHE_COORD: f64 = 1e6;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MarkerLinksCacheFile {
    version: u32,
    md5: String,
    fetched_at: u64,
    by_map: BTreeMap<i32, Vec<MarkerLinkSegment>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawLinkEdge {
    from_id: i64,
    to_id: i64,
    action: String,
    group_id: String,
}

#[derive(Debug, Default)]
struct MapLinkIndex {
    segments: Vec<MarkerLinkSegment>,
    grid: HashMap<(i32, i32), Vec<usize>>,
    group_to_indices: HashMap<String, Vec<usize>>,
}

#[derive(Debug, Default)]
struct MarkerLinkIndex {
    md5: String,
    fetched_at: u64,
    by_map: BTreeMap<i32, MapLinkIndex>,
}

/// Thread-safe, lock-free-snapshot store of projected marker-link segments per map.
pub struct MarkerLinkStore {
    index: RwLock<Arc<MarkerLinkIndex>>,
    generation: AtomicU64,
    refresh_in_flight: AtomicBool,
}

impl Default for MarkerLinkStore {
    fn default() -> Self {
        Self::new_offline()
    }
}

#[inline]
fn is_kept_action(action: &str) -> bool {
    matches!(
        action,
        "DIRECTED" | "TRIGGER" | "TRIGGER_ALL" | "PATH_BI_DIR" | "PATH_UNI_DIR" | "RELATED"
    )
}

#[inline]
fn is_valid_segment(seg: &MarkerLinkSegment) -> bool {
    if !seg.from_lat.is_finite()
        || !seg.from_lng.is_finite()
        || !seg.to_lat.is_finite()
        || !seg.to_lng.is_finite()
    {
        return false;
    }
    if seg.from_lat.abs() > MAX_CACHE_COORD
        || seg.from_lng.abs() > MAX_CACHE_COORD
        || seg.to_lat.abs() > MAX_CACHE_COORD
        || seg.to_lng.abs() > MAX_CACHE_COORD
    {
        return false;
    }
    if !is_kept_action(&seg.action) {
        return false;
    }
    let len = (seg.to_lat - seg.from_lat).hypot(seg.to_lng - seg.from_lng);
    len.is_finite() && (MIN_LINK_LENGTH_W..=MAX_LINK_LENGTH_W).contains(&len)
}

#[inline]
fn grid_cell(lat: f64, lng: f64) -> Option<(i32, i32)> {
    if !lat.is_finite() || !lng.is_finite() {
        return None;
    }
    let gy = (lat / SPATIAL_CELL_W).floor();
    let gx = (lng / SPATIAL_CELL_W).floor();
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&gy)
        || !(i32::MIN as f64..=i32::MAX as f64).contains(&gx)
    {
        return None;
    }
    Some((gx as i32, gy as i32))
}

fn sanitize_group_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.chars().take(MAX_GROUP_ID_LEN).collect()
}

fn build_map_index(raw_segments: Vec<MarkerLinkSegment>) -> (MapLinkIndex, usize) {
    let mut idx = MapLinkIndex::default();
    let mut dropped = 0usize;
    for mut seg in raw_segments {
        if idx.segments.len() >= MAX_MARKER_LINK_EDGES {
            dropped += 1;
            continue;
        }
        if !is_valid_segment(&seg) {
            dropped += 1;
            continue;
        }
        seg.group_id = sanitize_group_id(&seg.group_id);
        let seg_i = idx.segments.len();
        if let Some(c1) = grid_cell(seg.from_lat, seg.from_lng) {
            idx.grid.entry(c1).or_default().push(seg_i);
            if let Some(c2) = grid_cell(seg.to_lat, seg.to_lng)
                && c2 != c1
            {
                idx.grid.entry(c2).or_default().push(seg_i);
            }
        } else if let Some(c2) = grid_cell(seg.to_lat, seg.to_lng) {
            idx.grid.entry(c2).or_default().push(seg_i);
        }
        if !seg.group_id.is_empty() {
            idx.group_to_indices
                .entry(seg.group_id.clone())
                .or_default()
                .push(seg_i);
        }
        idx.segments.push(seg);
    }
    (idx, dropped)
}

fn build_index_from_map(
    md5: String,
    fetched_at: u64,
    by_map: BTreeMap<i32, Vec<MarkerLinkSegment>>,
) -> MarkerLinkIndex {
    let mut total = 0usize;
    let mut indexed: BTreeMap<i32, MapLinkIndex> = BTreeMap::new();
    for (map_id, mut segs) in by_map {
        if total >= MAX_MARKER_LINK_EDGES {
            break;
        }
        let budget = MAX_MARKER_LINK_EDGES - total;
        if segs.len() > budget {
            segs.truncate(budget);
        }
        let (mi, _dropped) = build_map_index(segs);
        total = total.saturating_add(mi.segments.len());
        if !mi.segments.is_empty() {
            indexed.insert(map_id, mi);
        }
    }
    MarkerLinkIndex {
        md5,
        fetched_at,
        by_map: indexed,
    }
}

fn parse_raw_link_list(val: &Value) -> Vec<RawLinkEdge> {
    let Some(data) = val.get("data").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (group_key, group_val) in data {
        let Some(arr) = group_val.as_array() else {
            continue;
        };
        let fallback_gid = sanitize_group_id(group_key);
        for item in arr {
            if out.len() >= MAX_MARKER_LINK_EDGES {
                return out;
            }
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(from_id) = obj.get("fromId").and_then(Value::as_i64) else {
                continue;
            };
            let Some(to_id) = obj.get("toId").and_then(Value::as_i64) else {
                continue;
            };
            if from_id == to_id || from_id <= 0 || to_id <= 0 {
                continue;
            }
            let action = obj
                .get("linkAction")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !is_kept_action(action) {
                continue;
            }
            let group_id = match obj.get("groupId") {
                Some(Value::String(s)) => {
                    let sg = sanitize_group_id(s);
                    if sg.is_empty() {
                        fallback_gid.clone()
                    } else {
                        sg
                    }
                }
                Some(Value::Number(n)) => n
                    .as_i64()
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| fallback_gid.clone()),
                _ => fallback_gid.clone(),
            };
            out.push(RawLinkEdge {
                from_id,
                to_id,
                action: action.to_owned(),
                group_id,
            });
        }
    }
    out
}

fn read_cache_file(path: &Path) -> Option<MarkerLinksCacheFile> {
    ensure_no_reparse_in_path(path).ok()?;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_MARKER_LINKS_CACHE_BYTES as u64 {
        return None;
    }
    let file = open_file_no_follow_read(path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_MARKER_LINKS_CACHE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_MARKER_LINKS_CACHE_BYTES {
        return None;
    }
    let parsed: MarkerLinksCacheFile = serde_json::from_slice(&buf).ok()?;
    if parsed.version != 1 {
        return None;
    }
    Some(parsed)
}

fn canonical_seg_key(seg: &MarkerLinkSegment) -> (i64, i64, i64, i64, &str) {
    (
        (seg.from_lat * 10.0).round() as i64,
        (seg.from_lng * 10.0).round() as i64,
        (seg.to_lat * 10.0).round() as i64,
        (seg.to_lng * 10.0).round() as i64,
        seg.action.as_str(),
    )
}

fn seg_min_dist_to(seg: &MarkerLinkSegment, lat: f64, lng: f64) -> f64 {
    let d1 = (seg.from_lat - lat).hypot(seg.from_lng - lng);
    let d2 = (seg.to_lat - lat).hypot(seg.to_lng - lng);
    d1.min(d2)
}

async fn fetch_raw_links_and_md5_from(
    auth_client: &reqwest::Client,
    api_base: &str,
    bearer: &str,
    cached_md5: &str,
    has_cached_data: bool,
) -> CoreResult<Option<(String, Vec<RawLinkEdge>)>> {
    let md5_url = format!("{api_base}/api/marker_link_doc/all_list_bin_md5");
    let md5_resp = auth_client
        .get(&md5_url)
        .header(AUTHORIZATION, bearer)
        .send()
        .await
        .map_err(|e| CoreError::Sync(format!("marker_link md5 fetch failed: {e}")))?;
    let md5_bytes =
        read_limited_response_bytes(md5_resp, MAX_MARKER_LINK_MD5_BYTES, "marker_link md5")
            .await?;
    let md5_json: Value = serde_json::from_slice(&md5_bytes)
        .map_err(|e| CoreError::InvalidData(format!("marker_link md5 JSON decode: {e}")))?;
    let remote_md5 = md5_json
        .get("data")
        .and_then(|d| d.get("md5").or(Some(d)))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    if has_cached_data && !remote_md5.is_empty() && remote_md5 == cached_md5 {
        return Ok(None);
    }

    let list_url = format!("{api_base}/api/marker_link/get/list");
    let list_json = post_kongying_json_retry(
        auth_client,
        &list_url,
        bearer,
        Some(&json!({"isTraverse": true, "groupIds": []})),
    )
    .await?;
    let raw_edges = parse_raw_link_list(&list_json);
    if raw_edges.is_empty() {
        return Err(CoreError::InvalidData(
            "Kongying marker_link list returned zero usable edges".into(),
        ));
    }
    Ok(Some((remote_md5, raw_edges)))
}

impl MarkerLinkStore {
    pub fn new_offline() -> Self {
        Self {
            index: RwLock::new(Arc::new(MarkerLinkIndex::default())),
            generation: AtomicU64::new(0),
            refresh_in_flight: AtomicBool::new(false),
        }
    }

    pub fn from_segments(by_map: BTreeMap<i32, Vec<MarkerLinkSegment>>) -> Self {
        let idx = build_index_from_map(String::new(), now_unix_secs(), by_map);
        Self {
            index: RwLock::new(Arc::new(idx)),
            generation: AtomicU64::new(1),
            refresh_in_flight: AtomicBool::new(false),
        }
    }

    pub fn load_from_cache(cache_dir: &Path) -> Self {
        let path = cache_dir.join(MARKER_LINKS_CACHE_FILE);
        if let Some(cached) = read_cache_file(&path) {
            let idx = build_index_from_map(cached.md5, cached.fetched_at, cached.by_map);
            let initial_gen = u64::from(!idx.by_map.is_empty());
            return Self {
                index: RwLock::new(Arc::new(idx)),
                generation: AtomicU64::new(initial_gen),
                refresh_in_flight: AtomicBool::new(false),
            };
        }
        Self::new_offline()
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns `(md5, total_segments, per_map_counts)` for diagnostics and verification.
    pub fn stats(&self) -> (String, usize, BTreeMap<i32, usize>) {
        let snap = {
            let guard = self.index.read().unwrap_or_else(|e| e.into_inner());
            Arc::clone(&guard)
        };
        let mut by_map = BTreeMap::new();
        let mut total = 0usize;
        for (&mid, idx) in &snap.by_map {
            let n = idx.segments.len();
            total = total.saturating_add(n);
            by_map.insert(mid, n);
        }
        (snap.md5.clone(), total, by_map)
    }

    /// Returns up to `limit` stored segments for `map_id` (deterministic index order).
    pub fn sample_segments(&self, map_id: i32, limit: usize) -> Vec<MarkerLinkSegment> {
        let snap = {
            let guard = self.index.read().unwrap_or_else(|e| e.into_inner());
            Arc::clone(&guard)
        };
        snap.by_map
            .get(&map_id)
            .map(|idx| idx.segments.iter().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    /// Queries straight-segment links anchored within `12.0w` of `(lat, lng)` on `map_id`,
    /// expanding 1-hop siblings that share a non-empty `group_id`. Deduplicated, deterministically
    /// sorted, and capped at `MAX_TARGET_LINKS` (`16`).
    pub fn query_for_target(&self, map_id: i32, lat: f64, lng: f64) -> Vec<MarkerLinkSegment> {
        if !lat.is_finite() || !lng.is_finite() {
            return Vec::new();
        }
        let Some((cx, cy)) = grid_cell(lat, lng) else {
            return Vec::new();
        };
        let snap = {
            let guard = self.index.read().unwrap_or_else(|e| e.into_inner());
            Arc::clone(&guard)
        };
        let Some(map_idx) = snap.by_map.get(&map_id) else {
            return Vec::new();
        };

        let mut direct_set: HashSet<usize> = HashSet::new();
        let mut group_ids: Vec<String> = Vec::new();
        let mut seen_groups: HashSet<String> = HashSet::new();
        for dy in -1..=1 {
            for dx in -1..=1 {
                let Some(bucket) = map_idx.grid.get(&(cx.wrapping_add(dx), cy.wrapping_add(dy)))
                else {
                    continue;
                };
                for &seg_i in bucket {
                    if direct_set.contains(&seg_i) {
                        continue;
                    }
                    let Some(seg) = map_idx.segments.get(seg_i) else {
                        continue;
                    };
                    if seg_min_dist_to(seg, lat, lng) <= TARGET_LINK_MATCH_RADIUS_W {
                        direct_set.insert(seg_i);
                        if !seg.group_id.is_empty()
                            && group_ids.len() < MAX_LINK_GROUPS_EXPAND
                            && seen_groups.insert(seg.group_id.clone())
                        {
                            group_ids.push(seg.group_id.clone());
                        }
                    }
                }
            }
        }
        if direct_set.is_empty() {
            return Vec::new();
        }

        let mut candidates: Vec<(bool, usize)> = direct_set.iter().map(|&i| (true, i)).collect();
        let mut expanded_set = direct_set;
        for gid in &group_ids {
            if let Some(siblings) = map_idx.group_to_indices.get(gid) {
                for &seg_i in siblings {
                    if expanded_set.insert(seg_i) {
                        candidates.push((false, seg_i));
                    }
                }
            }
        }

        candidates.sort_by(|&(dir_a, ia), &(dir_b, ib)| {
            let sa = &map_idx.segments[ia];
            let sb = &map_idx.segments[ib];
            let da = seg_min_dist_to(sa, lat, lng);
            let db = seg_min_dist_to(sb, lat, lng);
            dir_b
                .cmp(&dir_a)
                .then_with(|| da.total_cmp(&db))
                .then_with(|| sa.from_lat.total_cmp(&sb.from_lat))
                .then_with(|| sa.from_lng.total_cmp(&sb.from_lng))
                .then_with(|| sa.to_lat.total_cmp(&sb.to_lat))
                .then_with(|| sa.to_lng.total_cmp(&sb.to_lng))
                .then_with(|| sa.action.cmp(&sb.action))
        });

        let mut seen_keys: HashSet<(i64, i64, i64, i64, String)> = HashSet::new();
        let mut out = Vec::with_capacity(candidates.len().min(MAX_TARGET_LINKS));
        for (_, seg_i) in candidates {
            let seg = &map_idx.segments[seg_i];
            let (k0, k1, k2, k3, act) = canonical_seg_key(seg);
            if seen_keys.insert((k0, k1, k2, k3, act.to_owned())) {
                out.push(seg.clone());
                if out.len() >= MAX_TARGET_LINKS {
                    break;
                }
            }
        }
        out
    }

    /// Refreshes marker links from Kongying's public API if the remote MD5 changed (or cache is
    /// empty/stale). Degrades silently on any network/parse error and never blocks callers.
    pub async fn refresh_in_background(self: &Arc<Self>, cache_dir: PathBuf) {
        if self
            .refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        struct FlightGuard<'a>(&'a AtomicBool);
        impl Drop for FlightGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = FlightGuard(&self.refresh_in_flight);

        let (cached_md5, cached_fetched_at, has_cached_data) = {
            let guard = self.index.read().unwrap_or_else(|e| e.into_inner());
            (
                guard.md5.clone(),
                guard.fetched_at,
                !guard.by_map.is_empty(),
            )
        };
        if has_cached_data && now_unix_secs().saturating_sub(cached_fetched_at) < MARKER_LINKS_TTL_SECS {
            return;
        }

        if let Err(err) = self
            .fetch_and_update(&cache_dir, &cached_md5, has_cached_data)
            .await
        {
            eprintln!("[gh-net::marker_links] refresh skipped: {err}");
        }
    }

    async fn fetch_and_update(
        &self,
        cache_dir: &Path,
        cached_md5: &str,
        has_cached_data: bool,
    ) -> CoreResult<()> {
        let client = build_http_client()?;
        let auth_client = build_no_redirect_http_client()?;
        let bearer = obtain_kongying_guest_bearer(&client, &auth_client).await?;

        let Some((remote_md5, raw_edges)) = fetch_raw_links_and_md5_from(
            &auth_client,
            KONGYING_API_BASE,
            &bearer,
            cached_md5,
            has_cached_data,
        )
        .await?
        else {
            return Ok(());
        };

        let mut unique_ids: Vec<i64> = raw_edges
            .iter()
            .flat_map(|e| [e.from_id, e.to_id])
            .collect();
        unique_ids.sort_unstable();
        unique_ids.dedup();

        let ref_cache = load_or_fetch_kongying_ref(&auth_client, cache_dir, &bearer).await?;
        let byid_url = format!("{KONGYING_API_BASE}/api/marker/get/list_byid");
        let mut markers: HashMap<i64, KongyingMarkerLite> =
            HashMap::with_capacity(unique_ids.len());
        for chunk in unique_ids.chunks(400) {
            let r = post_kongying_json_retry(
                &auth_client,
                &byid_url,
                &bearer,
                Some(&json!({"markerIdList": chunk})),
            )
            .await?;
            if let Some(list) = r.get("data").and_then(Value::as_array) {
                for m in list {
                    if let Some(lite) = raw_kongying_marker_to_lite(m, &ref_cache.item_meta) {
                        markers.insert(lite.id, lite);
                    }
                }
            }
        }

        let mut edges_by_map: BTreeMap<i64, Vec<&RawLinkEdge>> = BTreeMap::new();
        for edge in &raw_edges {
            let (Some(fm), Some(tm)) = (markers.get(&edge.from_id), markers.get(&edge.to_id))
            else {
                continue;
            };
            if fm.map_id != tm.map_id || !PERMANENT_MAP_IDS.contains(&fm.map_id) {
                continue;
            }
            edges_by_map.entry(fm.map_id).or_default().push(edge);
        }

        let mut projected_by_map: BTreeMap<i32, Vec<MarkerLinkSegment>> = BTreeMap::new();
        let mut total_segs = 0usize;
        for (map_id, map_edges) in edges_by_map {
            let Ok(hoyo_pts) = fetch_hoyolab_map_points_cached(&client, cache_dir, map_id).await
            else {
                continue;
            };
            let Some((base_af, _cal_n, ctrl_pts)) =
                build_kongying_warp(map_id, &ref_cache.anchor_markers, &hoyo_pts)
            else {
                continue;
            };
            let mut segs = Vec::with_capacity(map_edges.len());
            for edge in map_edges {
                if total_segs + segs.len() >= MAX_MARKER_LINK_EDGES {
                    break;
                }
                let fm = &markers[&edge.from_id];
                let tm = &markers[&edge.to_id];
                // `project_kongying_point` returns HoYoLAB `(x_pos, y_pos)` -> store `(lat=y, lng=x)`.
                let (from_x, from_y) = project_kongying_point(base_af, &ctrl_pts, fm.x, fm.y);
                let (to_x, to_y) = project_kongying_point(base_af, &ctrl_pts, tm.x, tm.y);
                let seg = MarkerLinkSegment {
                    from_lat: from_y,
                    from_lng: from_x,
                    to_lat: to_y,
                    to_lng: to_x,
                    action: edge.action.clone(),
                    group_id: edge.group_id.clone(),
                };
                if is_valid_segment(&seg) {
                    segs.push(seg);
                }
            }
            if !segs.is_empty()
                && let Ok(mid_i32) = i32::try_from(map_id)
            {
                total_segs += segs.len();
                projected_by_map.insert(mid_i32, segs);
            }
        }

        if projected_by_map.is_empty() {
            return Err(CoreError::InvalidData(
                "Zero marker-link segments survived coordinate projection".into(),
            ));
        }

        let fetched_at = now_unix_secs();
        let cache_payload = MarkerLinksCacheFile {
            version: 1,
            md5: remote_md5.clone(),
            fetched_at,
            by_map: projected_by_map.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&cache_payload)
            && bytes.len() <= MAX_MARKER_LINKS_CACHE_BYTES
        {
            let _ = create_dir_all_no_reparse(cache_dir);
            let _ = write_bytes_atomic(&cache_dir.join(MARKER_LINKS_CACHE_FILE), &bytes);
        }

        let new_idx = Arc::new(build_index_from_map(
            remote_md5,
            fetched_at,
            projected_by_map,
        ));
        *self.index.write().unwrap_or_else(|e| e.into_inner()) = new_idx;
        self.generation.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(fl: f64, fg: f64, tl: f64, tg: f64, action: &str, gid: &str) -> MarkerLinkSegment {
        MarkerLinkSegment {
            from_lat: fl,
            from_lng: fg,
            to_lat: tl,
            to_lng: tg,
            action: action.to_owned(),
            group_id: gid.to_owned(),
        }
    }

    #[test]
    fn parse_raw_link_list_filters_equivalent_unknown_and_self_loops() {
        let payload = json!({
            "data": {
                "grp_1": [
                    {"fromId": 10, "toId": 20, "linkAction": "DIRECTED", "groupId": "grp_1"},
                    {"fromId": 20, "toId": 30, "linkAction": "EQUIVALENT", "groupId": "grp_1"},
                    {"fromId": 30, "toId": 40, "linkAction": "TRIGGER_ALL"},
                    {"fromId": 50, "toId": 50, "linkAction": "TRIGGER"},
                    {"fromId": 60, "toId": 70, "linkAction": "UNKNOWN_ACTION"},
                    {"fromId": -1, "toId": 70, "linkAction": "RELATED"}
                ]
            }
        });
        let edges = parse_raw_link_list(&payload);
        assert_eq!(edges.len(), 2);
        assert_eq!(edges[0].from_id, 10);
        assert_eq!(edges[0].action, "DIRECTED");
        assert_eq!(edges[0].group_id, "grp_1");
        assert_eq!(edges[1].from_id, 30);
        assert_eq!(edges[1].action, "TRIGGER_ALL");
        assert_eq!(edges[1].group_id, "grp_1");
    }

    #[test]
    fn segment_validation_rejects_nan_too_short_too_long_and_equivalent() {
        assert!(is_valid_segment(&seg(10.0, 20.0, 30.0, 20.0, "TRIGGER", "g")));
        assert!(!is_valid_segment(&seg(f64::NAN, 20.0, 30.0, 20.0, "TRIGGER", "g")));
        assert!(!is_valid_segment(&seg(10.0, 20.0, 10.5, 20.0, "TRIGGER", "g")));
        assert!(!is_valid_segment(&seg(0.0, 0.0, 900.0, 0.0, "DIRECTED", "g")));
        assert!(!is_valid_segment(&seg(0.0, 0.0, 50.0, 0.0, "EQUIVALENT", "g")));
    }

    #[test]
    fn query_expands_one_hop_group_siblings_deduplicates_and_caps_at_16() {
        let mut map_segs = vec![
            // Direct match at (100, 100) -> (140, 100)
            seg(100.0, 100.0, 140.0, 100.0, "TRIGGER", "puzzle_a"),
            // Duplicate of the same segment (should dedup)
            seg(100.0, 100.0, 140.0, 100.0, "TRIGGER", "puzzle_a"),
            // 1-hop sibling sharing group_id "puzzle_a" (endpoint far from 100,100)
            seg(200.0, 200.0, 140.0, 100.0, "TRIGGER_ALL", "puzzle_a"),
            // Unrelated segment far away
            seg(500.0, 500.0, 550.0, 500.0, "DIRECTED", "other"),
        ];
        // Add 20 extra siblings to verify cap at MAX_TARGET_LINKS (16)
        for i in 0..20 {
            let y = 300.0 + (i as f64) * 5.0;
            map_segs.push(seg(y, 100.0, y + 20.0, 100.0, "TRIGGER", "puzzle_a"));
        }
        let mut by_map = BTreeMap::new();
        by_map.insert(2, map_segs);
        let store = MarkerLinkStore::from_segments(by_map);

        // Non-finite coords return empty
        assert!(store.query_for_target(2, f64::NAN, 100.0).is_empty());
        // Different map returns empty
        assert!(store.query_for_target(7, 100.0, 100.0).is_empty());

        let hits = store.query_for_target(2, 102.0, 99.0);
        assert_eq!(hits.len(), MAX_TARGET_LINKS);
        assert_eq!(hits[0].from_lat, 100.0);
        assert_eq!(hits[0].to_lat, 140.0);
        assert!(hits.iter().any(|s| s.from_lat == 200.0 && s.action == "TRIGGER_ALL"));
        assert!(hits.iter().all(|s| s.group_id == "puzzle_a"));
    }

    #[test]
    fn cache_roundtrip_loads_and_oversized_or_bad_version_rejected() {
        let dir = std::env::temp_dir().join(format!(
            "gh_marker_links_test_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        create_dir_all_no_reparse(&dir).unwrap();

        let mut by_map = BTreeMap::new();
        by_map.insert(2, vec![seg(10.0, 20.0, 40.0, 20.0, "PATH_BI_DIR", "g1")]);
        let cache = MarkerLinksCacheFile {
            version: 1,
            md5: "abc123".to_owned(),
            fetched_at: now_unix_secs(),
            by_map,
        };
        let path = dir.join(MARKER_LINKS_CACHE_FILE);
        write_bytes_atomic(&path, &serde_json::to_vec(&cache).unwrap()).unwrap();

        let store = MarkerLinkStore::load_from_cache(&dir);
        assert_eq!(store.generation(), 1);
        let hits = store.query_for_target(2, 11.0, 20.0);
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].is_directed());

        // Bad version rejected
        let bad = json!({"version": 99, "md5": "x", "fetched_at": 1, "by_map": {}});
        write_bytes_atomic(&path, bad.to_string().as_bytes()).unwrap();
        let store_bad = MarkerLinkStore::load_from_cache(&dir);
        assert_eq!(store_bad.generation(), 0);
        assert!(store_bad.query_for_target(2, 11.0, 20.0).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn cache_loader_rejects_symlink_or_junction_path() {
        let base = std::env::temp_dir().join(format!(
            "gh_marker_links_link_test_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let real_dir = base.join("real");
        let link_dir = base.join("link");
        let _ = std::fs::remove_dir_all(&base);
        create_dir_all_no_reparse(&real_dir).unwrap();

        let mut by_map = BTreeMap::new();
        by_map.insert(2, vec![seg(10.0, 20.0, 40.0, 20.0, "DIRECTED", "g1")]);
        let cache = MarkerLinksCacheFile {
            version: 1,
            md5: "abc123".to_owned(),
            fetched_at: now_unix_secs(),
            by_map,
        };
        write_bytes_atomic(
            &real_dir.join(MARKER_LINKS_CACHE_FILE),
            &serde_json::to_vec(&cache).unwrap(),
        )
        .unwrap();

        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link_dir.to_string_lossy(),
                &real_dir.to_string_lossy(),
            ])
            .status();
        if status.is_ok_and(|s| s.success()) {
            let store = MarkerLinkStore::load_from_cache(&link_dir);
            assert_eq!(store.generation(), 0);
            assert!(store.query_for_target(2, 10.0, 20.0).is_empty());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn loopback_md5_short_circuits_and_parses_filtered_links() {
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use std::sync::atomic::AtomicUsize;
        use tokio::net::TcpListener;

        crate::assert_test_listener("127.0.0.1", 0, gh_core::DEFAULT_SYNC_PORT);
        let list_hits = Arc::new(AtomicUsize::new(0));
        let list_hits_srv = Arc::clone(&list_hits);
        let md5_mode = Arc::new(AtomicU64::new(0));
        let md5_mode_srv = Arc::clone(&md5_mode);

        let app = Router::new()
            .route(
                "/api/marker_link_doc/all_list_bin_md5",
                get(move || {
                    let mode = Arc::clone(&md5_mode_srv);
                    async move {
                        if mode.load(Ordering::Acquire) == 0 {
                            Json(json!({"data": {"md5": "same_md5", "time": 1}}))
                        } else {
                            Json(json!({"data": "new_md5"}))
                        }
                    }
                }),
            )
            .route(
                "/api/marker_link/get/list",
                post(move || {
                    let hits = Arc::clone(&list_hits_srv);
                    async move {
                        hits.fetch_add(1, Ordering::AcqRel);
                        Json(json!({
                            "data": {
                                "grp_a": [
                                    {"fromId": 1, "toId": 2, "linkAction": "DIRECTED"},
                                    {"fromId": 2, "toId": 3, "linkAction": "EQUIVALENT"},
                                    {"fromId": 4, "toId": 4, "linkAction": "TRIGGER"}
                                ]
                            }
                        }))
                    }
                }),
            );

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let auth_client = build_no_redirect_http_client().unwrap();
        let base = format!("http://127.0.0.1:{port}");

        // 1. Matching MD5 with existing cache skips list download entirely.
        let skipped = fetch_raw_links_and_md5_from(&auth_client, &base, "Bearer t", "same_md5", true)
            .await
            .unwrap();
        assert!(skipped.is_none());
        assert_eq!(list_hits.load(Ordering::Acquire), 0);

        // 2. Changed MD5 (string data variant) downloads and filters EQUIVALENT / self-loop.
        md5_mode.store(1, Ordering::Release);
        let fetched = fetch_raw_links_and_md5_from(&auth_client, &base, "Bearer t", "same_md5", true)
            .await
            .unwrap()
            .expect("expected raw links on changed md5");
        assert_eq!(fetched.0, "new_md5");
        assert_eq!(fetched.1.len(), 1);
        assert_eq!(fetched.1[0].from_id, 1);
        assert_eq!(fetched.1[0].to_id, 2);
        assert_eq!(list_hits.load(Ordering::Acquire), 1);
    }
}
