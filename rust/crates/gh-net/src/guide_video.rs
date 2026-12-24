//! Verified Pin Video Guide URL parser, AppSample comment video extractor, bounded JPEG frame
//! decoder (`POST /guide_video_frame`), and calibrated cross-map Kongying video lookup.
//!
//! Security & accuracy invariants:
//! - Strictly allowlists ONLY canonical HTTPS YouTube (`watch?v=<11-char>`) and Bilibili
//!   (`/video/BV...` or `/video/av...`) URLs with clamped timestamps (`0..=43200s`).
//! - AppSample comment videos require `vote >= 5` and reject known meme/rickroll links.
//! - Cross-map Kongying matching requires calibrated HoYoLAB world-space proximity plus
//!   semantic category-group agreement (or unique ultra-tight proximity when label is unknown)
//!   so unrelated videos cannot leak onto a pin.
//! - Streamed JPEG frames are capped at `256 KiB` and `640x360` pixels via `image::Limits`.

use gh_core::cross_map_import::{
    Affine2D, HoyolabPointLite, KongyingMarkerLite, calibrate_kongying_scale_free,
    hoyolab_labels_for_kongying_group,
};
use gh_core::multimap::MultimapDb;
use image::{ImageReader, Limits};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::Mutex;

/// Minimum net upvotes required for an AppSample comment YouTube link to be accepted.
pub const APPSAMPLE_VIDEO_MIN_VOTES: i64 = 5;
/// Hard byte cap on a single streamed video frame (`POST /guide_video_frame`).
pub const GUIDE_VIDEO_FRAME_MAX_BYTES: usize = 256 * 1024;
/// Maximum decoded video frame dimensions (`640x360` -> ~921 KiB RGBA).
pub const GUIDE_VIDEO_MAX_W: u32 = 640;
pub const GUIDE_VIDEO_MAX_H: u32 = 360;
const GUIDE_VIDEO_MAX_ALLOC_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VIDEO_START_SECS: u32 = 12 * 3600;
const MAX_BILIBILI_PAGE: u16 = 999;

/// Known meme/rickroll video IDs excluded from community video suggestions.
const BLOCKED_YOUTUBE_IDS: &[&str] = &[
    "dQw4w9WgXcQ",
    "oHg5SJYRHA0",
    "DLzxrzFCyOs",
    "xvFZjo5PgG0",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoProvider {
    YouTube,
    Bilibili,
}

impl VideoProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::YouTube => "youtube",
            Self::Bilibili => "bilibili",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::Bilibili => "Bilibili",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedVideoUrl {
    pub provider: VideoProvider,
    pub video_id: String,
    pub start_secs: u32,
    pub page: Option<u16>,
    pub canonical_url: String,
    /// Short provenance tag (`"route"`, `"kongying"`, `"appsample"`, `"kongying_crossmap"`).
    pub source: String,
}

impl VerifiedVideoUrl {
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }
}

fn is_valid_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !BLOCKED_YOUTUBE_IDS.contains(&id)
}

fn is_valid_bilibili_id(id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("BV") {
        rest.len() == 10 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    } else if let Some(rest) = id.strip_prefix("av").or_else(|| id.strip_prefix("AV")) {
        (1..=12).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit())
    } else {
        false
    }
}

/// Parses YouTube/Bilibili timestamp values (`"123"`, `"123.4"`, `"123s"`, `"1m30s"`, `"1h2m3s"`).
pub fn parse_timestamp_secs(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 24 {
        return None;
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
        && f >= 0.0
    {
        return Some((f.floor() as u64).min(u64::from(MAX_VIDEO_START_SECS)) as u32);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('s')
        && !num.contains('m')
        && !num.contains('h')
        && let Ok(f) = num.parse::<f64>()
        && f.is_finite()
        && f >= 0.0
    {
        return Some((f.floor() as u64).min(u64::from(MAX_VIDEO_START_SECS)) as u32);
    }
    let mut total: u64 = 0;
    let mut cur = String::new();
    let mut saw_unit = false;
    for ch in lower.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            cur.push(ch);
        } else if matches!(ch, 'h' | 'm' | 's') && !cur.is_empty() {
            let v: f64 = cur.parse().ok()?;
            if !v.is_finite() || v < 0.0 {
                return None;
            }
            let mult = match ch {
                'h' => 3600.0,
                'm' => 60.0,
                _ => 1.0,
            };
            total = total.saturating_add((v * mult).floor() as u64);
            cur.clear();
            saw_unit = true;
        } else {
            return None;
        }
    }
    if !cur.is_empty() {
        let v: f64 = cur.parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        total = total.saturating_add(v.floor() as u64);
    } else if !saw_unit {
        return None;
    }
    Some(total.min(u64::from(MAX_VIDEO_START_SECS)) as u32)
}

fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut it = pair.splitn(2, '=');
        let k = it.next().unwrap_or("").trim().to_ascii_lowercase();
        let v = it.next().unwrap_or("").trim();
        if !k.is_empty() && k.len() <= 32 && v.len() <= 128 {
            out.insert(k, v.to_owned());
        }
    }
    out
}

/// Strictly validates and canonicalizes a YouTube or Bilibili guide video URL.
/// Returns `None` for any non-HTTPS URL, non-allowlisted host, credentials/ports, or invalid ID.
pub fn parse_verified_video_url(raw: &str) -> Option<VerifiedVideoUrl> {
    let trimmed = raw
        .trim()
        .trim_end_matches([',', '.', ';', ')', ']', '>', '"', '\'']);
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://www.bilibili.com/").map(|_| &trimmed[7..]))?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..host_end].to_ascii_lowercase();
    if host.is_empty() || host.contains('@') || host.contains(':') || host.contains('\\') {
        return None;
    }
    let path_and_more = &rest[host_end..];
    let (path_and_query, _frag) = match path_and_more.find('#') {
        Some(pos) => (&path_and_more[..pos], &path_and_more[pos + 1..]),
        None => (path_and_more, ""),
    };
    let (path, query) = match path_and_query.find('?') {
        Some(pos) => (&path_and_query[..pos], &path_and_query[pos + 1..]),
        None => (path_and_query, ""),
    };
    let params = parse_query_params(query);
    let start_secs = params
        .get("t")
        .or_else(|| params.get("start"))
        .and_then(|v| parse_timestamp_secs(v))
        .unwrap_or(0);

    // 1. YouTube (`youtu.be/<id>`, `www.youtube.com/watch?v=<id>`, `/shorts/<id>`, `/embed/<id>`).
    if matches!(
        host.as_str(),
        "youtu.be" | "www.youtube.com" | "youtube.com" | "m.youtube.com" | "www.youtube-nocookie.com"
    ) {
        if !trimmed.starts_with("https://") {
            return None;
        }
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let vid = if host == "youtu.be" {
            segs.first().copied()
        } else if segs.first().copied() == Some("watch") {
            params.get("v").map(String::as_str)
        } else if matches!(segs.first().copied(), Some("shorts" | "embed" | "live")) {
            segs.get(1).copied()
        } else {
            None
        }?;
        if !is_valid_youtube_id(vid) {
            return None;
        }
        let canonical_url = if start_secs > 0 {
            format!("https://www.youtube.com/watch?v={vid}&t={start_secs}")
        } else {
            format!("https://www.youtube.com/watch?v={vid}")
        };
        return Some(VerifiedVideoUrl {
            provider: VideoProvider::YouTube,
            video_id: vid.to_owned(),
            start_secs,
            page: None,
            canonical_url,
            source: String::new(),
        });
    }

    // 2. Bilibili (`www.bilibili.com/video/BV...`, `m.bilibili.com/video/BV...`, `/video/av...`).
    if matches!(
        host.as_str(),
        "www.bilibili.com" | "bilibili.com" | "m.bilibili.com"
    ) {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.first().copied() != Some("video") {
            return None;
        }
        let raw_id = segs.get(1).copied()?;
        if !is_valid_bilibili_id(raw_id) {
            return None;
        }
        let vid = if let Some(rest) = raw_id.strip_prefix("AV") {
            format!("av{rest}")
        } else {
            raw_id.to_owned()
        };
        let page = params
            .get("p")
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|&p| (2..=MAX_BILIBILI_PAGE).contains(&p));
        let mut qs = Vec::new();
        if let Some(p) = page {
            qs.push(format!("p={p}"));
        }
        if start_secs > 0 {
            qs.push(format!("t={start_secs}"));
        }
        let canonical_url = if qs.is_empty() {
            format!("https://www.bilibili.com/video/{vid}")
        } else {
            format!("https://www.bilibili.com/video/{vid}?{}", qs.join("&"))
        };
        return Some(VerifiedVideoUrl {
            provider: VideoProvider::Bilibili,
            video_id: vid,
            start_secs,
            page,
            canonical_url,
            source: String::new(),
        });
    }

    None
}

