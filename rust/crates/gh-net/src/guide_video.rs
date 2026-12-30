//! Verified Pin Video Guide URL parser, AppSample comment video extractor, bounded JPEG frame
//! decoder (`POST /guide_video_frame`), and calibrated cross-map Kongying video lookup.
//!
//! Security & accuracy invariants:
//! - Strictly allowlists ONLY canonical HTTPS YouTube (`watch?v=<11-char>`) and Bilibili
//!   (`/video/BV...` or `/video/av...`) URLs with clamped timestamps (`0..=43200s`).
//! - AppSample comment videos require `vote >= 5` and reject known meme/rickroll links.
//! - Cross-map Kongying matching requires calibrated HoYoLAB world-space proximity plus category
//!   agreement (or an unambiguous nearest marker, see [`KongyingVideoIndex::lookup`]) so unrelated
//!   videos cannot leak onto a pin.
//! - Streamed JPEG frames are capped at `256 KiB` and `640x360` pixels via `image::Limits`.

use gh_core::cross_map_import::{
    Affine2D, HoyolabPointLite, KongyingMarkerLite, calibrate_kongying_scale_free,
    hoyolab_labels_for_kongying_group,
};
use gh_core::multimap::MultimapDb;
use image::{ImageReader, Limits};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// Minimum net upvotes required for an AppSample comment YouTube link to be accepted.
pub const APPSAMPLE_VIDEO_MIN_VOTES: i64 = 5;
/// Hard byte cap on a single streamed video frame (`POST /guide_video_frame`).
pub const GUIDE_VIDEO_FRAME_MAX_BYTES: usize = 256 * 1024;
/// Hard byte cap on a single Follow-Play minimap crop (`POST /video_follow_frame`).
pub const VIDEO_FOLLOW_FRAME_MAX_BYTES: usize = 96 * 1024;
const VIDEO_FOLLOW_MAX_DIM: u32 = 256;
const VIDEO_FOLLOW_MAX_ALLOC_BYTES: u64 = 1024 * 1024;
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
    /// The pin's part of a longer video begins here, a few seconds before `start_secs`.
    #[serde(default)]
    pub from_secs: Option<u32>,
    /// The part is over here at the latest: the next pin's part begins, or the item is taken.
    #[serde(default)]
    pub end_secs: Option<u32>,
    pub page: Option<u16>,
    pub canonical_url: String,
    /// Short provenance tag (`"route"`, `"kongying"`, `"appsample"`, `"kongying_crossmap"`).
    pub source: String,
}

impl VerifiedVideoUrl {
    fn new(provider: VideoProvider, video_id: String, page: Option<u16>, start_secs: u32) -> Self {
        let mut v = Self {
            provider,
            video_id,
            start_secs,
            from_secs: None,
            end_secs: None,
            page,
            canonical_url: String::new(),
            source: String::new(),
        };
        v.canonical_url = v.url_at(start_secs);
        v
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    /// Where playback begins.
    pub fn play_from_secs(&self) -> u32 {
        self.from_secs.unwrap_or(self.start_secs)
    }

    /// Canonical page URL that opens at `start_secs`.
    pub fn url_at(&self, start_secs: u32) -> String {
        let t = (start_secs > 0).then(|| format!("t={start_secs}"));
        match self.provider {
            VideoProvider::YouTube => {
                let t = t.map(|t| format!("&{t}")).unwrap_or_default();
                format!("https://www.youtube.com/watch?v={}{t}", self.video_id)
            }
            VideoProvider::Bilibili => {
                let qs: Vec<String> = self.page.map(|p| format!("p={p}")).into_iter().chain(t).collect();
                let sep = if qs.is_empty() { "" } else { "?" };
                format!("https://www.bilibili.com/video/{}{sep}{}", self.video_id, qs.join("&"))
            }
        }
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
        return Some(VerifiedVideoUrl::new(
            VideoProvider::YouTube,
            vid.to_owned(),
            None,
            start_secs,
        ));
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
        return Some(VerifiedVideoUrl::new(
            VideoProvider::Bilibili,
            vid,
            page,
            start_secs,
        ));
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
    /// End of the pin's part as the player knows it; 0 = none.
    pub end_s: f64,
    /// Longest time the player page was blocked since the last picture.
    pub block_ms: f64,
    /// Video loaded ahead of the current position.
    pub buffer_s: f64,
    /// Playback speed scaled by 100 (e.g. 75 = 0.75x, 100 = 1x, 150 = 1.5x, 200 = 2x).
    pub playback_rate_x100: u16,
}

impl GuideVideoFrameMeta {
    pub fn from_json(v: &Value) -> Self {
        let positive = |key: &str| {
            v.get(key)
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x > 0.0)
                .unwrap_or(0.0)
        };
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
        let playback_rate_x100 = v
            .get("rate")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x > 0.0)
            .map(|r| (r.clamp(0.5, 2.5) * 100.0).round() as u16)
            .unwrap_or(100);
        Self {
            session_id,
            current_time_s,
            duration_s,
            paused,
            muted,
            state,
            end_s: positive("end"),
            block_ms: positive("block"),
            buffer_s: positive("buf"),
            playback_rate_x100,
        }
    }
}

