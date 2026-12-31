//! Local HoYoLAB public static catalog manager for pure-Rust No-Browser mode (`gh-net::local_catalog`).
//!
//! Compiles cached `crossmap_hoyo_pts_map{id}_v1.json` into SHA-256-verified compact binary
//! spatial indices (`pin_index_m{id}_v1.bin`) with a bounded 2-map RAM LRU and non-blocking
//! `BelowNormal` background loading. Reuses `cross_map_service::ensure_hoyolab_raw_cache_blocking`
//! so zero HTTP/gzip/redirect/retry code is duplicated.

use crate::hoyo_pts_stream::StreamedHoyoPoints;
use gh_core::atomic_io::read_bytes_no_follow_bounded;
use gh_core::cross_map_import::PERMANENT_MAP_IDS;
use gh_core::local_pins::{CompactPin, CompactPinIndex, LabelTree};
use gh_core::sha256::sha256_bytes;
use gh_core::{CoreError, CoreResult, WorkerPriority, apply_worker_priority};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

const MAX_LOADED_MAPS: usize = 2;
const MAX_LOADED_TREES: usize = 4;
const MAX_SOURCE_JSON_BYTES: usize = 64 * 1024 * 1024;
const MAX_LABEL_TREE_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_META_JSON_BYTES: usize = 4096;
const STALE_REVALIDATE_SECS: u64 = 24 * 3600;

#[derive(serde::Serialize, serde::Deserialize)]
struct PinIndexMeta {
    json_len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    fingerprint_hex: String,
}

fn bytes_to_hex(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn hex_to_bytes32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn file_len_and_mtime(path: &Path) -> Option<(u64, u64, u32)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if gh_core::atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), dur.as_secs(), dur.subsec_nanos()))
}

fn file_age_secs(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if gh_core::atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    meta.modified().ok()?.elapsed().ok().map(|d| d.as_secs())
}