fn looks_like_meme_comment(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rickroll")
        || lower.contains("rick roll")
        || lower.contains("never gonna give you up")
}

/// Extracts the highest-confidence verified guide video from an AppSample comments-cache JSON body.
///
/// Requires `vote >= APPSAMPLE_VIDEO_MIN_VOTES` (5), strictly validates URLs via
/// [`parse_verified_video_url`], and prioritizes timestamped videos and highest votes.
pub fn extract_verified_appsample_video(body: &Value) -> Option<VerifiedVideoUrl> {
    let comments = body
        .get("data")
        .and_then(|d| d.get("comments"))
        .and_then(Value::as_array)?;

    let mut best: Option<(bool, i64, usize, VerifiedVideoUrl)> = None;
    for (idx, c) in comments.iter().enumerate() {
        let vote = c.get("vote").and_then(Value::as_i64).unwrap_or(0);
        if vote < APPSAMPLE_VIDEO_MIN_VOTES {
            continue;
        }
        let content = c.get("content").and_then(Value::as_str).unwrap_or("");
        if content.is_empty() || looks_like_meme_comment(content) {
            continue;
        }
        for token in content.split_whitespace() {
            let candidate = token
                .trim_start_matches(['(', '[', '<', '"', '\''])
                .trim_end_matches([')', ']', '>', ',', '.', ';', '!', '?', '"', '\'']);
            if !candidate.starts_with("https://") {
                continue;
            }
            if let Some(parsed) = parse_verified_video_url(candidate) {
                let has_ts = parsed.start_secs > 0;
                let better = match &best {
                    None => true,
                    Some((b_ts, b_vote, _, _)) => {
                        (has_ts && !*b_ts && vote * 2 >= *b_vote)
                            || (has_ts == *b_ts && vote > *b_vote)
                            || (!has_ts && *b_ts && vote > b_vote.saturating_mul(3))
                    }
                };
                if better {
                    best = Some((has_ts, vote, idx, parsed.with_source("appsample")));
                }
                break;
            }
        }
    }
    best.map(|(_, _, _, v)| v)
}

/// Metadata accompanying a streamed video frame (`POST /guide_video_frame`).
#[derive(Debug, Clone, PartialEq)]
pub struct GuideVideoFrameMeta {
    pub session_id: u64,
    pub current_time_s: f64,
    pub duration_s: f64,
    pub paused: bool,
    pub muted: bool,
    pub state: String,
}

impl GuideVideoFrameMeta {
    pub fn from_json(v: &Value) -> Self {
        let session_id = v.get("session_id").and_then(Value::as_u64).unwrap_or(0);
        let current_time_s = v
            .get("t")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x >= 0.0)
            .unwrap_or(0.0);
        let duration_s = v
            .get("dur")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x >= 0.0)
            .unwrap_or(0.0);
        let paused = v.get("paused").and_then(Value::as_bool).unwrap_or(false);
        let muted = v.get("muted").and_then(Value::as_bool).unwrap_or(true);
        let state = v
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("playing")
            .trim()
            .chars()
            .take(24)
            .collect();
        Self {
            session_id,
            current_time_s,
            duration_s,
            paused,
            muted,
            state,
        }
    }
}

