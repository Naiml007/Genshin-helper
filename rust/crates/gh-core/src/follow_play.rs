//! Pure 4-state Video Follow-Play state machine (`Idle -> Watching -> Paused -> Cooldown`).
//!
//! Compares the live player world position against a video streamer's world position decoded from
//! a YouTube/Bilibili minimap crop, using two-level hysteresis (`pause_dist_m > resume_dist_m`),
//! consecutive-frame stability gating, manual-override cooldown, and strict "never pause on
//! uncertain signal" safety.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const DEFAULT_PAUSE_DIST_M: f64 = 45.0;
pub const DEFAULT_RESUME_DIST_M: f64 = 22.0;
pub const DEFAULT_PAUSE_STABLE_FRAMES: u8 = 3;
pub const DEFAULT_RESUME_STABLE_FRAMES: u8 = 2;
pub const DEFAULT_MANUAL_COOLDOWN_S: f64 = 12.0;
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.35;
pub const DEFAULT_POSE_STALE_S: f64 = 4.5;
pub const DEFAULT_STREAMER_MARKER_TTL_S: f64 = 6.0;
/// Distance threshold above which Follow-Play surfaces the nearest Teleport Waypoint/area hint.
pub const TELEPORT_HINT_MIN_DIST_M: f64 = 200.0;
/// Max streamer breadcrumb points stored for Radar trail visualization.
pub const STREAMER_TRAIL_MAX_POINTS: usize = 16;
const STREAMER_TRAIL_MIN_STEP_M: f64 = 6.0;
const STREAMER_TRAIL_CUT_JUMP_M: f64 = 120.0;

/// Sanitizes a session window-title tag (`GH-VF-xxxx`) used to locate the browser popup HWND.
pub fn sanitize_title_token(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.len() < 6 || t.len() > 24 || !t.starts_with("GH-VF-") {
        return None;
    }
    if t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        Some(t.to_owned())
    } else {
        None
    }
}

/// Live `<video>` playback + viewport rect telemetry synced over `/ws/video_follow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowPlayVideoTelemetry {
    #[serde(default)]
    pub tab_id: i64,
    #[serde(default)]
    pub browser_id: String,
    #[serde(default)]
    pub title_token: Option<String>,
    #[serde(default)]
    pub current_time_s: f64,
    #[serde(default)]
    pub duration_s: f64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default = "default_playback_rate")]
    pub playback_rate: f64,
    /// CSS pixel `[left, top, width, height]` of `<video>` inside the browser viewport.
    #[serde(default)]
    pub video_rect_css: Option<[f64; 4]>,
    /// CSS pixel `[innerWidth, innerHeight]` of the browser viewport.
    #[serde(default)]
    pub viewport_css: Option<[f64; 2]>,
    #[serde(default = "default_dpr")]
    pub dpr: f64,
    /// Intrinsic video resolution `[videoWidth, videoHeight]` (e.g. `[1920, 1080]`).
    #[serde(default)]
    pub video_res: Option<[u32; 2]>,
    #[serde(default)]
    pub tab_capture_active: bool,
    #[serde(default)]
    pub mirror_active: bool,
}

fn default_playback_rate() -> f64 {
    1.0
}

fn default_dpr() -> f64 {
    1.0
}

impl Default for FollowPlayVideoTelemetry {
    fn default() -> Self {
        Self {
            tab_id: 0,
            browser_id: String::new(),
            title_token: None,
            current_time_s: 0.0,
            duration_s: 0.0,
            paused: false,
            muted: false,
            playback_rate: 1.0,
            video_rect_css: None,
            viewport_css: None,
            dpr: 1.0,
            video_res: None,
            tab_capture_active: false,
            mirror_active: false,
        }
    }
}