fn read_index_meta(path: &Path) -> Option<PinIndexMeta> {
    let raw = read_bytes_no_follow_bounded(path, MAX_META_JSON_BYTES).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_index_meta(path: &Path, json_len: u64, mtime_secs: u64, mtime_nanos: u32, fp: &[u8; 32]) {
    let meta = PinIndexMeta {
        json_len,
        mtime_secs,
        mtime_nanos,
        fingerprint_hex: bytes_to_hex(fp),
    };
    if let Ok(bytes) = serde_json::to_vec(&meta) {
        let _ = gh_core::atomic_io::write_bytes_atomic(path, &bytes);
    }
}

type ReadyCallback = Arc<dyn Fn(i32) + Send + Sync>;

#[derive(Default)]
struct CatalogInner {
    loaded_indices: VecDeque<(i32, Arc<CompactPinIndex>)>,
    loaded_trees: VecDeque<(i32, Arc<LabelTree>)>,
    inflight_loads: HashSet<i32>,
    inflight_revalidates: HashSet<i32>,
    inflight_callbacks: HashMap<i32, Vec<ReadyCallback>>,
    default_on_ready: Option<ReadyCallback>,
    last_error: Option<String>,
}

/// Manages compact per-map pin indices and sanitized label trees with strict RAM caps.
pub struct LocalCatalogManager {
    cache_dir: PathBuf,
    offline: bool,
    inner: Mutex<CatalogInner>,
}

impl LocalCatalogManager {
    pub fn new(cache_dir: PathBuf, offline: bool) -> Self {
        Self {
            cache_dir,
            offline,
            inner: Mutex::new(CatalogInner::default()),
        }
    }

    pub fn cache_dir(&self) -> &std::path::Path {
        &self.cache_dir
    }

    pub fn is_allowed_map_id(map_id: i32) -> bool {
        PERMANENT_MAP_IDS.contains(&i64::from(map_id))
    }

    fn pts_json_path(&self, map_id: i32) -> PathBuf {
        self.cache_dir
            .join(format!("crossmap_hoyo_pts_map{map_id}_v1.json"))
    }

    fn tree_json_path(&self, map_id: i32) -> PathBuf {
        self.cache_dir
            .join(format!("crossmap_hoyo_tree_map{map_id}_v1.json"))
    }

    fn pin_index_bin_path(&self, map_id: i32) -> PathBuf {
        self.cache_dir.join(format!("pin_index_m{map_id}_v1.bin"))
    }

    fn pin_index_meta_path(&self, map_id: i32) -> PathBuf {
        self.cache_dir.join(format!("pin_index_m{map_id}_v1.meta"))
    }

    /// O(1) non-blocking lookup for the tracking loop hot path.
    pub fn get_loaded_index(&self, map_id: i32) -> Option<Arc<CompactPinIndex>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .loaded_indices
            .iter()
            .find(|(mid, _)| *mid == map_id)
            .map(|(_, idx)| Arc::clone(idx))
    }

    pub fn get_loaded_tree(&self, map_id: i32) -> Option<Arc<LabelTree>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .loaded_trees
            .iter()
            .find(|(mid, _)| *mid == map_id)
            .map(|(_, t)| Arc::clone(t))
    }

    pub fn is_loading(&self, map_id: i32) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inflight_loads
            .contains(&map_id)
    }

    pub fn set_default_on_ready(&self, cb: ReadyCallback) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.default_on_ready = Some(cb);
    }

    fn notify_ready(&self, map_id: i32, fire: bool, remove_inflight: bool) {
        let (cbs, def_cb) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let cbs = if remove_inflight {
                guard.inflight_loads.remove(&map_id);
                guard.inflight_callbacks.remove(&map_id).unwrap_or_default()
            } else {
                guard
                    .inflight_callbacks
                    .get(&map_id)
                    .cloned()
                    .unwrap_or_default()
            };
            let def_cb = guard.default_on_ready.clone();
            (cbs, def_cb)
        };
        if !fire {
            return;
        }
        for cb in cbs {
            cb(map_id);
        }
        if let Some(def_cb) = def_cb {
            def_cb(map_id);
        }
    }

    fn store_index_lru(&self, map_id: i32, index: Arc<CompactPinIndex>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.loaded_indices.retain(|(mid, _)| *mid != map_id);
        guard.loaded_indices.push_back((map_id, index));
        while guard.loaded_indices.len() > MAX_LOADED_MAPS {
            guard.loaded_indices.pop_front();
        }
        guard.last_error = None;
    }

    fn store_tree_lru(&self, map_id: i32, tree: Arc<LabelTree>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.loaded_trees.retain(|(mid, _)| *mid != map_id);
        guard.loaded_trees.push_back((map_id, tree));
        while guard.loaded_trees.len() > MAX_LOADED_TREES {
            guard.loaded_trees.pop_front();
        }
    }

    /// Loads `pin_index_m{id}_v1.bin` if its source SHA-256 matches the cached JSON, otherwise
    /// compiles it from `crossmap_hoyo_pts_map{id}_v1.json` and writes it atomically.
    pub fn load_or_build_from_disk(&self, map_id: i32) -> CoreResult<Option<Arc<CompactPinIndex>>> {
        if !Self::is_allowed_map_id(map_id) {
            return Err(CoreError::InvalidArgument(format!(
                "unsupported map_id for local catalog: {map_id}"
            )));
        }
        if let Some(existing) = self.get_loaded_index(map_id) {
            return Ok(Some(existing));
        }
        self.load_or_build_from_disk_inner(map_id, false)
    }

    fn load_or_build_from_disk_inner(
        &self,
        map_id: i32,
        reload_tree_from_disk: bool,
    ) -> CoreResult<Option<Arc<CompactPinIndex>>> {
        let json_path = self.pts_json_path(map_id);
        if !json_path.is_file() {
            return Ok(None);
        }
        let bin_path = self.pin_index_bin_path(map_id);
        let meta_path = self.pin_index_meta_path(map_id);
        let json_stat = file_len_and_mtime(&json_path);

        // Fast path: if JSON (len, mtime) matches sidecar metadata and the compact binary passes
        // payload SHA-256 verification, skip reading and hashing the ~30 MB source JSON.
        if let Some((jlen, msec, mnsec)) = json_stat
            && let Some(meta) = read_index_meta(&meta_path)
            && meta.json_len == jlen
            && meta.mtime_secs == msec
            && meta.mtime_nanos == mnsec
            && let Some(fp) = hex_to_bytes32(&meta.fingerprint_hex)
            && let Some(cached) = CompactPinIndex::load_if_matching(&bin_path, map_id, &fp)
        {
            let arc = Arc::new(cached);
            self.store_index_lru(map_id, Arc::clone(&arc));
            let _ = self.load_label_tree_from_disk_inner(map_id, reload_tree_from_disk);
            return Ok(Some(arc));
        }

        let json_bytes = read_bytes_no_follow_bounded(&json_path, MAX_SOURCE_JSON_BYTES)?;
        let fingerprint = sha256_bytes(&json_bytes);

        if let Some(cached) = CompactPinIndex::load_if_matching(&bin_path, map_id, &fingerprint) {
            if let Some((jlen, msec, mnsec)) = json_stat {
                write_index_meta(&meta_path, jlen, msec, mnsec, &fingerprint);
            }
            let arc = Arc::new(cached);
            self.store_index_lru(map_id, Arc::clone(&arc));
            let _ = self.load_label_tree_from_disk_inner(map_id, reload_tree_from_disk);
            return Ok(Some(arc));
        }

        let streamed: StreamedHoyoPoints = serde_json::from_slice(&json_bytes)?;
        if streamed.retcode.unwrap_or(0) != 0 {
            return Err(CoreError::InvalidData(format!(
                "HoYoLAB point/list map={map_id} returned retcode {:?}",
                streamed.retcode
            )));
        }
        let raw_points = streamed.point_list.ok_or_else(|| {
            CoreError::InvalidData(format!(
                "missing point_list array for map={map_id}"
            ))
        })?;

        let mut compact = Vec::with_capacity(raw_points.len());
        for pt in raw_points {
            let Some(id_i64) = pt.id.filter(|&v| v > 0) else {
                continue;
            };
            let Some(label_i64) = pt.label_id.filter(|&v| v > 0) else {
                continue;
            };
            let (Some(y_pos), Some(x_pos)) = (pt.y_pos, pt.x_pos) else {
                continue;
            };
            if !y_pos.is_finite() || !x_pos.is_finite() {
                continue;
            }
            let (group_raw, floor_raw) = match pt.point_group {
                Some(pg) => (
                    pg.group_id.or(pg.id).unwrap_or(0),
                    pg.floor_id.or(pt.ext_floor_id).or(pt.floor_id).unwrap_or(0),
                ),
                None => (0, pt.ext_floor_id.or(pt.floor_id).unwrap_or(0)),
            };
            let group_id = u32::try_from(group_raw.max(0)).unwrap_or(0);
            let floor_id = u32::try_from(floor_raw.max(0)).unwrap_or(0);
            let area_id = u16::try_from(pt.area_id.unwrap_or(0).max(0)).unwrap_or(0);
            let z_level = pt.z_level.unwrap_or(0).clamp(-8, 7) as i8;
            let icon_sign = pt.icon_sign.unwrap_or(0).clamp(0, 3) as u8;
            let display_visible = pt.display_state.unwrap_or(1) != 0;

            compact.push(CompactPin::new(
                id_i64 as u64,
                y_pos as f32,
                x_pos as f32,
                u32::try_from(label_i64).unwrap_or(0),
                group_id,
                floor_id,
                area_id,
                z_level,
                icon_sign,
                display_visible,
            ));
        }

        let index = CompactPinIndex::from_pins(map_id, fingerprint, compact)?;
        if index.save_atomic(&bin_path).is_ok()
            && let Some((jlen, msec, mnsec)) = json_stat
        {
            write_index_meta(&meta_path, jlen, msec, mnsec, &fingerprint);
        }
        let arc = Arc::new(index);
        self.store_index_lru(map_id, Arc::clone(&arc));
        let _ = self.load_label_tree_from_disk_inner(map_id, reload_tree_from_disk);
        Ok(Some(arc))
    }

    pub fn load_label_tree_from_disk(&self, map_id: i32) -> Option<Arc<LabelTree>> {
        self.load_label_tree_from_disk_inner(map_id, false)
    }

    fn load_label_tree_from_disk_inner(
        &self,
        map_id: i32,
        bypass_ram_cache: bool,
    ) -> Option<Arc<LabelTree>> {
        if !Self::is_allowed_map_id(map_id) {
            return None;
        }
        if !bypass_ram_cache
            && let Some(existing) = self.get_loaded_tree(map_id)
        {
            return Some(existing);
        }
        let path = self.tree_json_path(map_id);
        if !path.is_file() {
            return None;
        }
        let bytes = read_bytes_no_follow_bounded(&path, MAX_LABEL_TREE_JSON_BYTES).ok()?;
        let val: Value = serde_json::from_slice(&bytes).ok()?;
        let tree = Arc::new(LabelTree::from_hoyolab_tree_json(&val).ok()?);
        self.store_tree_lru(map_id, Arc::clone(&tree));
        Some(tree)
    }

    /// Evicts in-memory LRU indices/trees and removes stale compiled binaries (plus raw JSON
    /// caches when online) for one `map_id` or all maps (`None`) so the next access refreshes.
    pub fn invalidate_map_cache(&self, map_id: Option<i32>) {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match map_id {
                Some(mid) => {
                    guard.loaded_indices.retain(|(m, _)| *m != mid);
                    guard.loaded_trees.retain(|(m, _)| *m != mid);
                }
                None => {
                    guard.loaded_indices.clear();
                    guard.loaded_trees.clear();
                }
            }
            guard.last_error = None;
        }
        let targets: Vec<i32> = match map_id {
            Some(mid) if Self::is_allowed_map_id(mid) => vec![mid],
            Some(_) => Vec::new(),
            None => PERMANENT_MAP_IDS
                .iter()
                .filter_map(|&m| i32::try_from(m).ok())
                .collect(),
        };
        for mid in targets {
            let _ = gh_core::atomic_io::remove_file_no_follow(&self.pin_index_meta_path(mid));
            let _ = gh_core::atomic_io::remove_file_no_follow(&self.pin_index_bin_path(mid));
            if !self.offline {
                let _ = gh_core::atomic_io::remove_file_no_follow(&self.pts_json_path(mid));
                let _ = gh_core::atomic_io::remove_file_no_follow(&self.tree_json_path(mid));
            }
        }
    }

    fn is_disk_cache_stale(&self, map_id: i32) -> bool {
        let pts_stale =
            file_age_secs(&self.pts_json_path(map_id)).is_some_and(|age| age >= STALE_REVALIDATE_SECS);
        let tree_stale = file_age_secs(&self.tree_json_path(map_id))
            .is_some_and(|age| age >= STALE_REVALIDATE_SECS);
        pts_stale || tree_stale
    }

    /// 24h stale-while-revalidate background refresh: keeps serving the loaded index while
    /// fetching fresh static JSONs on a `BelowNormal` thread, then atomically swaps the LRU.
    fn schedule_background_revalidate(self: &Arc<Self>, map_id: i32) {
        if self.offline || !Self::is_allowed_map_id(map_id) || !self.is_disk_cache_stale(map_id) {
            return;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.inflight_revalidates.insert(map_id) {
                return;
            }
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("gh-local-reval-{map_id}"))
            .spawn(move || {
                apply_worker_priority(WorkerPriority::BelowNormal);
                let _ = crate::cross_map_service::ensure_hoyolab_tree_cache_blocking(
                    &this.cache_dir,
                    i64::from(map_id),
                    true,
                );
                let refreshed = crate::cross_map_service::ensure_hoyolab_raw_cache_blocking(
                    &this.cache_dir,
                    i64::from(map_id),
                    true,
                )
                .is_ok();
                if refreshed
                    && this
                        .load_or_build_from_disk_inner(map_id, true)
                        .ok()
                        .flatten()
                        .is_some()
                {
                    this.notify_ready(map_id, true, false);
                }
                this.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inflight_revalidates
                    .remove(&map_id);
            });
        if spawned.is_err() {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .inflight_revalidates
                .remove(&map_id);
        }
    }

    /// Schedules non-blocking `BelowNormal` loading (and optional public static fetch if missing).
    pub fn ensure_map_loading_async(
        self: &Arc<Self>,
        map_id: i32,
        on_ready: Option<ReadyCallback>,
    ) {
        if !Self::is_allowed_map_id(map_id) {
            return;
        }
        if self.get_loaded_index(map_id).is_some() {
            self.schedule_background_revalidate(map_id);
            return;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.inflight_loads.contains(&map_id) {
                if let Some(cb) = on_ready {
                    guard
                        .inflight_callbacks
                        .entry(map_id)
                        .or_default()
                        .push(cb);
                }
                return;
            }
            guard.inflight_loads.insert(map_id);
            if let Some(cb) = on_ready {
                guard
                    .inflight_callbacks
                    .entry(map_id)
                    .or_default()
                    .push(cb);
            }
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("gh-local-cat-{map_id}"))
            .spawn(move || {
                apply_worker_priority(WorkerPriority::BelowNormal);
                // Fetch & surface lightweight label/tree first so sidebar categories show immediately
                // while the much larger point/list downloads in the same worker.
                if this.get_loaded_tree(map_id).is_none() {
                    let tree_ready = this.load_label_tree_from_disk(map_id).is_some()
                        || (!this.offline
                            && crate::cross_map_service::ensure_hoyolab_tree_cache_blocking(
                                &this.cache_dir,
                                i64::from(map_id),
                                false,
                            )
                            .is_ok()
                            && this.load_label_tree_from_disk(map_id).is_some());
                    if tree_ready {
                        this.notify_ready(map_id, true, false);
                    }
                }
                let mut loaded_from_existing_disk = false;
                let result = match this.load_or_build_from_disk(map_id) {
                    Ok(Some(_)) => {
                        loaded_from_existing_disk = true;
                        Ok(true)
                    }
                    Ok(None) if !this.offline => {
                        match crate::cross_map_service::ensure_hoyolab_raw_cache_blocking(
                            &this.cache_dir,
                            i64::from(map_id),
                            false,
                        ) {
                            Ok(()) => this.load_or_build_from_disk(map_id).map(|o| o.is_some()),
                            Err(e) => Err(e),
                        }
                    }
                    Ok(None) => Ok(false),
                    Err(e) => Err(e),
                };
                let ready = match result {
                    Ok(ok) => ok,
                    Err(e) => {
                        let mut guard = this.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.last_error = Some(sanitize_cat_error(&e.to_string()));
                        false
                    }
                };
                this.notify_ready(map_id, ready, true);
                if loaded_from_existing_disk {
                    this.schedule_background_revalidate(map_id);
                }
            });
        if spawned.is_err() {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.inflight_loads.remove(&map_id);
            guard.inflight_callbacks.remove(&map_id);
        }
    }

    pub fn loaded_pin_index_bytes(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .loaded_indices
            .iter()
            .map(|(_, idx)| idx.approx_heap_bytes())
            .sum()
    }

    pub fn diagnostics_summary(&self) -> Value {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let loaded_maps: Vec<Value> = guard
            .loaded_indices
            .iter()
            .map(|(mid, idx)| {
                json!({
                    "map_id": mid,
                    "pin_count": idx.pin_count(),
                    "approx_heap_bytes": idx.approx_heap_bytes(),
                })
            })
            .collect();
        let total_bytes: usize = guard
            .loaded_indices
            .iter()
            .map(|(_, idx)| idx.approx_heap_bytes())
            .sum();
        json!({
            "loaded_maps": loaded_maps,
            "pin_index_bytes": total_bytes,
            "loaded_trees": guard.loaded_trees.len(),
            "inflight_loads": guard.inflight_loads.len(),
            "offline": self.offline,
            "last_error": guard.last_error,
        })
    }
}