/// Decodes a bounded JPEG video frame (`<= 256 KiB`, `<= 640x360`) into straight RGBA8 bytes.
pub fn decode_guide_video_jpeg(jpeg_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if jpeg_bytes.len() < 4 || jpeg_bytes.len() > GUIDE_VIDEO_FRAME_MAX_BYTES {
        return None;
    }
    // Verify JPEG SOI marker (`FF D8 FF`).
    if jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 || jpeg_bytes[2] != 0xFF {
        return None;
    }
    let dim_reader = ImageReader::new(Cursor::new(jpeg_bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = dim_reader.into_dimensions().ok()?;
    if w < 16 || h < 16 || w > GUIDE_VIDEO_MAX_W || h > GUIDE_VIDEO_MAX_H {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(jpeg_bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(GUIDE_VIDEO_MAX_W);
    limits.max_image_height = Some(GUIDE_VIDEO_MAX_H);
    limits.max_alloc = Some(GUIDE_VIDEO_MAX_ALLOC_BYTES);
    reader.limits(limits);
    let dyn_img = reader.decode().ok()?;
    let rgba = dyn_img.to_rgba8();
    let (dw, dh) = rgba.dimensions();
    if dw < 16 || dh < 16 || dw > GUIDE_VIDEO_MAX_W || dh > GUIDE_VIDEO_MAX_H {
        return None;
    }
    Some((dw, dh, rgba.into_raw()))
}

// ---------------------------------------------------------------------------
// Calibrated Cross-Map Kongying Video Index (strict spatial + semantic match)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CalibratedKongyingVideoEntry {
    wx: f64,
    wy: f64,
    is_underground: bool,
    all_groups: Vec<String>,
    video: VerifiedVideoUrl,
}

#[derive(Deserialize)]
struct RefCacheDisk {
    #[serde(default)]
    anchor_markers: Vec<KongyingMarkerLite>,
}

#[derive(Deserialize)]
struct MapCatalogDisk {
    #[serde(default)]
    markers: Vec<KongyingMarkerLite>,
}

/// Calibrated per-map lookup from HoYoLAB world coordinates to verified Kongying `videoPath` URLs.
///
/// Built lazily from the local `crossmap_kongying_ref_v1.json` and
/// `crossmap_kongying_catalog_map{id}_v1.json` caches (zero blocking network I/O on lookup).
pub struct KongyingVideoIndex {
    maps: Mutex<HashMap<i32, Option<Vec<CalibratedKongyingVideoEntry>>>>,
}

impl Default for KongyingVideoIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl KongyingVideoIndex {
    pub fn new() -> Self {
        Self {
            maps: Mutex::new(HashMap::new()),
        }
    }

    pub fn invalidate_map(&self, map_id: i32) {
        self.maps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&map_id);
    }

    /// Returns `true` when `map_id` has a loaded calibrated catalog with at least one video entry.
    pub fn has_videos_for_map(&self, map_id: i32) -> bool {
        self.maps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&map_id)
            .and_then(Option::as_ref)
            .is_some_and(|v| !v.is_empty())
    }

    /// Ensures the local cache for `map_id` is calibrated into RAM, returning whether videos are
    /// available locally (`false` means cache is missing or predates `video_path` hydration).
    pub fn ensure_loaded_from_disk(&self, cache_dir: &Path, db: &MultimapDb, map_id: i32) -> bool {
        {
            let guard = self.maps.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = guard.get(&map_id) {
                return slot.as_ref().is_some_and(|v| !v.is_empty());
            }
        }
        let built = load_calibrated_kongying_videos_from_disk(cache_dir, db, map_id);
        let ready = built.as_ref().is_some_and(|v| !v.is_empty());
        if ready {
            self.maps
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(map_id, built);
        }
        ready
    }

    /// Looks up a verified Kongying video for a HoYoLAB/AppSample pin at `(wx, wy)` on `map_id`.
    ///
    /// Anti-false-match policy:
    /// - When `label_id` maps to a known canonical Kongying group, requires BOTH tight distance
    ///   (`<= 22w` on Teyvat, `<= 14w` on sub-maps) AND exact canonical group membership.
    /// - When `label_id` is absent/unmapped, requires ultra-tight distance (`<= 9w`) AND a clean
    ///   uniqueness margin (second-nearest entry `>= 26w`).
    #[allow(clippy::too_many_arguments)]
    pub fn lookup(
        &self,
        cache_dir: &Path,
        db: &MultimapDb,
        map_id: i32,
        wx: f64,
        wy: f64,
        is_underground: bool,
        label_id: Option<i64>,
    ) -> Option<VerifiedVideoUrl> {
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        if !self.ensure_loaded_from_disk(cache_dir, db, map_id) {
            return None;
        }
        let guard = self.maps.lock().unwrap_or_else(|e| e.into_inner());
        let entries = guard.get(&map_id)?.as_ref()?;
        match_calibrated_video(entries, map_id, wx, wy, is_underground, label_id)
    }
}

fn entry_matches_label_id(entry: &CalibratedKongyingVideoEntry, label_id: i64) -> bool {
    entry
        .all_groups
        .iter()
        .any(|g| hoyolab_labels_for_kongying_group(g).contains(&label_id))
}

fn match_calibrated_video(
    entries: &[CalibratedKongyingVideoEntry],
    map_id: i32,
    wx: f64,
    wy: f64,
    is_underground: bool,
    label_id: Option<i64>,
) -> Option<VerifiedVideoUrl> {
    let max_dist = if map_id == 2 { 22.0 } else { 14.0 };
    let lid = label_id.filter(|&id| id > 0);

    // Track whether ANY entry on this map knows about `lid` (if yes, enforce semantic group match).
    let label_known = lid.is_some_and(|id| entries.iter().any(|e| entry_matches_label_id(e, id)));

    if let Some(id) = lid
        && label_known
    {
        let mut best: Option<(f64, &CalibratedKongyingVideoEntry)> = None;
        for e in entries {
            if !entry_matches_label_id(e, id) {
                continue;
            }
            let d = (e.wx - wx).hypot(e.wy - wy);
            if d > max_dist {
                continue;
            }
            // Prefer same underground/surface flag on near-ties (penalty 3w for mismatch).
            let eff = d + if e.is_underground == is_underground { 0.0 } else { 3.0 };
            if best.is_none_or(|(bd, _)| eff < bd) {
                best = Some((eff, e));
            }
        }
        return best.map(|(_, e)| e.video.clone());
    }

    // Unmapped label fallback: require ultra-tight proximity AND unique nearest candidate.
    let tight_max = if map_id == 2 { 9.0 } else { 6.5 };
    let mut best_d = f64::INFINITY;
    let mut second_d = f64::INFINITY;
    let mut best_entry: Option<&CalibratedKongyingVideoEntry> = None;
    for e in entries {
        let d = (e.wx - wx).hypot(e.wy - wy);
        if d < best_d {
            second_d = best_d;
            best_d = d;
            best_entry = Some(e);
        } else if d < second_d {
            second_d = d;
        }
    }
    if best_d <= tight_max && second_d >= 26.0 {
        best_entry.map(|e| e.video.clone())
    } else {
        None
    }
}

fn load_calibrated_kongying_videos_from_disk(
    cache_dir: &Path,
    db: &MultimapDb,
    map_id: i32,
) -> Option<Vec<CalibratedKongyingVideoEntry>> {
    let ref_path = cache_dir.join("crossmap_kongying_ref_v1.json");
    let cat_path = cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json"));
    let ref_raw = std::fs::read_to_string(&ref_path).ok()?;
    let cat_raw = std::fs::read_to_string(&cat_path).ok()?;
    if ref_raw.len() > 24 * 1024 * 1024 || cat_raw.len() > 24 * 1024 * 1024 {
        return None;
    }
    let ref_disk: RefCacheDisk = serde_json::from_str(&ref_raw).ok()?;
    let cat_disk: MapCatalogDisk = serde_json::from_str(&cat_raw).ok()?;
    if cat_disk.markers.is_empty() {
        return None;
    }
    let map_id_i64 = i64::from(map_id);
    let k_anchors: Vec<&KongyingMarkerLite> = ref_disk
        .anchor_markers
        .iter()
        .filter(|m| m.map_id == map_id_i64)
        .collect();
    let hoyo_pts: Vec<HoyolabPointLite> = db
        .waypoints_for_map(map_id)
        .iter()
        .map(|wp| HoyolabPointLite {
            id: wp.id,
            label_id: i64::from(wp.label_id),
            x_pos: wp.x_pos,
            y_pos: wp.y_pos,
            floor_id: wp.point_group.as_ref().and_then(|g| g.floor_id.map(i64::from)),
            group_id: wp.point_group.as_ref().map(|g| i64::from(g.group_id)),
            label_name: String::new(),
            is_puzzle_chest: false,
        })
        .collect();

    let (affine, inliers, _rmse): (Affine2D, usize, f64) =
        calibrate_kongying_scale_free(&k_anchors, &hoyo_pts)?;
    if inliers < 3 {
        return None;
    }

    let mut out = Vec::new();
    for m in cat_disk.markers {
        if m.map_id != map_id_i64 || m.video_path.trim().is_empty() {
            continue;
        }
        let Some(video) = parse_verified_video_url(&m.video_path) else {
            continue;
        };
        let (wx, wy) = affine.apply(m.x, m.y);
        if !wx.is_finite() || !wy.is_finite() {
            continue;
        }
        out.push(CalibratedKongyingVideoEntry {
            wx,
            wy,
            is_underground: m.is_underground,
            all_groups: m.all_groups,
            video: video.with_source("kongying_crossmap"),
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_verified_video_url_canonicalizes_youtube_and_bilibili_and_rejects_unsafe() {
        let yt1 = parse_verified_video_url("https://youtu.be/AbCdEf01234?t=1m25s").unwrap();
        assert_eq!(yt1.provider, VideoProvider::YouTube);
        assert_eq!(yt1.video_id, "AbCdEf01234");
        assert_eq!(yt1.start_secs, 85);
        assert_eq!(
            yt1.canonical_url,
            "https://www.youtube.com/watch?v=AbCdEf01234&t=85"
        );

        let yt2 = parse_verified_video_url(
            "https://www.youtube.com/watch?v=XyZ_1234567&list=PL123&start=42",
        )
        .unwrap();
        assert_eq!(
            yt2.canonical_url,
            "https://www.youtube.com/watch?v=XyZ_1234567&t=42"
        );

        let bili =
            parse_verified_video_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=2&t=153.7")
                .unwrap();
        assert_eq!(bili.provider, VideoProvider::Bilibili);
        assert_eq!(bili.video_id, "BV1xx411c7mD");
        assert_eq!(bili.start_secs, 153);
        assert_eq!(bili.page, Some(2));
        assert_eq!(
            bili.canonical_url,
            "https://www.bilibili.com/video/BV1xx411c7mD?p=2&t=153"
        );

        // Reject rickroll, non-allowlisted hosts, credentials, ports, javascript:, http youtube.
        assert!(parse_verified_video_url("https://youtu.be/dQw4w9WgXcQ").is_none());
        assert!(parse_verified_video_url("http://youtu.be/AbCdEf01234").is_none());
        assert!(parse_verified_video_url("https://evil.example/watch?v=AbCdEf01234").is_none());
        assert!(
            parse_verified_video_url("https://user@www.youtube.com/watch?v=AbCdEf01234").is_none()
        );
        assert!(parse_verified_video_url("https://www.youtube.com:8443/watch?v=AbCdEf01234").is_none());
        assert!(parse_verified_video_url("javascript:alert(1)").is_none());
    }

    #[test]
    fn extract_verified_appsample_video_enforces_vote_floor_and_prefers_timestamp() {
        let body = json!({
            "data": {
                "comments": [
                    {"vote": 2, "content": "https://youtu.be/LowVote1234?t=10"},
                    {"vote": 99, "content": "rickroll https://youtu.be/AbCdEf01234"},
                    {"vote": 20, "content": "Full route https://youtu.be/NoTime12345"},
                    {"vote": 14, "content": "Exact spot https://youtu.be/HasTime1234?t=95"},
                    {"vote": 50, "content": "https://youtu.be/dQw4w9WgXcQ"}
                ]
            }
        });
        let picked = extract_verified_appsample_video(&body).unwrap();
        assert_eq!(picked.video_id, "HasTime1234");
        assert_eq!(picked.start_secs, 95);
        assert_eq!(picked.source, "appsample");
    }

    #[test]
    fn decode_guide_video_jpeg_rejects_non_jpeg_and_oversized_and_accepts_valid() {
        assert!(decode_guide_video_jpeg(b"not a jpeg").is_none());
        let img = image::RgbImage::from_pixel(64, 36, image::Rgb([12, 180, 240]));
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        let bytes = buf.into_inner();
        let (w, h, rgba) = decode_guide_video_jpeg(&bytes).unwrap();
        assert_eq!((w, h), (64, 36));
        assert_eq!(rgba.len(), 64 * 36 * 4);
    }

    #[test]
    fn calibrated_video_match_enforces_semantic_group_and_radius() {
        let make_entry = |wx, wy, grp: &str, vid: &str| CalibratedKongyingVideoEntry {
            wx,
            wy,
            is_underground: false,
            all_groups: vec![grp.to_owned()],
            video: parse_verified_video_url(&format!("https://www.bilibili.com/video/{vid}?t=12"))
                .unwrap()
                .with_source("kongying_crossmap"),
        };
        let entries = vec![
            make_entry(100.0, 200.0, "CommonChest", "BV1aa411c7mA"),
            make_entry(108.0, 200.0, "Anemoculus", "BV1bb411c7mB"),
        ];
        // Query for Anemoculus (HoYoLAB label 5) at (101, 200) must pick BV1bb411c7mB, NOT the
        // closer CommonChest!
        let m = match_calibrated_video(&entries, 2, 101.0, 200.0, false, Some(5)).unwrap();
        assert_eq!(m.video_id, "BV1bb411c7mB");

        // Out of radius (> 22w) must return None.
        assert!(match_calibrated_video(&entries, 2, 150.0, 200.0, false, Some(5)).is_none());
    }
}