impl FollowPlayVideoTelemetry {
    pub fn from_json_value(v: &serde_json::Value, browser_id: &str) -> Self {
        let mut t = Self {
            tab_id: v.get("tab_id").and_then(|x| x.as_i64()).unwrap_or(0),
            browser_id: browser_id.chars().take(64).collect(),
            title_token: v
                .get("title_token")
                .and_then(|x| x.as_str())
                .and_then(sanitize_title_token),
            current_time_s: v
                .get("current_time_s")
                .and_then(|x| x.as_f64())
                .filter(|x| x.is_finite() && *x >= 0.0)
                .unwrap_or(0.0),
            duration_s: v
                .get("duration_s")
                .and_then(|x| x.as_f64())
                .filter(|x| x.is_finite() && *x >= 0.0 && *x <= 86_400.0)
                .unwrap_or(0.0),
            paused: v.get("paused").and_then(|x| x.as_bool()).unwrap_or(false),
            muted: v.get("muted").and_then(|x| x.as_bool()).unwrap_or(false),
            playback_rate: v
                .get("playback_rate")
                .and_then(|x| x.as_f64())
                .filter(|x| x.is_finite())
                .map(|x| x.clamp(0.25, 4.0))
                .unwrap_or(1.0),
            video_rect_css: parse_rect4(v.get("video_rect_css")),
            viewport_css: parse_vec2(v.get("viewport_css")),
            dpr: v
                .get("dpr")
                .and_then(|x| x.as_f64())
                .filter(|x| x.is_finite())
                .map(|x| x.clamp(0.5, 4.0))
                .unwrap_or(1.0),
            video_res: parse_res2(v.get("video_res")),
            tab_capture_active: v
                .get("tab_capture_active")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            mirror_active: v
                .get("mirror_active")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
        };
        if t.duration_s > 0.0 {
            t.current_time_s = t.current_time_s.min(t.duration_s);
        }
        t
    }
}

fn parse_rect4(v: Option<&serde_json::Value>) -> Option<[f64; 4]> {
    let arr = v?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let a = arr[0].as_f64()?;
    let b = arr[1].as_f64()?;
    let c = arr[2].as_f64()?;
    let d = arr[3].as_f64()?;
    if a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite() && c > 0.0 && d > 0.0 {
        Some([a, b, c, d])
    } else {
        None
    }
}

fn parse_vec2(v: Option<&serde_json::Value>) -> Option<[f64; 2]> {
    let arr = v?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let a = arr[0].as_f64()?;
    let b = arr[1].as_f64()?;
    if a.is_finite() && b.is_finite() && a > 0.0 && b > 0.0 {
        Some([a, b])
    } else {
        None
    }
}

fn parse_res2(v: Option<&serde_json::Value>) -> Option<[u32; 2]> {
    let arr = v?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let w = arr[0].as_u64().and_then(|x| u32::try_from(x).ok())?;
    let h = arr[1].as_u64().and_then(|x| u32::try_from(x).ok())?;
    if w > 0 && h > 0 && w <= 7680 && h <= 4320 {
        Some([w, h])
    } else {
        None
    }
}

/// Interactive command emitted by the 60 FPS floating video overlay and pushed instantly over WS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FollowPlayOverlayCommand {
    PlayPause,
    SeekRel(f64),
    SeekTo(f64),
    ToggleMute,
    SetRate(f64),
    CloseOverlay,
    RestoreSourceWindow,
}

impl FollowPlayOverlayCommand {
    pub fn to_json(self, tab_id: i64, browser_id: Option<&str>) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        obj.insert("type".to_owned(), serde_json::json!("VIDEO_FOLLOW_CMD"));
        obj.insert("tab_id".to_owned(), serde_json::json!(tab_id));
        if let Some(bid) = browser_id.filter(|s| !s.is_empty()) {
            obj.insert("browser_id".to_owned(), serde_json::json!(bid));
        }
        match self {
            Self::PlayPause => {
                obj.insert("action".to_owned(), serde_json::json!("play_pause"));
            }
            Self::SeekRel(delta) => {
                obj.insert("action".to_owned(), serde_json::json!("seek_rel"));
                obj.insert(
                    "delta_s".to_owned(),
                    serde_json::json!(delta.clamp(-600.0, 600.0)),
                );
            }
            Self::SeekTo(time_s) => {
                obj.insert("action".to_owned(), serde_json::json!("seek_to"));
                obj.insert(
                    "time_s".to_owned(),
                    serde_json::json!(time_s.clamp(0.0, 86_400.0)),
                );
            }
            Self::ToggleMute => {
                obj.insert("action".to_owned(), serde_json::json!("toggle_mute"));
            }
            Self::SetRate(rate) => {
                obj.insert("action".to_owned(), serde_json::json!("set_rate"));
                obj.insert("rate".to_owned(), serde_json::json!(rate.clamp(0.5, 2.5)));
            }
            Self::CloseOverlay => {
                obj.insert("action".to_owned(), serde_json::json!("close_overlay"));
            }
            Self::RestoreSourceWindow => {
                obj.insert("action".to_owned(), serde_json::json!("restore_source"));
            }
        }
        serde_json::Value::Object(obj)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowPlayControlAction {
    PlayPause,
    SeekBack5,
    SeekForward5,
}

impl FollowPlayControlAction {
    pub const fn as_command_action(self) -> &'static str {
        match self {
            Self::PlayPause => "play_pause",
            Self::SeekBack5 | Self::SeekForward5 => "seek_rel",
        }
    }