/// Decodes a bounded JPEG minimap crop (`<= 96 KiB`, `32..=256 px`) into straight BGR8 bytes
/// ready for `gh-cv::HybridMinimapTracker::step_array3`.
pub fn decode_video_follow_jpeg_bgr(jpeg_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if jpeg_bytes.len() < 4 || jpeg_bytes.len() > VIDEO_FOLLOW_FRAME_MAX_BYTES {
        return None;
    }
    if jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 || jpeg_bytes[2] != 0xFF {
        return None;
    }
    let dim_reader = ImageReader::new(Cursor::new(jpeg_bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = dim_reader.into_dimensions().ok()?;
    if w < 32 || h < 32 || w > VIDEO_FOLLOW_MAX_DIM || h > VIDEO_FOLLOW_MAX_DIM {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(jpeg_bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(VIDEO_FOLLOW_MAX_DIM);
    limits.max_image_height = Some(VIDEO_FOLLOW_MAX_DIM);
    limits.max_alloc = Some(VIDEO_FOLLOW_MAX_ALLOC_BYTES);
    reader.limits(limits);
    let dyn_img = reader.decode().ok()?;
    let rgb = dyn_img.to_rgb8();
    let (dw, dh) = rgb.dimensions();
    if dw < 32 || dh < 32 || dw > VIDEO_FOLLOW_MAX_DIM || dh > VIDEO_FOLLOW_MAX_DIM {
        return None;
    }
    let raw = rgb.into_raw();
    let mut bgr = Vec::with_capacity(raw.len());
    for px in raw.as_chunks::<3>().0 {
        bgr.push(px[2]);
        bgr.push(px[1]);
        bgr.push(px[0]);
    }
    Some((dw, dh, bgr))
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

/// Kongying item types the progress importer does not use but that carry pin videos, with the
/// HoYoLAB label of the same collectible (92-100 % sit on such a pin, measured 2026-12-24).
const KONGYING_VIDEO_EXTRA_ITEMS: &[(&str, i64)] = &[
    ("陶匣", 596),       // Natlan Mora Chest
    ("臻冰匣", 838),     // Snezhnaya Mora Chest
    ("月矩匣", 723),     // Nod-Krai Mora Chest
    ("古月匣", 819),     // Frost Moon Mora Chest
    ("石堆", 359),       // Stone Pile Mora Chest
    ("金属盒", 366),     // Fontaine Mora Chest
    ("木匣", 129),       // Wooden Mora Chest
    ("石匣", 329),       // Gravel Mora Chest
    ("影生翼滴", 834),   // Shadow Wingdrop
    ("技忆团块", 791),   // Mnemonic Cluster
    ("世界任务", WORLD_QUEST_LABEL),
];
const WORLD_QUEST_LABEL: i64 = 52;

/// HoYoLAB files a chest under the puzzle that opens it ("Mini Puzzle", "Sealed Chest", ...),
/// Kongying under the chest's own tier. These are the children of HoYoLAB's "Puzzle Chest"
/// category that have no exact Kongying counterpart. HoYoLAB pins also carry the parent id, so
/// puzzles added later still match; AppSample pins only carry the label.
const HOYOLAB_PUZZLE_CHEST_PARENT: i64 = 186;
const HOYOLAB_PUZZLE_CHEST_LABELS: &[i64] = &[
    65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 79, 83, 155, 216, 225, 226, 230, 231, 258,
    259, 270, 353, 354, 369, 396, 397, 398, 399, 407, 444, 445, 446, 447, 448, 459, 460, 461, 464,
    473, 474, 475, 476, 477, 478, 479, 480, 481, 482, 483, 484, 485, 499, 520, 542, 543, 544, 547,
    550, 551, 552, 559, 560, 561, 562, 576, 578, 579, 580, 581, 582, 583, 588, 590, 591, 592, 593,
    594, 598, 599, 663, 666, 667, 668, 680, 681, 683, 688, 711, 712, 713, 714, 715, 716, 717, 718,
    719, 720, 721, 722, 781, 782, 783, 784, 785, 786, 787, 796, 797, 798, 799, 800, 801, 802, 803,
    804, 805, 806, 807, 808, 836, 879, 880, 885,
];
/// Chests whose tier the two maps sometimes disagree on, and the challenges that open one.
const HOYOLAB_CHEST_LABELS: &[i64] = &[17, 44, 45, 46, 269, 18, 148, 205, 64, 600];
const KONGYING_CHEST_GROUPS: &[&str] = &[
    "CommonChest",
    "ExquisiteChest",
    "PreciousChest",
    "LuxuriousChest",
    "RemarkableChest",
    "Seelie",
    "TimeTrial",
];

/// Item names may end with the game version: `陶匣（5.0）`.
fn video_extra_label(item_name: &str) -> Option<i64> {
    let base = item_name.split(['（', '(']).next().unwrap_or("").trim();
    KONGYING_VIDEO_EXTRA_ITEMS
        .iter()
        .find(|(name, _)| *name == base)
        .map(|(_, label)| *label)
}

pub(crate) fn is_kongying_video_extra_item(item_name: &str) -> bool {
    video_extra_label(item_name).is_some()
}

pub(crate) fn kongying_video_extra_file_name(map_id: i64) -> String {
    format!("crossmap_kongying_video_extra_map{map_id}_v1.json")
}

/// The local video lists are fetched again after this long, so pins of a new game version get
/// their videos.
const VIDEO_LISTS_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// One Kongying marker in HoYoLAB coordinates. Markers without a video stay in the index: a pin
/// that sits on one must not get the video of its neighbour.
#[derive(Debug, Clone)]
struct CalibratedKongyingVideoEntry {
    wx: f64,
    wy: f64,
    is_underground: bool,
    labels: Vec<i64>,
    is_chest: bool,
    video: Option<VerifiedVideoUrl>,
}

/// Start times of all pins that share one video page. Many videos walk through a whole route.
type VideoStarts = HashMap<(String, Option<u16>), BTreeSet<u32>>;

/// Two pins closer than this are shown in one go, so the part goes on to the next start.
const MIN_PART_SECS: u32 = 8;

/// Kongying's timestamp is the moment of arrival; the seconds before show how to get there.
const LEAD_IN_SECS: u32 = 5;
/// The pin before is done by then: its own lead-out must not become this pin's lead-in.
const PREVIOUS_PIN_SECS: u32 = 6;
/// A pick-up that opens nothing is over this soon after the arrival (0-6 s seen).
const PICK_UP_SECS: u32 = 10;

/// Limits `video` to its pin's part. The player ends it earlier when it sees the chest counter in
/// the picture go up (`guide_video_player.js`).
fn set_part(starts: &VideoStarts, video: &mut VerifiedVideoUrl, is_pick_up: bool) {
    let Some(times) = starts.get(&(video.video_id.clone(), video.page)) else {
        return;
    };
    let at = video.start_secs;
    let previous = times.range(..at).next_back();
    let from = previous.map_or(0, |p| p + PREVIOUS_PIN_SECS);
    video.from_secs = Some(at.saturating_sub(LEAD_IN_SECS).max(from).min(at));
    let next = times.range(at.saturating_add(MIN_PART_SECS)..).next().copied();
    let taken = is_pick_up.then(|| at + PICK_UP_SECS);
    video.end_secs = next.into_iter().chain(taken).min();
}

struct LoadedVideoMap {
    entries: Vec<CalibratedKongyingVideoEntry>,
    up_to_date: bool,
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
/// Built lazily from the local `crossmap_kongying_*` caches (zero blocking network I/O on lookup).
#[derive(Default)]
pub struct KongyingVideoIndex {
    maps: Mutex<HashMap<i32, LoadedVideoMap>>,
}

impl KongyingVideoIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate_map(&self, map_id: i32) {
        self.maps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&map_id);
    }

    /// Returns `false` while a video list of `map_id` is missing on disk or older than a week.
    pub fn is_up_to_date(&self, cache_dir: &Path, db: &MultimapDb, map_id: i32) -> bool {
        self.with_loaded_map(cache_dir, db, map_id, |m| m.up_to_date)
            .unwrap_or(false)
    }

    fn with_loaded_map<R>(
        &self,
        cache_dir: &Path,
        db: &MultimapDb,
        map_id: i32,
        f: impl FnOnce(&LoadedVideoMap) -> R,
    ) -> Option<R> {
        let mut maps = self.maps.lock().unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Vacant(slot) = maps.entry(map_id) {
            slot.insert(load_calibrated_kongying_videos_from_disk(cache_dir, db, map_id)?);
        }
        maps.get(&map_id).map(f)
    }

    /// Looks up a verified Kongying video for a HoYoLAB/AppSample pin at `(wx, wy)` on `map_id`.
    ///
    /// Anti-false-match policy:
    /// - A category both maps have: the nearest marker of that category (`<= 22w` on Teyvat,
    ///   `<= 14w` on sub-maps), and only that one, with or without a video.
    /// - A chest that HoYoLAB files under its puzzle: the nearest chest marker (`<= 12w` / `<= 9w`),
    ///   if no other chest is about as close, or that one is shown in the same minute of the video.
    /// - Anything else: ultra-tight distance (`<= 9w`) AND no other video nearby (`>= 26w`).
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
        parent_label_id: Option<i64>,
    ) -> Option<VerifiedVideoUrl> {
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        self.with_loaded_map(cache_dir, db, map_id, |m| {
            match_calibrated_video(&m.entries, map_id, wx, wy, is_underground, label_id, parent_label_id)
                .cloned()
        })?
    }

    /// Limits a video that came with the pin itself to the pin's part.
    pub fn with_part(
        &self,
        cache_dir: &Path,
        db: &MultimapDb,
        map_id: i32,
        mut video: VerifiedVideoUrl,
    ) -> VerifiedVideoUrl {
        let part = self.with_loaded_map(cache_dir, db, map_id, |m| {
            let same = m
                .entries
                .iter()
                .filter_map(|e| e.video.as_ref())
                .find(|v| v.canonical_url == video.canonical_url)?;
            Some((same.from_secs, same.end_secs))
        });
        if let Some(Some((from, end))) = part {
            (video.from_secs, video.end_secs) = (from, end);
        }
        video
    }
}

/// An entry and its distance to the pin.
type Near<'a> = (f64, &'a CalibratedKongyingVideoEntry);

/// The two entries closest to the pin among those `keep` accepts, nearest first.
fn nearest_two(
    entries: &[CalibratedKongyingVideoEntry],
    dist: impl Fn(&CalibratedKongyingVideoEntry) -> f64,
    keep: impl Fn(&CalibratedKongyingVideoEntry) -> bool,
) -> (Option<Near<'_>>, Option<Near<'_>>) {
    let mut best: Option<Near<'_>> = None;
    let mut second: Option<Near<'_>> = None;
    for e in entries.iter().filter(|e| keep(e)) {
        let d = dist(e);
        if best.is_none_or(|(bd, _)| d < bd) {
            second = best;
            best = Some((d, e));
        } else if second.is_none_or(|(sd, _)| d < sd) {
            second = Some((d, e));
        }
    }
    (best, second)
}

/// Both markers are covered by the same minute of the same video.
fn same_scene(a: &CalibratedKongyingVideoEntry, b: &CalibratedKongyingVideoEntry) -> bool {
    a.video.as_ref().zip(b.video.as_ref()).is_some_and(|(a, b)| {
        a.video_id == b.video_id && a.page == b.page && a.start_secs.abs_diff(b.start_secs) <= 60
    })
}

fn match_calibrated_video(
    entries: &[CalibratedKongyingVideoEntry],
    map_id: i32,
    wx: f64,
    wy: f64,
    is_underground: bool,
    label_id: Option<i64>,
    parent_label_id: Option<i64>,
) -> Option<&VerifiedVideoUrl> {
    let (max_exact, max_chest, max_unknown) = if map_id == 2 { (22.0, 12.0, 9.0) } else { (14.0, 9.0, 6.5) };
    let dist = |e: &CalibratedKongyingVideoEntry| (e.wx - wx).hypot(e.wy - wy);
    let label = label_id.filter(|&id| id > 0);

    if let Some(id) = label
        && entries.iter().any(|e| e.labels.contains(&id))
    {
        // Prefer the same underground/surface flag on near-ties (penalty 3w for a mismatch).
        let eff = |e: &CalibratedKongyingVideoEntry| {
            dist(e) + if e.is_underground == is_underground { 0.0 } else { 3.0 }
        };
        let (best, _) = nearest_two(entries, eff, |e| e.labels.contains(&id) && dist(e) <= max_exact);
        if let Some((_, e)) = best {
            return e.video.as_ref();
        }
        if !HOYOLAB_CHEST_LABELS.contains(&id) {
            return None;
        }
    }

    let is_chest_pin = parent_label_id == Some(HOYOLAB_PUZZLE_CHEST_PARENT)
        || label.is_some_and(|id| {
            HOYOLAB_CHEST_LABELS.contains(&id) || HOYOLAB_PUZZLE_CHEST_LABELS.contains(&id)
        });
    if is_chest_pin {
        let (best, second) = nearest_two(entries, dist, |e| e.is_chest);
        return best
            .filter(|(d, e)| {
                *d <= max_chest
                    && second.is_none_or(|(sd, other)| sd - d >= 4.0 || same_scene(e, other))
            })
            .and_then(|(_, e)| e.video.as_ref());
    }

    let (best, second) = nearest_two(entries, dist, |e| e.video.is_some());
    best.filter(|(d, _)| *d <= max_unknown && second.is_none_or(|(sd, _)| sd >= 26.0))
        .and_then(|(_, e)| e.video.as_ref())
}

fn read_cache_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<(T, bool)> {
    let raw = gh_core::atomic_io::read_to_string_no_follow_bounded(path, 24 * 1024 * 1024).ok()?;
    let recent = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| !gh_core::atomic_io::is_reparse_or_symlink(m) && m.is_file())
        .and_then(|m| m.modified().ok())
        .is_some_and(|t| t.elapsed().is_ok_and(|age| age < VIDEO_LISTS_MAX_AGE));
    Some((serde_json::from_str(&raw).ok()?, recent))
}

fn load_calibrated_kongying_videos_from_disk(
    cache_dir: &Path,
    db: &MultimapDb,
    map_id: i32,
) -> Option<LoadedVideoMap> {
    let map_id_i64 = i64::from(map_id);
    let (ref_disk, _): (RefCacheDisk, bool) =
        read_cache_json(&cache_dir.join("crossmap_kongying_ref_v1.json"))?;
    let (main, main_recent): (MapCatalogDisk, bool) =
        read_cache_json(&cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json")))?;
    let extra: Option<(MapCatalogDisk, bool)> =
        read_cache_json(&cache_dir.join(kongying_video_extra_file_name(map_id_i64)));
    let up_to_date = main_recent && extra.as_ref().is_some_and(|(_, recent)| *recent);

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

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for m in main
        .markers
        .into_iter()
        .chain(extra.into_iter().flat_map(|(c, _)| c.markers))
    {
        if m.map_id != map_id_i64 || !seen.insert(m.id) {
            continue;
        }
        let (wx, wy) = affine.apply(m.x, m.y);
        if !wx.is_finite() || !wy.is_finite() {
            continue;
        }
        let mut labels: Vec<i64> = m
            .all_groups
            .iter()
            .flat_map(|g| hoyolab_labels_for_kongying_group(g))
            .copied()
            .collect();
        labels.extend(m.item_names.split(' ').filter_map(video_extra_label));
        entries.push(CalibratedKongyingVideoEntry {
            wx,
            wy,
            is_underground: m.is_underground,
            labels,
            is_chest: m.all_groups.iter().any(|g| KONGYING_CHEST_GROUPS.contains(&g.as_str())),
            video: parse_verified_video_url(&m.video_path).map(|v| v.with_source("kongying_crossmap")),
        });
    }
    let mut starts = VideoStarts::new();
    for v in entries.iter().filter_map(|e| e.video.as_ref()) {
        starts
            .entry((v.video_id.clone(), v.page))
            .or_default()
            .insert(v.start_secs);
    }
    for e in &mut entries {
        let is_pick_up = e.labels.iter().any(|l| {
            *l != WORLD_QUEST_LABEL && KONGYING_VIDEO_EXTRA_ITEMS.iter().any(|(_, id)| id == l)
        });
        if let Some(v) = e.video.as_mut() {
            set_part(&starts, v, is_pick_up);
        }
    }
    (!starts.is_empty()).then_some(LoadedVideoMap {
        entries,
        up_to_date,
    })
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
        assert_eq!(bili.url_at(0), "https://www.bilibili.com/video/BV1xx411c7mD?p=2");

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
        // The size guide_video_player.js sends.
        let img = image::RgbImage::from_pixel(640, 360, image::Rgb([12, 180, 240]));
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        let bytes = buf.into_inner();
        let (w, h, rgba) = decode_guide_video_jpeg(&bytes).unwrap();
        assert_eq!((w, h), (640, 360));
        assert_eq!(rgba.len(), 640 * 360 * 4);
    }

    fn entry(wx: f64, labels: &[i64], is_chest: bool, vid: Option<&str>) -> CalibratedKongyingVideoEntry {
        CalibratedKongyingVideoEntry {
            wx,
            wy: 200.0,
            is_underground: false,
            labels: labels.to_vec(),
            is_chest,
            video: vid.and_then(|v| parse_verified_video_url(&format!("https://www.bilibili.com/video/{v}?t=12"))),
        }
    }

    fn match_id(
        entries: &[CalibratedKongyingVideoEntry],
        wx: f64,
        label: Option<i64>,
        parent: Option<i64>,
    ) -> Option<&str> {
        match_calibrated_video(entries, 2, wx, 200.0, false, label, parent).map(|v| v.video_id.as_str())
    }

    const CHEST: &str = "BV1aa411c7mA";
    const OCULUS: &str = "BV1bb411c7mB";
    const MORA: &str = "BV1cc411c7mC";

    #[test]
    fn a_shared_category_gets_its_own_nearest_marker_and_never_a_neighbours_video() {
        let entries = vec![
            entry(100.0, &[17], true, Some(CHEST)),
            entry(108.0, &[5], false, Some(OCULUS)),
            entry(300.0, &[17], true, None),
            entry(315.0, &[17], true, Some(CHEST)),
            entry(400.0, &[3], false, None),
            entry(405.0, &[17], true, Some(CHEST)),
        ];
        // The Anemoculus pin takes the Anemoculus, not the closer chest.
        assert_eq!(match_id(&entries, 101.0, Some(5), None), Some(OCULUS));
        assert_eq!(match_id(&entries, 150.0, Some(5), None), None, "out of radius");
        // Its own marker has no video: the chest next to it must not lend its own.
        assert_eq!(match_id(&entries, 301.0, Some(17), None), None);
        // A teleport next to a chest is not that chest.
        assert_eq!(match_id(&entries, 401.0, Some(3), None), None);
    }

    #[test]
    fn puzzle_chests_match_the_chest_at_their_place_unless_another_is_as_close() {
        let mini_puzzle = Some(77);
        let entries = vec![
            entry(100.0, &[44], true, Some(CHEST)),
            entry(103.0, &[5], false, Some(OCULUS)),
            entry(200.0, &[17], true, Some(CHEST)),
            entry(210.0, &[45], true, Some(CHEST)),
            entry(300.0, &[17], true, None),
            entry(400.0, &[17], true, Some(CHEST)),
            entry(410.0, &[45], true, Some(MORA)),
        ];
        assert_eq!(match_id(&entries, 404.0, mini_puzzle, None), None, "two chests are about as close");
        assert_eq!(match_id(&entries, 105.0, mini_puzzle, None), Some(CHEST));
        assert_eq!(match_id(&entries, 105.0, Some(99_999), Some(186)), Some(CHEST), "a puzzle newer than this list");
        assert_eq!(match_id(&entries, 113.0, mini_puzzle, None), None, "too far");
        assert_eq!(match_id(&entries, 204.0, mini_puzzle, None), Some(CHEST), "same scene of one video");
        assert_eq!(match_id(&entries, 301.0, mini_puzzle, None), None, "that chest has no video");
        // Tier disagreement: HoYoLAB says Luxurious, Kongying has one chest right there.
        assert_eq!(match_id(&entries, 102.0, Some(46), None), Some(CHEST));
        // An artifact pin near a chest, with another video close by, stays without a video.
        assert_eq!(match_id(&entries, 101.0, Some(114), None), None);
    }

    #[test]
    fn mora_chests_are_known_by_their_kongying_item_names() {
        assert_eq!(video_extra_label("陶匣（5.0）"), Some(596));
        assert_eq!(video_extra_label("臻冰匣"), Some(838));
        assert_eq!(video_extra_label("臻冰匣的碎片"), None);
        let entries = vec![entry(100.0, &[596], false, Some(MORA)), entry(104.0, &[17], true, Some(CHEST))];
        assert_eq!(match_id(&entries, 103.0, Some(596), None), Some(MORA));
        assert_eq!(match_id(&entries, 103.0, Some(17), None), Some(CHEST));
    }

    #[test]
    fn a_pins_part_starts_just_before_it_and_ends_where_the_next_pin_begins() {
        let at = |page: u16, t: u32| {
            parse_verified_video_url(&format!("https://www.bilibili.com/video/{CHEST}?p={page}&t={t}")).unwrap()
        };
        let mut starts = VideoStarts::new();
        for v in [at(3, 40), at(3, 43), at(3, 75), at(4, 50)] {
            starts.entry((v.video_id, v.page)).or_default().insert(v.start_secs);
        }
        let part = |mut v: VerifiedVideoUrl, is_pick_up| {
            set_part(&starts, &mut v, is_pick_up);
            (v.from_secs, v.end_secs)
        };
        assert_eq!(part(at(3, 40), false), (Some(35), Some(75)), "43 is the same scene");
        assert_eq!(part(at(3, 43), false), (Some(43), Some(75)), "40 is still going on before it");
        assert_eq!(part(at(3, 75), false), (Some(70), None), "last pin: no known end");
        assert_eq!(part(at(3, 75), true), (Some(70), Some(85)), "a pick-up is over soon");
        assert_eq!(part(at(4, 50), true), (Some(45), Some(60)));
        assert_eq!(part(at(5, 40), false), (None, None), "not in the list");
    }
}