fn sanitize_cat_error(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_net_local_cat_{label}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_sample_map(dir: &std::path::Path, map_id: i32, pin_id: i64, icon_sign: i64) {
        let pts = json!({
            "retcode": 0,
            "data": {
                "point_list": [{
                    "id": pin_id,
                    "label_id": 5,
                    "x_pos": -5075.0,
                    "y_pos": -7185.0,
                    "display_state": 1,
                    "area_id": 2,
                    "z_level": 0,
                    "icon_sign": icon_sign,
                    "point_group": null
                }]
            }
        });
        std::fs::write(
            dir.join(format!("crossmap_hoyo_pts_map{map_id}_v1.json")),
            serde_json::to_vec(&pts).unwrap(),
        )
        .unwrap();
        let tree = json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1,
                    "name": "Oculi",
                    "icon": "https://evil.invalid/bad.png",
                    "children": [{
                        "id": 5,
                        "name": "Anemoculus",
                        "icon": "https://act-webstatic.hoyoverse.com/map_manage/a.png",
                        "children": []
                    }]
                }]
            }
        });
        std::fs::write(
            dir.join(format!("crossmap_hoyo_tree_map{map_id}_v1.json")),
            serde_json::to_vec(&tree).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn builds_reuses_and_rebuilds_bin_index_and_evicts_lru() {
        let dir = temp_dir("lru");
        write_sample_map(&dir, 2, 1001, 2);
        write_sample_map(&dir, 7, 2001, 0);
        write_sample_map(&dir, 9, 3001, 1);

        let mgr = LocalCatalogManager::new(dir.clone(), true);
        assert!(mgr.load_or_build_from_disk(999).is_err());

        let m2 = mgr.load_or_build_from_disk(2).unwrap().unwrap();
        assert_eq!(m2.pin_count(), 1);
        assert!(!m2.get_by_id(1001).unwrap().is_underground());
        assert!(dir.join("pin_index_m2_v1.bin").is_file());
        assert!(dir.join("pin_index_m2_v1.meta").is_file());

        let tree = mgr.get_loaded_tree(2).unwrap();
        assert_eq!(tree.lookup_name(5), Some("Anemoculus"));
        assert_eq!(tree.lookup_icon_url(1), None);

        // Sidecar fast path loads matching binary index cleanly without rewriting it.
        let bin_mtime_before = std::fs::metadata(dir.join("pin_index_m2_v1.bin"))
            .unwrap()
            .modified()
            .unwrap();
        let mgr_fast = LocalCatalogManager::new(dir.clone(), true);
        let m2_fast = mgr_fast.load_or_build_from_disk(2).unwrap().unwrap();
        assert_eq!(m2_fast.pin_count(), 1);
        let bin_mtime_after = std::fs::metadata(dir.join("pin_index_m2_v1.bin"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(bin_mtime_before, bin_mtime_after);

        // Changing source JSON invalidates the old .bin fingerprint and triggers rebuild.
        write_sample_map(&dir, 2, 1002, 1);
        // The new JSON is as long as the old one, so only its time differs, and on a fast Linux disk both writes can
        // fall into the same clock tick.
        std::fs::File::options()
            .write(true)
            .open(dir.join("crossmap_hoyo_pts_map2_v1.json"))
            .unwrap()
            .set_modified(bin_mtime_before + std::time::Duration::from_secs(1))
            .unwrap();
        let mgr2 = LocalCatalogManager::new(dir.clone(), true);
        let m2_rebuilt = mgr2.load_or_build_from_disk(2).unwrap().unwrap();
        assert!(m2_rebuilt.get_by_id(1002).unwrap().is_underground());
        assert!(m2_rebuilt.get_by_id(1001).is_none());

        // 2-map LRU eviction.
        let _ = mgr2.load_or_build_from_disk(7).unwrap().unwrap();
        let _ = mgr2.load_or_build_from_disk(9).unwrap().unwrap();
        assert!(mgr2.get_loaded_index(2).is_none());
        assert!(mgr2.get_loaded_index(7).is_some());
        assert!(mgr2.get_loaded_index(9).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_catalog_coalesces_concurrent_on_ready_callbacks_and_fires_default_listener() {
        let dir = temp_dir("coalesce");
        write_sample_map(&dir, 37, 2001, 0);
        let mgr = Arc::new(LocalCatalogManager::new(dir.clone(), true));

        let (def_tx, def_rx) = std::sync::mpsc::channel();
        mgr.set_default_on_ready(Arc::new(move |mid| {
            let _ = def_tx.send(mid);
        }));

        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        mgr.ensure_map_loading_async(
            37,
            Some(Arc::new(move |mid| {
                let _ = tx1.send(mid);
            })),
        );
        mgr.ensure_map_loading_async(
            37,
            Some(Arc::new(move |mid| {
                let _ = tx2.send(mid);
            })),
        );

        assert_eq!(
            rx1.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            37
        );
        assert_eq!(
            rx2.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            37
        );
        assert_eq!(
            def_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            37
        );
        // Wait for worker cleanup so `inflight_loads` is cleared and index is loaded.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while mgr.is_loading(37) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(mgr.get_loaded_index(37).is_some());
        assert!(!mgr.is_loading(37));

        // Invalidate single map clears RAM LRU + compiled bin/meta (preserving offline JSON).
        mgr.invalidate_map_cache(Some(37));
        assert!(mgr.get_loaded_index(37).is_none());
        assert!(mgr.get_loaded_tree(37).is_none());
        assert!(!dir.join("pin_index_m37_v1.bin").exists());
        assert!(!dir.join("pin_index_m37_v1.meta").exists());
        assert!(dir.join("crossmap_hoyo_pts_map37_v1.json").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