    pub const fn seek_delta_s(self) -> Option<f64> {
        match self {
            Self::PlayPause => None,
            Self::SeekBack5 => Some(-5.0),
            Self::SeekForward5 => Some(5.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FollowPlayState {
    #[default]
    Idle,
    Watching,
    Paused,
    Cooldown,
}

impl FollowPlayState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Watching => "watching",
            Self::Paused => "paused",
            Self::Cooldown => "cooldown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FollowPlayDecision {
    #[default]
    None,
    Pause,
    Resume,
}

impl FollowPlayDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pause => "pause",
            Self::Resume => "resume",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FollowPlayConfig {
    pub pause_dist_m: f64,
    pub resume_dist_m: f64,
    pub pause_stable_frames: u8,
    pub resume_stable_frames: u8,
    pub manual_cooldown_s: f64,
    pub min_confidence: f64,
    pub pose_stale_s: f64,
    pub streamer_marker_ttl_s: f64,
}

impl Default for FollowPlayConfig {
    fn default() -> Self {
        Self {
            pause_dist_m: DEFAULT_PAUSE_DIST_M,
            resume_dist_m: DEFAULT_RESUME_DIST_M,
            pause_stable_frames: DEFAULT_PAUSE_STABLE_FRAMES,
            resume_stable_frames: DEFAULT_RESUME_STABLE_FRAMES,
            manual_cooldown_s: DEFAULT_MANUAL_COOLDOWN_S,
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            pose_stale_s: DEFAULT_POSE_STALE_S,
            streamer_marker_ttl_s: DEFAULT_STREAMER_MARKER_TTL_S,
        }
    }
}

impl FollowPlayConfig {
    pub fn normalized(mut self) -> Self {
        if !self.pause_dist_m.is_finite() {
            self.pause_dist_m = DEFAULT_PAUSE_DIST_M;
        }
        if !self.resume_dist_m.is_finite() {
            self.resume_dist_m = DEFAULT_RESUME_DIST_M;
        }
        self.pause_dist_m = self.pause_dist_m.clamp(15.0, 250.0);
        self.resume_dist_m = self.resume_dist_m.clamp(8.0, (self.pause_dist_m - 6.0).max(8.0));
        self.pause_stable_frames = self.pause_stable_frames.clamp(1, 12);
        self.resume_stable_frames = self.resume_stable_frames.clamp(1, 12);
        if !self.manual_cooldown_s.is_finite() {
            self.manual_cooldown_s = DEFAULT_MANUAL_COOLDOWN_S;
        }
        self.manual_cooldown_s = self.manual_cooldown_s.clamp(1.0, 30.0);
        if !self.min_confidence.is_finite() {
            self.min_confidence = DEFAULT_MIN_CONFIDENCE;
        }
        self.min_confidence = self.min_confidence.clamp(0.10, 0.95);
        if !self.pose_stale_s.is_finite() {
            self.pose_stale_s = DEFAULT_POSE_STALE_S;
        }
        self.pose_stale_s = self.pose_stale_s.clamp(1.0, 20.0);
        if !self.streamer_marker_ttl_s.is_finite() {
            self.streamer_marker_ttl_s = DEFAULT_STREAMER_MARKER_TTL_S;
        }
        self.streamer_marker_ttl_s = self.streamer_marker_ttl_s.clamp(1.5, 30.0);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorldPoseSample {
    pub map_id: i32,
    pub world_x: f64,
    pub world_y: f64,
    pub heading_deg: Option<f64>,
    #[serde(default)]
    pub is_underground: bool,
    #[serde(default)]
    pub floor_id: Option<i32>,
    pub confidence: f64,
    pub timestamp_s: f64,
}

impl WorldPoseSample {
    pub fn is_valid(&self, min_conf: f64) -> bool {
        self.world_x.is_finite()
            && self.world_y.is_finite()
            && self.confidence.is_finite()
            && self.confidence >= min_conf
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FollowPlayStepInput {
    pub now_s: f64,
    pub player: Option<WorldPoseSample>,
    pub streamer: Option<WorldPoseSample>,
    /// Whether the browser `<video>` element is currently paused.
    pub video_paused: bool,
    /// True when the browser detected the user manually clicked Play while auto-paused.
    pub manual_resume: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FollowPlayOutcome {
    pub state: FollowPlayState,
    pub decision: FollowPlayDecision,
    pub distance_m: Option<f64>,
    pub map_mismatch: bool,
    pub cooldown_remaining_s: f64,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct FollowPlayEngine {
    cfg: FollowPlayConfig,
    state: FollowPlayState,
    far_streak: u8,
    close_streak: u8,
    cooldown_until_s: Option<f64>,
    last_streamer: Option<WorldPoseSample>,
    last_distance_m: Option<f64>,
    streamer_trail: VecDeque<(i32, f64, f64)>,
}

impl Default for FollowPlayEngine {
    fn default() -> Self {
        Self::new(FollowPlayConfig::default())
    }
}

impl FollowPlayEngine {
    pub fn new(cfg: FollowPlayConfig) -> Self {
        Self {
            cfg: cfg.normalized(),
            state: FollowPlayState::Idle,
            far_streak: 0,
            close_streak: 0,
            cooldown_until_s: None,
            last_streamer: None,
            last_distance_m: None,
            streamer_trail: VecDeque::with_capacity(STREAMER_TRAIL_MAX_POINTS),
        }
    }

    pub fn config(&self) -> FollowPlayConfig {
        self.cfg
    }

    pub fn state(&self) -> FollowPlayState {
        self.state
    }

    pub fn last_distance_m(&self) -> Option<f64> {
        self.last_distance_m
    }

    /// Returns the most recently locked streamer pose if still fresh at `now_s`.
    pub fn active_streamer(&self, now_s: f64) -> Option<WorldPoseSample> {
        let s = self.last_streamer?;
        if (now_s - s.timestamp_s).abs() <= self.cfg.streamer_marker_ttl_s
            && now_s >= s.timestamp_s - 0.5
        {
            Some(s)
        } else {
            None
        }
    }

    /// Returns recent streamer breadcrumb points `(world_x, world_y)` on the active map.
    pub fn active_streamer_trail(&self, now_s: f64) -> Vec<(f64, f64)> {
        let Some(cur) = self.active_streamer(now_s) else {
            return Vec::new();
        };
        self.streamer_trail
            .iter()
            .filter(|(mid, _, _)| *mid == cur.map_id)
            .map(|(_, x, y)| (*x, *y))
            .collect()
    }

    pub fn reset(&mut self) {
        self.state = FollowPlayState::Idle;
        self.far_streak = 0;
        self.close_streak = 0;
        self.cooldown_until_s = None;
        self.last_streamer = None;
        self.last_distance_m = None;
        self.streamer_trail.clear();
    }

    pub fn on_manual_resume(&mut self, now_s: f64) {
        self.far_streak = 0;
        self.close_streak = 0;
        self.state = FollowPlayState::Cooldown;
        self.cooldown_until_s = Some(now_s + self.cfg.manual_cooldown_s);
    }

    pub fn step(&mut self, input: FollowPlayStepInput) -> FollowPlayOutcome {
        let now_s = input.now_s;

        // 1. Always refresh cached streamer marker + breadcrumb trail when a confident pose arrives.
        let valid_streamer = input
            .streamer
            .filter(|s| s.is_valid(self.cfg.min_confidence));
        if let Some(s) = valid_streamer {
            self.last_streamer = Some(s);
            let should_push = match self.streamer_trail.back().copied() {
                None => true,
                Some((prev_map, px, py)) => {
                    if prev_map != s.map_id {
                        self.streamer_trail.clear();
                        true
                    } else {
                        let d = (s.world_x - px).hypot(s.world_y - py);
                        if d > STREAMER_TRAIL_CUT_JUMP_M {
                            self.streamer_trail.clear();
                            true
                        } else {
                            d >= STREAMER_TRAIL_MIN_STEP_M
                        }
                    }
                }
            };
            if should_push {
                if self.streamer_trail.len() >= STREAMER_TRAIL_MAX_POINTS {
                    self.streamer_trail.pop_front();
                }
                self.streamer_trail.push_back((s.map_id, s.world_x, s.world_y));
            }
        }

        // 2. User manually resumed while auto-paused -> enter grace cooldown immediately.
        if input.manual_resume && self.state == FollowPlayState::Paused {
            self.on_manual_resume(now_s);
            return FollowPlayOutcome {
                state: self.state,
                decision: FollowPlayDecision::None,
                distance_m: self.last_distance_m,
                map_mismatch: false,
                cooldown_remaining_s: self.cfg.manual_cooldown_s,
                reason: "manual_resume_cooldown",
            };
        }

        // 3. Check active cooldown window.
        if self.state == FollowPlayState::Cooldown {
            if let Some(until) = self.cooldown_until_s {
                let rem = until - now_s;
                if rem > 0.0 {
                    return FollowPlayOutcome {
                        state: FollowPlayState::Cooldown,
                        decision: FollowPlayDecision::None,
                        distance_m: self.last_distance_m,
                        map_mismatch: false,
                        cooldown_remaining_s: rem,
                        reason: "cooldown_active",
                    };
                }
            }
            self.cooldown_until_s = None;
            self.state = FollowPlayState::Watching;
            self.far_streak = 0;
            self.close_streak = 0;
        }

        // 4. Validate both player & streamer freshness/confidence. Uncertain -> stand still!
        let player = input.player.filter(|p| {
            p.is_valid(self.cfg.min_confidence)
                && (now_s - p.timestamp_s) <= self.cfg.pose_stale_s
        });
        let streamer = valid_streamer;

        let (Some(p), Some(s)) = (player, streamer) else {
            self.far_streak = 0;
            self.close_streak = 0;
            let reason = if player.is_none() {
                "player_uncertain"
            } else {
                "streamer_uncertain"
            };
            return FollowPlayOutcome {
                state: self.state,
                decision: FollowPlayDecision::None,
                distance_m: None,
                map_mismatch: false,
                cooldown_remaining_s: 0.0,
                reason,
            };
        };

        // 5. Cross-map mismatch (e.g., player in Enkanomiya, streamer in Teyvat): never false-pause.
        if p.map_id != s.map_id {
            self.far_streak = 0;
            self.close_streak = 0;
            self.last_distance_m = None;
            return FollowPlayOutcome {
                state: self.state,
                decision: FollowPlayDecision::None,
                distance_m: None,
                map_mismatch: true,
                cooldown_remaining_s: 0.0,
                reason: "map_mismatch",
            };
        }

        let dist = (p.world_x - s.world_x).hypot(p.world_y - s.world_y);
        self.last_distance_m = Some(dist);

        // 6. First locked pair transitions Idle -> Watching cleanly.
        if self.state == FollowPlayState::Idle {
            self.state = FollowPlayState::Watching;
        }

        match self.state {
            FollowPlayState::Watching => {
                // Respect user's own manual pause: do not count far_streak or auto-resume it.
                if input.video_paused {
                    self.far_streak = 0;
                    self.close_streak = 0;
                    return FollowPlayOutcome {
                        state: FollowPlayState::Watching,
                        decision: FollowPlayDecision::None,
                        distance_m: Some(dist),
                        map_mismatch: false,
                        cooldown_remaining_s: 0.0,
                        reason: "video_paused_by_user",
                    };
                }
                if dist > self.cfg.pause_dist_m {
                    self.far_streak = self.far_streak.saturating_add(1);
                    self.close_streak = 0;
                    if self.far_streak >= self.cfg.pause_stable_frames {
                        self.far_streak = 0;
                        self.state = FollowPlayState::Paused;
                        return FollowPlayOutcome {
                            state: FollowPlayState::Paused,
                            decision: FollowPlayDecision::Pause,
                            distance_m: Some(dist),
                            map_mismatch: false,
                            cooldown_remaining_s: 0.0,
                            reason: "player_fell_behind",
                        };
                    }
                } else {
                    self.far_streak = 0;
                }
                FollowPlayOutcome {
                    state: FollowPlayState::Watching,
                    decision: FollowPlayDecision::None,
                    distance_m: Some(dist),
                    map_mismatch: false,
                    cooldown_remaining_s: 0.0,
                    reason: "tracking_ok",
                }
            }
            FollowPlayState::Paused => {
                // If the video is already playing again without explicit manual_resume flag,
                // enter cooldown so we don't fight the user.
                if !input.video_paused {
                    self.on_manual_resume(now_s);
                    return FollowPlayOutcome {
                        state: FollowPlayState::Cooldown,
                        decision: FollowPlayDecision::None,
                        distance_m: Some(dist),
                        map_mismatch: false,
                        cooldown_remaining_s: self.cfg.manual_cooldown_s,
                        reason: "external_play_detected",
                    };
                }
                if dist <= self.cfg.resume_dist_m {
                    self.close_streak = self.close_streak.saturating_add(1);
                    self.far_streak = 0;
                    if self.close_streak >= self.cfg.resume_stable_frames {
                        self.close_streak = 0;
                        self.state = FollowPlayState::Watching;
                        return FollowPlayOutcome {
                            state: FollowPlayState::Watching,
                            decision: FollowPlayDecision::Resume,
                            distance_m: Some(dist),
                            map_mismatch: false,
                            cooldown_remaining_s: 0.0,
                            reason: "player_caught_up",
                        };
                    }
                } else {
                    self.close_streak = 0;
                }
                FollowPlayOutcome {
                    state: FollowPlayState::Paused,
                    decision: FollowPlayDecision::None,
                    distance_m: Some(dist),
                    map_mismatch: false,
                    cooldown_remaining_s: 0.0,
                    reason: "waiting_for_player",
                }
            }
            FollowPlayState::Idle | FollowPlayState::Cooldown => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(map_id: i32, x: f64, y: f64, ts: f64) -> WorldPoseSample {
        WorldPoseSample {
            map_id,
            world_x: x,
            world_y: y,
            heading_deg: Some(90.0),
            is_underground: false,
            floor_id: None,
            confidence: 0.85,
            timestamp_s: ts,
        }
    }

    #[test]
    fn hysteresis_requires_stable_frames_for_pause_and_resume() {
        let mut eng = FollowPlayEngine::default();
        assert_eq!(eng.state(), FollowPlayState::Idle);

        // Close together -> Idle -> Watching, no action.
        let r0 = eng.step(FollowPlayStepInput {
            now_s: 1.0,
            player: Some(pose(2, 0.0, 0.0, 1.0)),
            streamer: Some(pose(2, 10.0, 0.0, 1.0)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(r0.state, FollowPlayState::Watching);
        assert_eq!(r0.decision, FollowPlayDecision::None);

        // Streamer runs 60m ahead (> 45m): needs 3 consecutive frames before Pause.
        for i in 0..2 {
            let t = 2.0 + i as f64 * 0.4;
            let r = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 0.0, 0.0, t)),
                streamer: Some(pose(2, 60.0, 0.0, t)),
                video_paused: false,
                manual_resume: false,
            });
            assert_eq!(r.decision, FollowPlayDecision::None, "frame {}", i + 1);
            assert_eq!(r.state, FollowPlayState::Watching);
        }
        let rp = eng.step(FollowPlayStepInput {
            now_s: 3.0,
            player: Some(pose(2, 0.0, 0.0, 3.0)),
            streamer: Some(pose(2, 60.0, 0.0, 3.0)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(rp.state, FollowPlayState::Paused);
        assert_eq!(rp.decision, FollowPlayDecision::Pause);

        // Hysteresis zone (30m: between 22m and 45m) MUST stay Paused!
        for i in 0..4 {
            let t = 4.0 + i as f64 * 0.4;
            let r = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 30.0, 0.0, t)),
                streamer: Some(pose(2, 60.0, 0.0, t)),
                video_paused: true,
                manual_resume: false,
            });
            assert_eq!(r.state, FollowPlayState::Paused);
            assert_eq!(r.decision, FollowPlayDecision::None);
        }

        // Player catches up to <= 22m: needs 2 consecutive frames to Resume.
        let r1 = eng.step(FollowPlayStepInput {
            now_s: 6.0,
            player: Some(pose(2, 42.0, 0.0, 6.0)),
            streamer: Some(pose(2, 60.0, 0.0, 6.0)),
            video_paused: true,
            manual_resume: false,
        });
        assert_eq!(r1.state, FollowPlayState::Paused);
        assert_eq!(r1.decision, FollowPlayDecision::None);

        let r2 = eng.step(FollowPlayStepInput {
            now_s: 6.4,
            player: Some(pose(2, 44.0, 0.0, 6.4)),
            streamer: Some(pose(2, 60.0, 0.0, 6.4)),
            video_paused: true,
            manual_resume: false,
        });
        assert_eq!(r2.state, FollowPlayState::Watching);
        assert_eq!(r2.decision, FollowPlayDecision::Resume);
    }

    #[test]
    fn uncertain_signal_and_map_mismatch_never_false_pause() {
        let mut eng = FollowPlayEngine::default();
        // Start watching.
        let _ = eng.step(FollowPlayStepInput {
            now_s: 1.0,
            player: Some(pose(2, 0.0, 0.0, 1.0)),
            streamer: Some(pose(2, 5.0, 0.0, 1.0)),
            video_paused: false,
            manual_resume: false,
        });

        // 2 far frames, then 1 uncertain (cutscene/ad) resets the streak!
        for t in [1.4, 1.8] {
            let r = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 0.0, 0.0, t)),
                streamer: Some(pose(2, 80.0, 0.0, t)),
                video_paused: false,
                manual_resume: false,
            });
            assert_eq!(r.decision, FollowPlayDecision::None);
        }
        let unc = eng.step(FollowPlayStepInput {
            now_s: 2.2,
            player: Some(pose(2, 0.0, 0.0, 2.2)),
            streamer: None,
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(unc.decision, FollowPlayDecision::None);
        assert_eq!(unc.reason, "streamer_uncertain");

        // Next far frame starts streak from 1 again -> must not pause on single frame.
        let after = eng.step(FollowPlayStepInput {
            now_s: 2.6,
            player: Some(pose(2, 0.0, 0.0, 2.6)),
            streamer: Some(pose(2, 80.0, 0.0, 2.6)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(after.decision, FollowPlayDecision::None);

        // Cross-map mismatch must never pause either.
        for t in [3.0, 3.4, 3.8, 4.2] {
            let r = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 0.0, 0.0, t)),
                streamer: Some(pose(7, 800.0, 0.0, t)),
                video_paused: false,
                manual_resume: false,
            });
            assert_eq!(r.decision, FollowPlayDecision::None);
            assert!(r.map_mismatch);
        }
    }

    #[test]
    fn manual_resume_enters_cooldown_and_user_manual_pause_is_respected() {
        let mut eng = FollowPlayEngine::new(FollowPlayConfig {
            pause_stable_frames: 1,
            manual_cooldown_s: 5.0,
            ..Default::default()
        });

        // User paused the video manually while Watching -> engine must NEVER emit Resume!
        let _ = eng.step(FollowPlayStepInput {
            now_s: 1.0,
            player: Some(pose(2, 0.0, 0.0, 1.0)),
            streamer: Some(pose(2, 5.0, 0.0, 1.0)),
            video_paused: false,
            manual_resume: false,
        });
        for t in [1.4, 1.8, 2.2] {
            let r = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 0.0, 0.0, t)),
                streamer: Some(pose(2, 5.0, 0.0, t)),
                video_paused: true,
                manual_resume: false,
            });
            assert_eq!(r.decision, FollowPlayDecision::None);
            assert_eq!(r.reason, "video_paused_by_user");
        }

        // Now auto-pause triggers when playing and far apart.
        let p = eng.step(FollowPlayStepInput {
            now_s: 3.0,
            player: Some(pose(2, 0.0, 0.0, 3.0)),
            streamer: Some(pose(2, 90.0, 0.0, 3.0)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(p.decision, FollowPlayDecision::Pause);
        assert_eq!(p.state, FollowPlayState::Paused);

        // User clicks Play manually -> Cooldown for 5.0s, zero re-pausing during cooldown!
        let cd = eng.step(FollowPlayStepInput {
            now_s: 4.0,
            player: Some(pose(2, 0.0, 0.0, 4.0)),
            streamer: Some(pose(2, 95.0, 0.0, 4.0)),
            video_paused: false,
            manual_resume: true,
        });
        assert_eq!(cd.state, FollowPlayState::Cooldown);
        assert_eq!(cd.decision, FollowPlayDecision::None);

        let mid = eng.step(FollowPlayStepInput {
            now_s: 7.5,
            player: Some(pose(2, 0.0, 0.0, 7.5)),
            streamer: Some(pose(2, 110.0, 0.0, 7.5)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(mid.state, FollowPlayState::Cooldown);
        assert_eq!(mid.decision, FollowPlayDecision::None);
        assert!(mid.cooldown_remaining_s > 1.0);

        // After cooldown expires (t=9.5 > 9.0), normal Watching resumes and can pause again.
        let post = eng.step(FollowPlayStepInput {
            now_s: 9.5,
            player: Some(pose(2, 0.0, 0.0, 9.5)),
            streamer: Some(pose(2, 115.0, 0.0, 9.5)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(post.state, FollowPlayState::Paused);
        assert_eq!(post.decision, FollowPlayDecision::Pause);
    }

    #[test]
    fn streamer_marker_expires_after_ttl() {
        let mut eng = FollowPlayEngine::default();
        assert_eq!(eng.config().manual_cooldown_s, DEFAULT_MANUAL_COOLDOWN_S);
        assert_eq!(FollowPlayControlAction::PlayPause.as_command_action(), "play_pause");
        assert_eq!(FollowPlayControlAction::SeekBack5.seek_delta_s(), Some(-5.0));
        assert_eq!(FollowPlayControlAction::SeekForward5.seek_delta_s(), Some(5.0));
        let mut st = pose(2, 20.0, 15.0, 10.0);
        st.is_underground = true;
        st.floor_id = Some(102);
        let _ = eng.step(FollowPlayStepInput {
            now_s: 10.0,
            player: Some(pose(2, 0.0, 0.0, 10.0)),
            streamer: Some(st),
            video_paused: false,
            manual_resume: false,
        });
        let active = eng.active_streamer(13.0).expect("fresh streamer");
        assert!(active.is_underground);
        assert_eq!(active.floor_id, Some(102));
        assert!(eng.active_streamer(20.0).is_none());
    }

    #[test]
    fn streamer_breadcrumb_trail_and_telemetry_sanitization() {
        let mut eng = FollowPlayEngine::default();
        // Step along a ridge every 10m -> trail grows smoothly up to STREAMER_TRAIL_MAX_POINTS.
        for i in 0..20 {
            let t = i as f64;
            let _ = eng.step(FollowPlayStepInput {
                now_s: t,
                player: Some(pose(2, 0.0, 0.0, t)),
                streamer: Some(pose(2, i as f64 * 10.0, 5.0, t)),
                video_paused: false,
                manual_resume: false,
            });
        }
        let trail = eng.active_streamer_trail(20.0);
        assert_eq!(trail.len(), STREAMER_TRAIL_MAX_POINTS);
        assert!((trail.last().unwrap().0 - 190.0).abs() < 1e-6);

        // Teleport jump > 120m resets the breadcrumb trail cleanly.
        let _ = eng.step(FollowPlayStepInput {
            now_s: 21.0,
            player: Some(pose(2, 0.0, 0.0, 21.0)),
            streamer: Some(pose(2, 600.0, 600.0, 21.0)),
            video_paused: false,
            manual_resume: false,
        });
        assert_eq!(eng.active_streamer_trail(21.5), vec![(600.0, 600.0)]);

        // Title token validation & telemetry parsing.
        assert_eq!(sanitize_title_token("GH-VF-a3f9").as_deref(), Some("GH-VF-a3f9"));
        assert!(sanitize_title_token("bad token!").is_none());
        assert!(sanitize_title_token("OTHER-1234").is_none());

        let tel = FollowPlayVideoTelemetry::from_json_value(
            &serde_json::json!({
                "tab_id": 7,
                "title_token": "GH-VF-1b2c",
                "current_time_s": 125.5,
                "duration_s": 900.0,
                "paused": false,
                "muted": true,
                "playback_rate": 1.5,
                "video_rect_css": [0.0, 56.0, 1280.0, 720.0],
                "viewport_css": [1280.0, 776.0],
                "dpr": 1.25,
                "video_res": [1920, 1080],
                "tab_capture_active": true,
                "mirror_active": true,
            }),
            "chrome-1",
        );
        assert_eq!(tel.title_token.as_deref(), Some("GH-VF-1b2c"));
        assert_eq!(tel.video_res, Some([1920, 1080]));
        assert!(tel.tab_capture_active && tel.mirror_active);

        let cmd = FollowPlayOverlayCommand::SeekTo(42.5).to_json(7, Some("chrome-1"));
        assert_eq!(cmd["action"], serde_json::json!("seek_to"));
        assert_eq!(cmd["time_s"], serde_json::json!(42.5));
        assert_eq!(cmd["browser_id"], serde_json::json!("chrome-1"));
    }
}
