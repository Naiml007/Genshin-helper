//! 60 Hz heading / 20 Hz full minimap tracking loop, Map (M) FSM, HUD sync, LAN push, and HDR warning.

use crate::mmap_view::ViewFrame;
use crate::session_recorder::SessionFrameMeta;
use crate::state::{
    AppState, NavDiagSnapshot, WINDOW_TITLES, json_f64, json_i64, json_truthy,
    localize_locate_payload,
};
use gh_core::config::{AppConfig, AudioCue};
use gh_core::frame::{FrameBuf, PixelFormat, RectI32};
use gh_core::i18n::{get_language, t, t_lang};
use gh_core::multimap::MultimapDb;
use gh_core::nav_controller::NavState;
use gh_core::ui_layout::{
    compute_tracker_hud_crop, compute_tracker_hud_crop_union, compute_ui_layout,
};
use gh_cv::locator::{DEFAULT_AREA_NAMES, LocateResult, MapLocator};
use gh_cv::map_state::{
    CLOSE_PROBE_DEFAULT_THRESHOLD, MAX_RETRIES, MapScreenStateMachine, MapState, MapStepResult,
};
use gh_cv::minimap_tracker::{MinimapPose, TrackerState};
use gh_hud::layered::query_monitor_work_area;
use gh_hud::mmap_overlay::MMapOverlayMode;
use gh_hud::toast::ToastKind;
use gh_net::pin_guide::HoYoLABLabelCatalog;
use gh_win32::capture::WindowFinder;
use gh_win32::game_settings::check_uipi_status;
use gh_win32::runtime::HighResTimer;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub const MINIMAP_TICK_S: f64 = 1.0 / 60.0;
pub const MINIMAP_PAUSED_TICK_S: f64 = 0.050;
/// Tick period while the M-Map is open with route or single-pin guidance (60 fps target).
pub const MMAP_GUIDE_TICK_S: f64 = 1.0 / 60.0;
/// With nothing to point at for this long, the M-Map overlay shows the text banner instead
/// (the first registration usually lands well within it after the map opens).
pub const MMAP_FALLBACK_DELAY: Duration = Duration::from_millis(700);
/// A longer gap between M-Map ticks restarts that grace period (map reopened, game refocused).
const MMAP_FALLBACK_GAP: Duration = Duration::from_millis(300);
/// Brief non-drawer dip grace before switching an already-visible M-Map overlay to the fallback
/// banner, eliminating black-out flicker between re-registrations.
const MMAP_DIP_HOLD: Duration = Duration::from_millis(250);
pub const MINIMAP_FULL_STEP_S: f64 = 0.05;
pub const WINDOW_LOOKUP_CACHE_S: f64 = 0.25;
pub const HDR_CLIP_STREAK_WARN: usize = 8;

#[inline]
fn minimap_loop_target_interval_s(
    session_rec_active: bool,
    paused_minimap_streak: usize,
) -> f64 {
    if !session_rec_active && paused_minimap_streak >= 3 {
        MINIMAP_PAUSED_TICK_S
    } else {
        MINIMAP_TICK_S
    }
}

/// How long a lost tracker searches at full loop speed before it settles into the normal step pace.
/// Long enough for a teleport or loading screen to recover without any added delay.
const LOST_FULL_SPEED_S: f64 = 2.0;
/// How often a loaded farm route is checked for respawned sections (respawn takes hours).
const RESPAWN_CHECK_S: f64 = 60.0;

/// Loop interval while the minimap is visible but the position is unknown. Every such tick is a
/// full search, so without a pace a long loss keeps a whole core busy exactly on slow machines.
#[inline]
fn lost_loop_interval_s(lost_for_s: f64, full_step_s: f64, compute_s: f64) -> f64 {
    if lost_for_s < LOST_FULL_SPEED_S {
        MINIMAP_TICK_S
    } else {
        full_step_s.max(compute_s * 1.5)
    }
}

/// Gates 60 Hz heading-only captures to active in-game HUD/Radar consumers with recent motion
/// and enough capture headroom that heading-only ticks fit below `full_step_s`.
#[inline]
fn should_capture_heading_fast(
    base_ok: bool,
    has_live_heading_consumer: bool,
    heading_idle_streak: usize,
    capture_floor_s: f64,
    full_step_s: f64,
) -> bool {
    base_ok
        && has_live_heading_consumer
        && heading_idle_streak < 6
        && capture_floor_s < full_step_s
}

/// Effective live minimap loop interval factoring in capture duty cycle, consumer gating, and
/// extended pause/loss backoff while preserving deterministic recording cadence.
#[allow(clippy::too_many_arguments)]
#[inline]
fn effective_minimap_interval_s(
    session_rec_active: bool,
    recorder_active: bool,
    paused_streak: usize,
    lost_for_s: Option<f64>,
    full_step_s: f64,
    compute_s: f64,
    capture_floor_s: f64,
    heading_fast_enabled: bool,
) -> f64 {
    if session_rec_active || recorder_active {
        return minimap_loop_target_interval_s(session_rec_active, paused_streak);
    }
    if let Some(lf) = lost_for_s {
        let base = lost_loop_interval_s(lf, full_step_s, compute_s);
        let extended = if lf >= 8.0 {
            base.max(0.250)
        } else if lf >= 5.0 {
            base.max(0.150)
        } else {
            base
        };
        return extended.max(capture_floor_s);
    }
    if paused_streak >= 16 {
        return 0.100_f64.max(capture_floor_s * 1.5).min(0.200);
    }
    if paused_streak >= 3 {
        return MINIMAP_PAUSED_TICK_S.max(capture_floor_s);
    }
    if !heading_fast_enabled {
        return full_step_s.max(capture_floor_s);
    }
    MINIMAP_TICK_S.max(capture_floor_s)
}

/// `(min_interval_s, min_move_world, min_angle_deg)` for `MINIMAP_POSITION` broadcasts.
/// Explicitly hidden web map tabs drop to low-rate position-only updates while keeping instant
/// space changes and immediate wake-on-focus.
#[inline]
fn minimap_bcast_thresholds(web_tab_hidden: bool) -> (f64, f64, f64) {
    if web_tab_hidden {
        (0.40, 4.0, f64::INFINITY)
    } else {
        (0.05, 0.8, 2.0)
    }
}

#[inline]
fn hud_dist_key(distance_m: f64) -> i64 {
    if distance_m <= 25.0 {
        (distance_m * 4.0).round() as i64
    } else {
        (distance_m * 2.0).round() as i64
    }
}

#[inline]
fn hud_delta_key(distance_m: f64, delta_deg: Option<f64>) -> Option<i64> {
    if distance_m <= 25.0 {
        delta_deg.map(|d| d.round() as i64)
    } else {
        delta_deg.map(|d| (d / 2.0).round() as i64)
    }
}

#[inline]
fn angle_diff_deg(a: Option<f64>, b: Option<f64>) -> f64 {
    match (a, b) {
        (None, None) => 0.0,
        (None, _) | (_, None) => 180.0,
        (Some(va), Some(vb)) => (((va - vb + 180.0).rem_euclid(360.0)) - 180.0).abs(),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct MmBcastState {
    map_id: i32,
    area_id: Option<i32>,
    lat: f64,
    lng: f64,
    heading: Option<f64>,
    camera_heading: Option<f64>,
    is_underground: bool,
    floor_id: Option<i32>,
}

fn resolve_minimap_area(
    maps_db: &MultimapDb,
    locator: Option<&MapLocator>,
    map_id: i32,
    world_x: f64,
    world_y: f64,
) -> (Option<i32>, Option<String>) {
    if map_id != 2 {
        return (None, None);
    }
    let Some((aid, db_name)) = maps_db.nearest_area_for_pos(map_id, world_x, world_y) else {
        return (None, None);
    };
    let name = db_name
        .or_else(|| locator.and_then(|l| l.area_names_map().get(&aid).cloned()))
        .or_else(|| {
            DEFAULT_AREA_NAMES
                .iter()
                .find(|&&(id, _)| id == aid)
                .map(|&(_, n)| n.to_owned())
        });
    (Some(aid), name)
}

#[derive(Debug, Clone, PartialEq)]
struct HudSig {
    state: NavState,
    target_id: Option<String>,
    dist_key: Option<i64>,
    delta_key: Option<i64>,
    floor_mismatch: bool,
    route_target_name: String,
    route_step: Option<usize>,
    route_total: Option<usize>,
    route_target_map_id: Option<i32>,
    route_section_label: String,
    route_stop_kind: String,
    remaining_count: usize,
    show_spot_card: bool,
    rect: (i32, i32, i32, i32),
    position: String,
    lang: String,
    sync_label: String,
    guide_label: String,
    desc: String,
    image_url: String,
}

impl HudSig {
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        guidance: &gh_core::nav_controller::NavGuidance,
        game_rect: RectI32,
        position: &str,
        cur_lang: &str,
        sync_label: &str,
        guide_label: &str,
    ) -> bool {
        let target_id = guidance.target.as_ref().map(|t| t.id.as_str());
        let desc = guidance
            .target
            .as_ref()
            .map(|t| t.description.as_str())
            .unwrap_or("");
        let image_url = guidance
            .target
            .as_ref()
            .map(|t| t.image_url.as_str())
            .unwrap_or("");
        self.state == guidance.state
            && self.target_id.as_deref() == target_id
            && self.dist_key == Some(hud_dist_key(guidance.distance_m))
            && self.delta_key == hud_delta_key(guidance.distance_m, guidance.delta_deg)
            && self.floor_mismatch == guidance.floor_mismatch
            && self.route_target_name == guidance.route_target_name
            && self.route_step == guidance.route_step
            && self.route_total == guidance.route_total
            && self.route_target_map_id == guidance.route_target_map_id
            && self.route_section_label == guidance.route_section_label
            && self.route_stop_kind == guidance.route_stop_kind
            && self.remaining_count == guidance.remaining_count
            && self.show_spot_card == guidance.show_spot_card
            && self.rect == (game_rect.x, game_rect.y, game_rect.width, game_rect.height)
            && self.position == position
            && self.lang == cur_lang
            && self.sync_label == sync_label
            && self.guide_label == guide_label
            && self.desc == desc
            && self.image_url == image_url
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickMode {
    MinimapFast,
    Minimap,
    MapM,
    MapMPaused,
    IdleClosed,
}

pub const fn tick_mode_str(mode: TickMode) -> &'static str {
    match mode {
        TickMode::MinimapFast => "minimap_fast",
        TickMode::Minimap => "minimap",
        TickMode::MapM => "map_m",
        TickMode::MapMPaused => "map_m_paused",
        TickMode::IdleClosed => "idle_closed",
    }
}

/// Bucket name used for `unrecorded_ticks` in `meta.jsonl`: matches the existing `mode` strings,
/// with a dedicated `"map_m_settling"` key for M-Map ticks involving `MapState::Settling` before or
/// after the step.
pub const fn unrecorded_tick_bucket(
    mode: TickMode,
    map_pre_state: Option<MapState>,
    map_post_state: Option<MapState>,
) -> &'static str {
    if matches!(mode, TickMode::MapM)
        && (matches!(map_pre_state, Some(MapState::Settling))
            || matches!(map_post_state, Some(MapState::Settling)))
    {
        "map_m_settling"
    } else {
        tick_mode_str(mode)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionFrameDecision {
    Drop,
    KeepByGate,
    KeepForcedSettling,
}

impl SessionFrameDecision {
    pub const fn should_keep(self) -> bool {
        !matches!(self, Self::Drop)
    }

    pub const fn is_forced(self) -> bool {
        matches!(self, Self::KeepForcedSettling)
    }
}

/// Pure keep/drop decision for `SessionRecorder` frames on each tracking-loop tick:
/// - Recording inactive -> `Drop`.
/// - Inter-frame fps gate elapsed (`gate_ok`) -> `KeepByGate`.
/// - Gate not elapsed + `TickMode::MapM` with `MapState::Settling` before or after the step ->
///   `KeepForcedSettling` (keeps every open, settling, and sync transition tick by reusing the
///   already-captured M-Map frame).
/// - All other ticks -> `Drop`.
pub const fn decide_session_frame_keep(
    recording_active: bool,
    gate_ok: bool,
    mode: TickMode,
    map_pre_state: Option<MapState>,
    map_post_state: Option<MapState>,
) -> SessionFrameDecision {
    if !recording_active {
        return SessionFrameDecision::Drop;
    }
    if gate_ok {
        return SessionFrameDecision::KeepByGate;
    }
    if matches!(mode, TickMode::MapM)
        && (matches!(map_pre_state, Some(MapState::Settling))
            || matches!(map_post_state, Some(MapState::Settling)))
    {
        return SessionFrameDecision::KeepForcedSettling;
    }
    SessionFrameDecision::Drop
}

pub struct TickOutput {
    pub mode: TickMode,
    pub full_frame: Option<Arc<FrameBuf>>,
    /// M-Map FSM state immediately before `step_frame` ran (populated only when `step_map_frame` executes).
    pub map_pre_state: Option<MapState>,
    pub step_res: Option<MapStepResult>,
    pub pose: Option<MinimapPose>,
    /// M-Map view tracking result (route guidance only).
    pub view: Option<ViewFrame>,
    /// True when the M-Map frame was captured via overlay-blind per-window WGC (`CreateForWindow`),
    /// making it CV-safe to set `mmap_overlay` to `WDA_NONE` for OBS/ShadowPlay recording.
    pub overlay_capture_safe: bool,
    /// Monotonic timestamp (seconds) actually resolved inside `run_tick_worker` after capture.
    pub tick_ts: f64,
    /// Atomic full-client frame captured for `SessionRecorder` from the exact same capture as CV.
    pub session_frame: Option<Arc<FrameBuf>>,
    /// Capture path (`"gdi"`, `"wgc_hdr"`, `"wgc_window"`) of `session_frame`.
    pub session_capture_path: Option<&'static str>,
    /// Auto-detected/effective Gamepad HUD layout on `TickMode::Minimap` ticks (`None` otherwise).
    pub active_gamepad_hud: Option<bool>,
}

struct PendingVerify {
    ticks: usize,
    res: LocateResult,
}

/// Which `MapLocator::locate_player_frame` call `apply_tick_output` expects for this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingLocateKind {
    AutoSync,
    PendingVerify,
}

type CachedWorkArea = (RectI32, (i32, i32, i32, i32));

/// Persistent cross-tick state shared between live `run_tracking_loop` and deterministic `gh-sim`.
#[derive(Default)]
pub struct LoopRuntimeState {
    pending_verify: Option<PendingVerify>,
    nav_hud_visible: bool,
    last_hud_sig: Option<HudSig>,
    last_mm_bcast_ts: Option<f64>,
    last_mm_pos_bcast_ts: Option<f64>,
    last_respawn_check_ts: Option<f64>,
    last_mm_bcast_state: Option<MmBcastState>,
    last_pose_tracking: bool,
    gate_reject_streak: usize,
    /// `(since_s, last_s)` of the current stretch without a drawable M-Map guide scene.
    mmap_no_scene: Option<(f64, f64)>,
    /// True once the M-Map overlay has drawn at least one scene since the map opened.
    mmap_had_scene: bool,
    last_nav_target_id: Option<String>,
    last_guide_target_id: Option<String>,
    last_nav_hud_gamepad_mode: Option<bool>,
    hdr_clip_streak: usize,
    hdr_warned: bool,
    last_wgc_win_status: String,
    last_wgc_win_status_gen: u64,
    map_m_synced_chimed: bool,
    /// Map the web page was last sent to, by an M sync or by following the player.
    web_map_id: Option<i32>,
    last_work_area: Option<CachedWorkArea>,
    last_web_tab_visible: bool,
    combat_detector: gh_hud::CombatFadeDetector,
    last_combat_faded: bool,
}

impl LoopRuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_pose_tracking(&self) -> bool {
        self.last_pose_tracking
    }

    pub fn has_pending_verify(&self) -> bool {
        self.pending_verify.is_some()
    }

    pub fn gate_reject_streak(&self) -> usize {
        self.gate_reject_streak
    }

    pub fn hdr_clip_streak(&self) -> usize {
        self.hdr_clip_streak
    }

    pub fn nav_hud_visible(&self) -> bool {
        self.nav_hud_visible
    }

    pub fn clear_pending_verify(&mut self) {
        self.pending_verify = None;
    }

    pub fn reset_bcast_and_verify(&mut self) {
        self.pending_verify = None;
        self.last_mm_bcast_ts = None;
        self.last_mm_pos_bcast_ts = None;
        self.last_mm_bcast_state = None;
        self.map_m_synced_chimed = false;
    }

    pub fn reset_mmap_overlay_state(&mut self) {
        self.mmap_no_scene = None;
        self.mmap_had_scene = false;
    }

    pub fn hide_nav_hud(&mut self, state: &AppState, emit_ui: bool) {
        if emit_ui && state.nav_hud.is_guide_video_active() {
            state.stop_guide_video(true, false);
        }
        if emit_ui
            && (self.nav_hud_visible
                || state.nav_hud.is_visible()
                || state.nav_hud.want_visible())
        {
            state.nav_hud.hide();
        }
        self.nav_hud_visible = false;
        self.last_hud_sig = None;
    }
}

/// Environment context for [`apply_tick_output`].
#[derive(Debug, Clone, Copy)]
pub struct PostTickContext {
    pub game_rect: RectI32,
    pub route_needs_mmap: bool,
    pub overlay_mode: MMapOverlayMode,
    pub session_rec_active: bool,
    /// `true` in live `run_tracking_loop`; `false` in headless deterministic `gh-sim` replay
    /// so state transitions, `pending_verify`, `gate_reject_streak`, `hdr_clip_streak`,
    /// `apply_map_m_anchor`, `nav_controller`, and `nav_diag_state` all execute without
    /// spawning Win32 overlay windows or online guide fetches.
    pub enable_ui_side_effects: bool,
}

/// Structured post-tick outcomes returned by [`apply_tick_output`] for replay telemetry.
#[derive(Debug, Clone, Default)]
pub struct TickPostSummary {
    pub map_m_synced: bool,
    pub map_m_anchor: Option<(i32, f64, f64, bool)>,
    pub map_m_sync_payload: Option<Value>,
    pub pending_verify_scheduled: bool,
    pub pending_verify_corrected: bool,
    pub broadcast_minimap_pos: bool,
    /// Sync sent because the player reached another map than the web page shows.
    pub web_follow_payload: Option<Value>,
    /// Sync sent during a teleport's loading screen, before the player arrives.
    pub web_ahead_payload: Option<Value>,
    pub nav_state: Option<String>,
    pub gate_reject_streak: usize,
    pub hdr_clip_streak: usize,
}

/// Builds the exact `SYNC_POSITION_ONLY` broadcast payload used by M-Map auto-sync and
/// pending-verify correction.
pub fn build_sync_position_only_payload(res: &LocateResult, lang: &str) -> Value {
    let mid = res.map_id.unwrap_or(2);
    let loc_map = HoYoLABLabelCatalog::get_map_name(
        mid,
        Some(lang),
        res.map_name.as_deref().unwrap_or(""),
    );
    let mut bcast = match res.to_json_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    bcast.insert(
        "type".to_owned(),
        Value::String("SYNC_POSITION_ONLY".to_owned()),
    );
    bcast.insert("map_name".to_owned(), Value::String(loc_map));
    Value::Object(bcast)
}

/// Builds `SYNC_POSITION_ONLY` with full localization of `map_name`, `area_name`, and
/// `hoyolab_floor_name`/`floor_short`/`floor_name` via `maps_db` and `catalog`.
pub fn build_sync_position_only_payload_with_catalog(
    res: &LocateResult,
    lang: &str,
    maps_db: &MultimapDb,
    catalog: &HoYoLABLabelCatalog,
) -> Value {
    let mut bcast = match res.to_json_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    bcast.insert(
        "type".to_owned(),
        Value::String("SYNC_POSITION_ONLY".to_owned()),
    );
    localize_locate_payload(&mut bcast, res, maps_db, catalog, lang);
    Value::Object(bcast)
}

/// A place to show on the web page without an opened M-Map to locate the player on.
struct WebPlace {
    map_id: i32,
    area_id: Option<i32>,
    area_name: Option<String>,
    x: f64,
    y: f64,
    heading: f64,
    /// `(floor_id, group_id, short name)` when underground.
    floor: Option<(Option<i32>, Option<i32>, String)>,
}

/// The same `SYNC_POSITION_ONLY` message an M-Map sync sends.
fn web_sync_payload(state: &AppState, lang: &str, place: &WebPlace) -> Value {
    let underground = place.floor.is_some();
    let (floor_id, group_id, floor) =
        place.floor.clone().unwrap_or_else(|| (None, None, "G".to_owned()));
    let res = LocateResult {
        detected: true,
        has_world_coords: true,
        map_id: Some(place.map_id),
        area_id: place.area_id,
        area_name: place.area_name.clone(),
        world_x: Some(place.x),
        world_y: Some(place.y),
        lat: Some(place.y),
        lng: Some(place.x),
        heading: place.heading,
        is_underground: underground,
        floor_name: floor.clone(),
        floor_short: floor,
        group_id,
        floor_id,
        has_layers: underground,
        ..LocateResult::default()
    };
    build_sync_position_only_payload_with_catalog(&res, lang, &state.maps_db(), &state.label_catalog)
}

/// While the loading screen of a teleport is up, sends the web page (and/or App Map) to the
/// destination read off the teleport panel so both are already loaded on arrival.
fn send_web_ahead(
    state: &Arc<AppState>,
    rt: &mut LoopRuntimeState,
    ts: f64,
    emit_ui: bool,
    broadcast_web: bool,
) -> Option<Value> {
    let dest = {
        let mut tracker = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
        tracker.as_mut()?.0.take_departure(ts)?
    };
    let lang = get_language();
    let maps_db = state.maps_db();
    let (area_id, area_name) = {
        let assets = state.live_assets();
        resolve_minimap_area(&assets.maps_db, assets.locator.as_deref(), dest.map_id, dest.x, dest.y)
    };
    let floor = dest.floor_id.map(|fid| {
        let short = state.localize_floor(dest.map_id, Some(fid), "", None, true, &lang).short;
        (Some(fid), maps_db.resolve_floor_group_id(dest.map_id, fid), short)
    });
    if emit_ui && state.world_map.is_open() {
        let floor_short = floor
            .as_ref()
            .map(|(_, _, s)| s.clone())
            .unwrap_or_default();
        state.prefetch_underground_overlays_around(dest.map_id, dest.x, dest.y);
        let _ = state.push_world_map_player_ex(
            dest.map_id,
            dest.x,
            dest.y,
            Some(0.0),
            Some(0.0),
            dest.floor_id.is_some(),
            dest.floor_id,
            floor_short,
            true,
        );
    }
    if !broadcast_web {
        return None;
    }
    let payload = web_sync_payload(
        state,
        &lang,
        &WebPlace {
            map_id: dest.map_id,
            area_id,
            area_name,
            x: dest.x,
            y: dest.y,
            heading: 0.0,
            floor,
        },
    );
    if emit_ui {
        // Marked as handled: the player has not arrived, so no "synced" toast or sound yet.
        state.server.broadcast(payload.clone(), true, false);
    }
    rt.web_map_id = Some(dest.map_id);
    tracing::info!("[Web] Loading screen: opening map {} ahead of arrival", dest.map_id);
    tracing::debug!("[Web] departure ts={ts:.2} map={} wp={}", dest.map_id, dest.waypoint_id);
    Some(payload)
}

#[derive(Debug, Clone)]
pub struct TickParams {
    pub game_hwnd: isize,
    pub cl: i32,
    pub ct: i32,
    pub cw: i32,
    pub ch: i32,
    pub is_closed: bool,
    pub do_auto_sync: bool,
    pub do_minimap: bool,
    pub fast_ok: bool,
    /// Track the M-Map view for route guidance; `guide_map` = the route's map (slider-scale
    /// fallback until a view is registered).
    pub guide_view: bool,
    pub guide_map: i32,
    /// User wants HUDs visible in screen recordings AND M-Map route guidance is active.
    pub want_window_capture: bool,
    /// Explicit monotonic timestamp (seconds) for deterministic replay; `None` in live mode
    /// reads `state.start_instant.elapsed()` right after capture (preserving exact live timing).
    pub now_s: Option<f64>,
    /// Mouse hotspot in client pixels for M-Map cursor masking (`None` when outside or absent).
    pub cursor_client: Option<(f64, f64)>,
    /// When `true`, captures a single full-client frame and slices the HUD crop from that exact
    /// same buffer so `SessionRecorder` and CV share zero-skew pixels without an extra capture.
    pub capture_session_frame: bool,
    /// `true` whenever a `SessionRecorder` is active on this tick (even when `capture_session_frame`
    /// is `false` due to the 45 ms fps gate), allowing `step_map_frame` to reuse its already-captured
    /// full frame on Settling ticks without adding any capture to minimap or closed-probe ticks.
    pub session_rec_active: bool,
}

/// Rate limit for gated bottom-strip Chat UI visual detection (runs ONLY while Paimon badge is
/// absent and Map M is closed, so normal gameplay pays zero extra screen captures).
const CHAT_UI_PROBE_INTERVAL: Duration = Duration::from_millis(200);

struct TickCaptureScratch {
    mm_fast: FrameBuf,
    probe_roi: FrameBuf,
    hud_bgra: FrameBuf,
    chat_strip: FrameBuf,
    chat_debouncer: gh_cv::chat_ui::ChatUiDebouncer,
    last_chat_probe: Option<Instant>,
    ring_prev_was_tracking: bool,
    ring_non_tracking_pushes: u8,
    ring_last_non_tracking_ts: Option<f64>,
    /// Time this tick spent waiting for screen captures, which is not CPU load.
    capture_ms: f64,
}

impl Default for TickCaptureScratch {
    fn default() -> Self {
        Self {
            mm_fast: FrameBuf::new_zeroed(0, 0, PixelFormat::Bgra8),
            probe_roi: FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8),
            hud_bgra: FrameBuf::new_zeroed(0, 0, PixelFormat::Bgra8),
            chat_strip: FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8),
            chat_debouncer: gh_cv::chat_ui::ChatUiDebouncer::default(),
            last_chat_probe: None,
            ring_prev_was_tracking: false,
            ring_non_tracking_pushes: 0,
            ring_last_non_tracking_ts: None,
            capture_ms: 0.0,
        }
    }
}

impl TickCaptureScratch {
    fn clear(&mut self) {
        self.mm_fast.data.clear();
        self.mm_fast.data.shrink_to_fit();
        self.probe_roi.data.clear();
        self.probe_roi.data.shrink_to_fit();
        self.hud_bgra.data.clear();
        self.hud_bgra.data.shrink_to_fit();
        self.chat_strip.data.clear();
        self.chat_strip.data.shrink_to_fit();
        self.chat_debouncer.reset();
        self.last_chat_probe = None;
        self.ring_prev_was_tracking = false;
        self.ring_non_tracking_pushes = 0;
        self.ring_last_non_tracking_ts = None;
    }
}

fn crop_top_left_bgra_into(full: &FrameBuf, w: usize, h: usize, dst: &mut FrameBuf) -> bool {
    if full.format != PixelFormat::Bgra8 || w == 0 || h == 0 {
        return false;
    }
    let cw = w.min(full.width as usize);
    let ch = h.min(full.height as usize);
    if cw == 0 || ch == 0 {
        return false;
    }
    let row_bytes = cw * 4;
    let total = row_bytes * ch;
    dst.width = cw as u32;
    dst.height = ch as u32;
    dst.stride = row_bytes;
    dst.format = PixelFormat::Bgra8;
    if dst.data.len() > total {
        dst.data.truncate(total);
    } else if dst.data.len() < total {
        dst.data.resize(total, 0);
    }
    for y in 0..ch {
        let s_off = y * full.stride;
        let d_off = y * dst.stride;
        dst.data[d_off..d_off + row_bytes].copy_from_slice(&full.data[s_off..s_off + row_bytes]);
    }
    true
}

#[inline]
fn resolve_tick_ts(state: &AppState, now_override: Option<f64>) -> f64 {
    now_override.unwrap_or_else(|| state.start_instant.elapsed().as_secs_f64())
}

/// Captured M-Map frame → state machine step (+ view tracking when guiding).
fn step_map_frame(
    state: &AppState,
    frame: FrameBuf,
    p: &TickParams,
    overlay_capture_safe: bool,
) -> TickOutput {
    let tick_ts = resolve_tick_ts(state, p.now_s);
    let (pre_state, step) = {
        let mut sm = state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pre = sm.state();
        let res = sm.step_frame(Some(frame.as_view()));
        (pre, res)
    };
    let frame = Arc::new(frame);
    if p.do_minimap {
        let intent = &state.teleport_intent;
        intent.on_map_frame(
            &frame,
            step.check.slider_res.as_ref(),
            || state.locator(),
            tick_ts,
        );
        let mut tracker = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((tr, _)) = tracker.as_mut() {
            intent.sync_tracker(tr);
        }
    }
    let view = match state.mmap_view.as_ref() {
        Some(engine) if p.guide_view && step.state != MapState::Closed => {
            Some(engine.step_at(
                Arc::clone(&frame),
                step.check.slider_res.as_ref(),
                p.cursor_client,
                p.guide_map,
                p.now_s,
            ))
        }
        _ => None,
    };
    let keep = decide_session_frame_keep(
        p.session_rec_active,
        p.capture_session_frame,
        TickMode::MapM,
        Some(pre_state),
        Some(step.state),
    )
    .should_keep();
    let (session_frame, session_capture_path) = if keep {
        let cap_path = if overlay_capture_safe {
            "wgc_window"
        } else if state.capturer.is_region_hdr(p.cl, p.ct, p.cw, p.ch) {
            "wgc_hdr"
        } else {
            "gdi"
        };
        (Some(Arc::clone(&frame)), Some(cap_path))
    } else {
        (None, None)
    };
    TickOutput {
        mode: TickMode::MapM,
        full_frame: Some(frame),
        map_pre_state: Some(pre_state),
        step_res: Some(step),
        pose: None,
        view,
        overlay_capture_safe,
        tick_ts,
        session_frame,
        session_capture_path,
        active_gamepad_hud: None,
    }
}

pub fn run_tick_worker(state: &AppState, p: TickParams) -> TickOutput {
    let mut scratch = TickCaptureScratch::default();
    run_tick_worker_with_scratch(state, p, &mut scratch, None)
}

fn capture_map_frame_into(
    state: &AppState,
    p: &TickParams,
    scratch_frame: &mut FrameBuf,
) -> (Option<FrameBuf>, bool) {
    let cl = p.cl;
    let ct = p.ct;
    let cw = p.cw;
    let ch = p.ch;
    if p.want_window_capture && p.game_hwnd != 0 {
        match state
            .capturer
            .capture_window_client_outcome_into(p.game_hwnd, cl, ct, cw, ch, scratch_frame)
        {
            gh_win32::wgc_hdr::WgcWindowCaptureOutcome::Frame(wf) => (Some(wf), true),
            gh_win32::wgc_hdr::WgcWindowCaptureOutcome::WarmingUp
            | gh_win32::wgc_hdr::WgcWindowCaptureOutcome::Failed => {
                if !p.is_closed && state.mmap_overlay.capture_visible() {
                    // Zero-frame CV safety guard: switch overlay back to WDA_EXCLUDEFROMCAPTURE and
                    // skip this single transition frame rather than feeding overlay pixels into CV.
                    state.mmap_overlay.set_capture_visible(false);
                    (None, false)
                } else if state.capturer.capture_region_into(cl, ct, cw, ch, scratch_frame) {
                    (Some(std::mem::replace(scratch_frame, FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8))), false)
                } else {
                    (None, false)
                }
            }
        }
    } else if !p.is_closed && state.mmap_overlay.capture_visible() {
        state.mmap_overlay.set_capture_visible(false);
        (None, false)
    } else if state.capturer.capture_region_into(cl, ct, cw, ch, scratch_frame) {
        (Some(std::mem::replace(scratch_frame, FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8))), false)
    } else {
        (None, false)
    }
}

/// Top-left `(width, height)` crop the tracker needs, or `None` when the layout is unsupported.
fn tracker_hud_capture_size(
    state: &AppState,
    cw: i32,
    ch: i32,
    gamepad_safe: bool,
) -> Option<(i32, i32)> {
    let (mut hud_w, mut hud_h) = compute_tracker_hud_crop_union(cw as u32, ch as u32).ok()?;
    if let Some((bw, bh)) = state.capturer.top_left_hud_bounds()
        && let Ok(base_lay) = compute_ui_layout(cw as u32, ch as u32, gamepad_safe)
    {
        let (base_w, base_h) = compute_tracker_hud_crop(&base_lay);
        if bw >= base_w && bh >= base_h {
            hud_w = hud_w.min(bw);
            hud_h = hud_h.min(bh);
        }
    }
    Some((hud_w, hud_h))
}

fn run_tick_worker_with_scratch(
    state: &AppState,
    p: TickParams,
    scratch: &mut TickCaptureScratch,
    recycled_mmap: Option<FrameBuf>,
) -> TickOutput {
    let TickParams {
        cl,
        ct,
        cw,
        ch,
        is_closed,
        do_auto_sync,
        do_minimap,
        fast_ok,
        capture_session_frame,
        ..
    } = p;
    scratch.capture_ms = 0.0;
    if fast_ok && !capture_session_frame {
        let fast_rect_opt = {
            let mut tr_guard = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
            tr_guard
                .as_mut()
                .and_then(|(tr, _)| tr.minimap_capture_rect_active(cw as u32, ch as u32).ok())
        };
        if let Some(rx_rect) = fast_rect_opt
            && rx_rect.width > 0
            && rx_rect.height > 0
        {
            let t_cap = Instant::now();
            let got_fast = state.capturer.capture_region_bgra_into(
                cl + rx_rect.x,
                ct + rx_rect.y,
                rx_rect.width,
                rx_rect.height,
                &mut scratch.mm_fast,
            );
            scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
            let now = resolve_tick_ts(state, p.now_s);
            let fast_pose = {
                let mut tr_guard = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
                tr_guard.as_mut().and_then(|(tr, last_ts)| {
                    let ts = if now < *last_ts { *last_ts } else { now };
                    *last_ts = ts;
                    tr.step_headings_only(
                        got_fast.then(|| scratch.mm_fast.as_view()),
                        Some(ts),
                    )
                })
            };
            if let Some(pose) = fast_pose {
                return TickOutput {
                    mode: TickMode::MinimapFast,
                    full_frame: None,
                    map_pre_state: None,
                    step_res: None,
                    pose: Some(pose),
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: now,
                    session_frame: None,
                    session_capture_path: None,
                    active_gamepad_hud: None,
                };
            }
        }
    }

    if is_closed {
        let gamepad_hud_active = state
            .config
            .read()
            .map(|c| c.gamepad.hud_safe_area)
            .unwrap_or(false)
            || state
                .tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|(tr, _)| tr.active_gamepad_hud());
        let has_anchors = state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .has_anchor_templates();
        let gamepad_safe = state
            .config
            .read()
            .expect("config lock poisoned")
            .gamepad
            .hud_safe_area;
        let use_close_probe = has_anchors && !gamepad_hud_active;
        let pr = if use_close_probe {
            MapScreenStateMachine::get_close_probe_rect(cl, ct, cw, ch)
        } else {
            MapScreenStateMachine::get_slider_probe_rect(cl, ct, cw, ch)
        };
        let hud_size = do_minimap
            .then(|| tracker_hud_capture_size(state, cw, ch, gamepad_safe))
            .flatten();
        // Every GDI capture blocks for about 5 ms on the desktop compositor, so take the HUD first:
        // while the Paimon badge is on screen the full-screen map cannot be open, and the second
        // capture and its template search are not needed.
        let mut hud_ok = false;
        let mut hud_captured = false;
        let mut paimon_hit = None;
        if let Some((hud_w, hud_h)) = hud_size
            && !capture_session_frame
        {
            let t_cap = Instant::now();
            hud_ok = hud_w > 0
                && hud_h > 0
                && state
                    .capturer
                    .capture_region_bgra_into(cl, ct, hud_w, hud_h, &mut scratch.hud_bgra);
            scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
            hud_captured = true;
        }
        if hud_ok {
            paimon_hit = state
                .tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|(tr, _)| {
                    tr.paimon_badge_probe(
                        scratch.hud_bgra.as_view(),
                        cw as u32,
                        ch as u32,
                        gamepad_safe,
                    )
                });
        }
        let map_ruled_out = paimon_hit.is_some();
        let probe_wanted = !map_ruled_out && pr.width > 0 && pr.height > 0;
        let mut got_roi = false;
        if probe_wanted {
            let t_cap = Instant::now();
            got_roi = state.capturer.capture_region_into(
                pr.x,
                pr.y,
                pr.width,
                pr.height,
                &mut scratch.probe_roi,
            );
            scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
        }
        let probe_hit = if !probe_wanted {
            false
        } else if use_close_probe {
            let mut sm = state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sm.is_close_x_probe_frame(
                got_roi.then(|| scratch.probe_roi.as_view()),
                ch as usize,
                CLOSE_PROBE_DEFAULT_THRESHOLD,
            )
            .0
        } else {
            MapScreenStateMachine::is_slider_probe_frame(
                got_roi.then(|| scratch.probe_roi.as_view()),
                cw as usize,
                ch as usize,
            )
            .0
        };

        if probe_hit {
            if scratch.chat_debouncer.is_open() || state.hotkey_mgr.is_chat_ui_open() {
                scratch.chat_debouncer.reset();
                state.hotkey_mgr.set_chat_ui_open(false);
            }
            let pause_ts = resolve_tick_ts(state, p.now_s);
            state.pause_minimap_tracker_at(pause_ts, "map_m_probe");
            if do_auto_sync {
                let mut mmap_buf = recycled_mmap
                    .unwrap_or_else(|| FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8));
                let t_cap = Instant::now();
                let (frame_opt, overlay_capture_safe) =
                    capture_map_frame_into(state, &p, &mut mmap_buf);
                scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
                let Some(frame) = frame_opt else {
                    return TickOutput {
                        mode: TickMode::MapM,
                        full_frame: None,
                        map_pre_state: None,
                        step_res: None,
                        pose: None,
                        view: None,
                        overlay_capture_safe: false,
                        tick_ts: pause_ts,
                        session_frame: None,
                        session_capture_path: None,
                        active_gamepad_hud: None,
                    };
                };
                return step_map_frame(state, frame, &p, overlay_capture_safe);
            }
            let (session_frame, session_capture_path) = if capture_session_frame {
                let sf = state.capturer.capture_region(cl, ct, cw, ch).map(Arc::new);
                let cp = sf.as_ref().map(|_| {
                    if state.capturer.is_region_hdr(cl, ct, cw, ch) {
                        "wgc_hdr"
                    } else {
                        "gdi"
                    }
                });
                (sf, cp)
            } else {
                (None, None)
            };
            return TickOutput {
                mode: TickMode::MapMPaused,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: None,
                view: None,
                overlay_capture_safe: false,
                tick_ts: pause_ts,
                session_frame,
                session_capture_path,
                active_gamepad_hud: None,
            };
        }

        // Gated two-layer Chat UI visual guard (live mode only):
        // - While Paimon badge is visible (`map_ruled_out`), chat cannot be open -> zero extra
        //   capture, immediately clear any stale visual-open state.
        // - Only when Paimon badge is absent AND Map M is closed (`!map_ruled_out && !probe_hit`),
        //   probe the small bottom-left chat strip at ~5 Hz (~200 ms) into `scratch.chat_strip`.
        if p.now_s.is_none() {
            if map_ruled_out {
                if scratch.chat_debouncer.is_open() || state.hotkey_mgr.is_chat_ui_open() {
                    scratch.chat_debouncer.reset();
                    state.hotkey_mgr.set_chat_ui_open(false);
                }
            } else if cw >= 320
                && ch >= 240
                && scratch
                    .last_chat_probe
                    .is_none_or(|t| t.elapsed() >= CHAT_UI_PROBE_INTERVAL)
            {
                scratch.last_chat_probe = Some(Instant::now());
                let (cx, cy, cw_s, ch_s) =
                    gh_cv::chat_ui::chat_ui_bottom_strip_roi(cw as u32, ch as u32);
                if cw_s > 0 && ch_s > 0 {
                    let t_cap = Instant::now();
                    let got_chat = state.capturer.capture_region_into(
                        cl + cx as i32,
                        ct + cy as i32,
                        cw_s as i32,
                        ch_s as i32,
                        &mut scratch.chat_strip,
                    );
                    scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
                    if got_chat
                        && let Some(strip_arr) =
                            gh_cv::ops::color::frame_view_as_bgr_or_bgra(scratch.chat_strip.as_view())
                    {
                        let det = gh_cv::chat_ui::detect_chat_ui_in_bottom_strip(
                            strip_arr,
                            cw as u32,
                            ch as u32,
                            cx,
                            cy,
                        );
                        // Reconcile if VK_ESCAPE / standby / background cleared visual-open while
                        // the worker scratch debouncer still remembered `open == true`.
                        if scratch.chat_debouncer.is_open() && !state.hotkey_mgr.is_chat_ui_open() {
                            scratch.chat_debouncer.reset();
                        }
                        let open = scratch.chat_debouncer.update(det.open);
                        state.hotkey_mgr.set_chat_ui_open(open);
                    }
                }
            }
        }

        if let Some((hud_w, hud_h)) = hud_size {
            // Single-capture guarantee when SessionRecorder is active: capture the full client
            // frame once and slice `hud_bgra` from that exact buffer (zero timestamp/pixel skew).
            let (has_hud, session_frame, session_capture_path) = if capture_session_frame {
                let full_bgra = if cw > 0 && ch > 0 {
                    state.capturer.capture_region_bgra(cl, ct, cw, ch)
                } else {
                    None
                };
                let cap_path = full_bgra.as_ref().map(|_| {
                    if state.capturer.is_region_hdr(cl, ct, cw, ch) {
                        "wgc_hdr"
                    } else {
                        "gdi"
                    }
                });
                let hud_ok = if hud_w > 0 && hud_h > 0 {
                    full_bgra.as_ref().is_some_and(|f| {
                        crop_top_left_bgra_into(
                            f,
                            hud_w as usize,
                            hud_h as usize,
                            &mut scratch.hud_bgra,
                        )
                    })
                } else {
                    false
                };
                (hud_ok, full_bgra.map(Arc::new), cap_path)
            } else {
                debug_assert!(hud_captured);
                (hud_ok, None, None)
            };
            let hud_bgra_ref: Option<&FrameBuf> = has_hud.then_some(&scratch.hud_bgra);

            let rec_opt = state
                .minimap_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();

            let now = resolve_tick_ts(state, p.now_s);
            let mut prev_ts_for_ring = 0.0_f64;
            let mut manual_lock_auto_cleared = false;
            let pose_opt = {
                let mut tr_guard = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
                tr_guard.as_mut().and_then(|(tr, last_ts)| {
                    prev_ts_for_ring = *last_ts;
                    let ts = if now < *last_ts { *last_ts } else { now };
                    *last_ts = ts;
                    if state.teleport_intent.has_result() {
                        state.teleport_intent.sync_tracker(tr);
                    }
                    tr.set_live_clock(p.now_s.is_none());
                    let was_locked = tr.manual_floor_locked();
                    let heal_before = tr.paimon_heal_count();
                    let pose = tr
                        .step_from_hud_with_paimon_hit(
                            hud_bgra_ref.map(|f| f.as_view()),
                            cw as u32,
                            ch as u32,
                            Some(ts),
                            gamepad_safe,
                            None,
                            if capture_session_frame {
                                None
                            } else {
                                paimon_hit
                            },
                        )
                        .ok()?;
                    let heal_after = tr.paimon_heal_count();
                    if heal_after > heal_before {
                        tracing::warn!(
                            "[Paimon] Auto-healed stale/mismatched paimon_tpl.npz from verified live HUD (heal_count={heal_after})"
                        );
                    }
                    if was_locked && !tr.manual_floor_locked() {
                        manual_lock_auto_cleared = true;
                    }
                    let eff_gp = tr.active_gamepad_hud();
                    if let Some(ref rec) = rec_opt
                        && rec.active()
                    {
                        let mut meta = Map::new();
                        meta.insert("state".to_owned(), json!(pose.state.as_str()));
                        meta.insert("match".to_owned(), json!(pose.match_method));
                        meta.insert("map_id".to_owned(), json!(pose.map_id));
                        meta.insert("world_x".to_owned(), json!(pose.world_x));
                        meta.insert("world_y".to_owned(), json!(pose.world_y));
                        meta.insert("span_world".to_owned(), json!(pose.span_world));
                        meta.insert("map_rotation_deg".to_owned(), json!(pose.map_rotation_deg));
                        meta.insert("underground".to_owned(), json!(pose.is_underground));
                        meta.insert("camera".to_owned(), json!(pose.camera_heading));
                        meta.insert("body".to_owned(), json!(pose.body_heading));
                        meta.insert("view".to_owned(), json!(pose.view_heading));
                        meta.insert("cal_dx_px".to_owned(), json!(pose.cal_dx_px));
                        meta.insert("cal_dy_px".to_owned(), json!(pose.cal_dy_px));
                        rec.add(hud_bgra_ref, cw, ch, ts, Some(meta));
                    }
                    Some((pose, ts, eff_gp))
                })
            };

            if manual_lock_auto_cleared {
                state.server.broadcast(
                    json!({ "type": "MANUAL_FLOOR_LOCK_UPDATED", "locked": false }),
                    false,
                    false,
                );
            }

            if let Some((pose, ts, eff_gp)) = pose_opt {
                // Keep a 4 Hz RAM ring of minimap crops while Tracking, plus up to 4 immediate
                // post-loss frames then at most 1 per 5s so pre-lost frames are not overwritten
                // within ~0.9s before the user triggers Alt+F12.
                if let Some(hud_frame) = hud_bgra_ref {
                    let should_push_ring = if pose.state == TrackerState::Tracking {
                        scratch.ring_prev_was_tracking = true;
                        scratch.ring_non_tracking_pushes = 0;
                        scratch.ring_last_non_tracking_ts = None;
                        (ts * 4.0).floor() != (prev_ts_for_ring * 4.0).floor()
                    } else {
                        if scratch.ring_prev_was_tracking {
                            scratch.ring_prev_was_tracking = false;
                            scratch.ring_non_tracking_pushes = 0;
                            scratch.ring_last_non_tracking_ts = None;
                        }
                        if scratch.ring_non_tracking_pushes < 4 {
                            scratch.ring_non_tracking_pushes += 1;
                            scratch.ring_last_non_tracking_ts = Some(ts);
                            true
                        } else if scratch
                            .ring_last_non_tracking_ts
                            .is_none_or(|prev| ts - prev >= 5.0 || ts < prev)
                        {
                            scratch.ring_last_non_tracking_ts = Some(ts);
                            true
                        } else {
                            false
                        }
                    };
                    if should_push_ring {
                        state.minimap_ring.push(
                            ts,
                            hud_frame.clone(),
                            json!({
                                "state": pose.state.as_str(),
                                "match_method": pose.match_method,
                                "map_id": pose.map_id,
                                "world_x": pose.world_x,
                                "world_y": pose.world_y,
                                "confidence": (pose.confidence * 1000.0).round() / 1000.0,
                                "paimon_score": (pose.paimon_score * 1000.0).round() / 1000.0,
                                "hud_layout": if eff_gp { "gamepad" } else { "desktop" },
                                "is_underground": pose.is_underground,
                                "floor_name": pose.floor_name,
                                "stationary": pose.stationary,
                            }),
                        );
                    }
                }
                return TickOutput {
                    mode: TickMode::Minimap,
                    full_frame: None,
                    map_pre_state: None,
                    step_res: None,
                    pose: Some(pose),
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: ts,
                    session_frame,
                    session_capture_path,
                    active_gamepad_hud: Some(eff_gp),
                };
            }
        }

        let (session_frame, session_capture_path) = if capture_session_frame && cw > 0 && ch > 0 {
            let sf = state.capturer.capture_region(cl, ct, cw, ch).map(Arc::new);
            let cp = sf.as_ref().map(|_| {
                if state.capturer.is_region_hdr(cl, ct, cw, ch) {
                    "wgc_hdr"
                } else {
                    "gdi"
                }
            });
            (sf, cp)
        } else {
            (None, None)
        };
        let idle_ts = resolve_tick_ts(state, p.now_s);
        return TickOutput {
            mode: TickMode::IdleClosed,
            full_frame: None,
            map_pre_state: None,
            step_res: None,
            pose: None,
            view: None,
            overlay_capture_safe: false,
            tick_ts: idle_ts,
            session_frame,
            session_capture_path,
            active_gamepad_hud: None,
        };
    }

    let open_ts = resolve_tick_ts(state, p.now_s);
    state.pause_minimap_tracker_at(open_ts, "map_m_open");
    let mut mmap_buf =
        recycled_mmap.unwrap_or_else(|| FrameBuf::new_zeroed(0, 0, PixelFormat::Bgr8));
    let t_cap = Instant::now();
    let (frame_opt, overlay_capture_safe) = capture_map_frame_into(state, &p, &mut mmap_buf);
    scratch.capture_ms += t_cap.elapsed().as_secs_f64() * 1000.0;
    let Some(frame) = frame_opt else {
        return TickOutput {
            mode: TickMode::MapM,
            full_frame: None,
            map_pre_state: None,
            step_res: None,
            pose: None,
            view: None,
            overlay_capture_safe: false,
            tick_ts: open_ts,
            session_frame: None,
            session_capture_path: None,
            active_gamepad_hud: None,
        };
    };
    step_map_frame(state, frame, &p, overlay_capture_safe)
}

/// Decides whether `apply_tick_output` requires a `MapLocator::locate_player_frame` call for this tick.
///
/// Kept separate from [`apply_tick_output`] so live `run_tracking_loop` can execute the locate call
/// asynchronously on `TrackingWorker` without holding locks across `.await`, while `gh-sim` executes
/// it inline on the same thread.
pub fn prepare_tick_locate(
    rt: &mut LoopRuntimeState,
    cfg: &AppConfig,
    tick_out: &TickOutput,
) -> Option<PendingLocateKind> {
    if tick_out.mode != TickMode::MapM {
        return None;
    }
    let (Some(_), Some(step_res)) = (&tick_out.full_frame, &tick_out.step_res) else {
        return None;
    };
    if !cfg.auto_sync_m {
        return None;
    }
    if step_res.should_auto_sync {
        rt.pending_verify = None;
        return Some(PendingLocateKind::AutoSync);
    }
    if let Some(mut pv) = rt.pending_verify.take()
        && step_res.state == MapState::SyncedIdle
    {
        pv.ticks = pv.ticks.saturating_sub(1);
        if pv.ticks > 0 {
            rt.pending_verify = Some(pv);
        } else {
            // Re-stash so `apply_tick_output` can compare `v_res` against `pv.res`.
            rt.pending_verify = Some(pv);
            return Some(PendingLocateKind::PendingVerify);
        }
    }
    None
}

/// Shared post-tick state machine executed identically by both live `run_tracking_loop` and
/// deterministic `gh-sim` replay.
pub fn apply_tick_output(
    state: &Arc<AppState>,
    rt: &mut LoopRuntimeState,
    cfg_snap: &AppConfig,
    ctx: &PostTickContext,
    tick_out: TickOutput,
    locate_res: Option<(PendingLocateKind, Option<LocateResult>)>,
    on_hide_mmap_overlay: &mut dyn FnMut(),
) -> TickPostSummary {
    apply_tick_output_inner(
        state,
        rt,
        cfg_snap,
        ctx,
        tick_out,
        locate_res,
        on_hide_mmap_overlay,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_tick_output_inner(
    state: &Arc<AppState>,
    rt: &mut LoopRuntimeState,
    cfg_snap: &AppConfig,
    ctx: &PostTickContext,
    mut tick_out: TickOutput,
    locate_res: Option<(PendingLocateKind, Option<LocateResult>)>,
    on_hide_mmap_overlay: &mut dyn FnMut(),
    recycle_mmap_dst: Option<&mut Option<FrameBuf>>,
) -> TickPostSummary {
    let mut summary = TickPostSummary::default();
    let game_rect = ctx.game_rect;
    let width = game_rect.width;
    let height = game_rect.height;
    let emit_ui = ctx.enable_ui_side_effects;

    match tick_out.mode {
        TickMode::Minimap | TickMode::MinimapFast => {
            rt.map_m_synced_chimed = false;
            rt.last_pose_tracking = tick_out
                .pose
                .as_ref()
                .is_some_and(|p| p.state == TrackerState::Tracking);
        }
        _ => {
            rt.last_pose_tracking = false;
        }
    }

    match tick_out.mode {
        TickMode::MapMPaused => {
            rt.hide_nav_hud(state, emit_ui);
            if emit_ui {
                state.hide_radar();
            }
            rt.reset_mmap_overlay_state();
            on_hide_mmap_overlay();
        }
        TickMode::MapM => {
            let cur_sm_state = state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .state();
            if cur_sm_state != MapState::Closed {
                rt.hide_nav_hud(state, emit_ui);
                if emit_ui {
                    state.hide_radar();
                }
            }
            if cur_sm_state == MapState::Closed || !ctx.route_needs_mmap {
                rt.reset_mmap_overlay_state();
                on_hide_mmap_overlay();
            }
            if let (Some(_full_frame), Some(_step_res)) = (&tick_out.full_frame, &tick_out.step_res) {
                match locate_res {
                    Some((PendingLocateKind::AutoSync, res_opt)) => match res_opt {
                        None => {
                            let retrying = {
                                let mut sm = state
                                    .state_machine
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                sm.retries() == 0 && sm.request_retry()
                            };
                            tracing::info!(
                                "[Auto-Sync M] Locate returned None (player arrow not detected); retry={retrying}"
                            );
                        }
                        Some(res) if res.has_world_coords => {
                            let dx_norm = (res.pixel_x - width as f64 * 0.5).abs()
                                / (width as f64 * 0.5).max(1.0);
                            let dy_norm = (res.pixel_y - height as f64 * 0.5).abs()
                                / (height as f64 * 0.5).max(1.0);
                            let inliers = res.inliers_count.unwrap_or(0);
                            let should_retry_low_inliers = if res.map_id == Some(2) && inliers < 2 {
                                let mut sm = state
                                    .state_machine
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                sm.retries() < MAX_RETRIES && sm.request_retry()
                            } else {
                                false
                            };
                            if dx_norm > 0.65 || dy_norm > 0.65 {
                                tracing::info!(
                                    "[Auto-Sync M] Skipped: player arrow off-center ({dx_norm:.2}, {dy_norm:.2}) — user is panning."
                                );
                            } else if should_retry_low_inliers {
                                tracing::info!(
                                    "[Auto-Sync M] Map 2 low-inlier ({inliers}) match — retrying to let waypoints settle."
                                );
                            } else {
                                let mid = res.map_id.unwrap_or(2);
                                if mid == 2 && inliers < 2 {
                                    tracing::info!(
                                        "[Auto-Sync M] Accepted guarded Map 2 match with {inliers} inliers after retries."
                                    );
                                }
                                let lang = get_language();
                                let maps_db = state.maps_db();
                                let payload = build_sync_position_only_payload_with_catalog(
                                    &res,
                                    &lang,
                                    &maps_db,
                                    &state.label_catalog,
                                );
                                if emit_ui {
                                    let seq = state.server.broadcast(payload.clone(), false, false);
                                    if state.audio.play_cue(AudioCue::MapSync, "info", false) {
                                        state.record_engine_sync_chime(seq);
                                        rt.map_m_synced_chimed = true;
                                    }
                                    state.record_session_event_with("sync_broadcast", || {
                                        json!({
                                            "seq": seq,
                                            "msg_type": "SYNC_POSITION_ONLY",
                                            "map_id": mid,
                                        })
                                    });
                                }
                                state.apply_map_m_anchor_at(&res, tick_out.tick_ts);
                                rt.web_map_id = Some(mid);
                                if let Some(engine) = state.mmap_view.as_ref() {
                                    engine.seed_from_locate(&res, false);
                                }
                                summary.map_m_synced = true;
                                summary.map_m_sync_payload = Some(payload);
                                if let (Some(wx), Some(wy)) = (res.world_x, res.world_y) {
                                    summary.map_m_anchor = Some((mid, wx, wy, res.is_underground));
                                }
                                if inliers <= 3 {
                                    rt.pending_verify = Some(PendingVerify { ticks: 4, res });
                                    summary.pending_verify_scheduled = true;
                                }
                            }
                        }
                        Some(res) => {
                            let retrying = state
                                .state_machine
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .request_retry();
                            tracing::info!(
                                "[Auto-Sync M] Locate failed (no world coords, ug={}, region={:?}, retry={retrying}): {}",
                                res.is_underground,
                                res.region_text,
                                res.reason.as_deref().unwrap_or("unknown"),
                            );
                        }
                    },
                    Some((PendingLocateKind::PendingVerify, v_res_opt)) => {
                        if let Some(pv) = rt.pending_verify.take()
                            && let Some(v_res) = v_res_opt
                            && v_res.has_world_coords
                            && let (Some(vwx), Some(vwy), Some(pwx), Some(pwy)) = (
                                v_res.world_x,
                                v_res.world_y,
                                pv.res.world_x,
                                pv.res.world_y,
                            )
                        {
                            let dx_norm = (v_res.pixel_x - width as f64 * 0.5).abs()
                                / (width as f64 * 0.5).max(1.0);
                            let dy_norm = (v_res.pixel_y - height as f64 * 0.5).abs()
                                / (height as f64 * 0.5).max(1.0);
                            if dx_norm <= 0.65 && dy_norm <= 0.65 {
                                let dist = (vwx - pwx).hypot(vwy - pwy);
                                let same_layer = v_res.is_underground == pv.res.is_underground
                                    && v_res.group_id == pv.res.group_id;
                                let v_inl = v_res.inliers_count.unwrap_or(0);
                                let p_inl = pv.res.inliers_count.unwrap_or(0);
                                if (dist > 60.0 && v_inl > p_inl)
                                    || (!same_layer && v_inl >= p_inl)
                                {
                                    let mid = v_res.map_id.unwrap_or(2);
                                    let lang = get_language();
                                    let maps_db = state.maps_db();
                                    let payload = build_sync_position_only_payload_with_catalog(
                                        &v_res,
                                        &lang,
                                        &maps_db,
                                        &state.label_catalog,
                                    );
                                    if emit_ui {
                                        let seq = state.server.broadcast(
                                            payload.clone(),
                                            false,
                                            false,
                                        );
                                        if rt.map_m_synced_chimed {
                                            // Initial AutoSync already played the chime; suppress
                                            // duplicate chime if the web confirms this verify seq.
                                            state.record_engine_sync_chime(seq);
                                        } else if state.audio.play_cue(AudioCue::MapSync, "info", false) {
                                            state.record_engine_sync_chime(seq);
                                            rt.map_m_synced_chimed = true;
                                        }
                                        state.record_session_event_with("sync_broadcast", || {
                                            json!({
                                                "seq": seq,
                                                "msg_type": "SYNC_POSITION_ONLY",
                                                "map_id": mid,
                                            })
                                        });
                                    }
                                    state.apply_map_m_anchor_at(&v_res, tick_out.tick_ts);
                                    rt.web_map_id = Some(mid);
                                    if let Some(engine) = state.mmap_view.as_ref() {
                                        engine.seed_from_locate(&v_res, true);
                                    }
                                    summary.map_m_synced = true;
                                    summary.pending_verify_corrected = true;
                                    summary.map_m_anchor =
                                        Some((mid, vwx, vwy, v_res.is_underground));
                                    summary.map_m_sync_payload = Some(payload);
                                }
                            }
                        }
                    }
                    None => {}
                }

                if cur_sm_state != MapState::Closed && ctx.route_needs_mmap && emit_ui {
                    let lang = get_language();
                    let drawer_open = tick_out.view.is_some_and(|v| v.drawer_open);
                    let effective_transform = if drawer_open {
                        None
                    } else {
                        tick_out
                            .view
                            .and_then(|v| v.transform)
                            .or_else(|| state.mmap_view.as_ref().and_then(|e| e.current_transform()))
                    };
                    let guide = effective_transform.and_then(|t| {
                        state.build_mmap_guide_scene(game_rect, t, ctx.overlay_mode, &lang)
                    });
                    let mut next_scene: Option<gh_hud::mmap_overlay::MMapGuideScene> = None;
                    let mut keep_visible = false;
                    if let Some(sc) = guide {
                        rt.mmap_no_scene = None;
                        rt.mmap_had_scene = true;
                        next_scene = Some(sc);
                    } else {
                        let now = tick_out.tick_ts;
                        let since = match rt.mmap_no_scene {
                            Some((since, last))
                                if (now - last) < MMAP_FALLBACK_GAP.as_secs_f64() =>
                            {
                                since
                            }
                            _ => now,
                        };
                        rt.mmap_no_scene = Some((since, now));
                        let elapsed = (now - since).max(0.0);
                        let show_fallback = if drawer_open {
                            elapsed >= MMAP_FALLBACK_DELAY.as_secs_f64()
                        } else if rt.mmap_had_scene {
                            if elapsed < MMAP_DIP_HOLD.as_secs_f64() {
                                keep_visible = true;
                                false
                            } else {
                                true
                            }
                        } else {
                            elapsed >= MMAP_FALLBACK_DELAY.as_secs_f64()
                        };
                        if show_fallback {
                            next_scene = state.build_mmap_fallback_scene(
                                game_rect,
                                ctx.overlay_mode,
                                &lang,
                                drawer_open,
                            );
                            rt.mmap_had_scene = next_scene.is_some();
                        } else if !keep_visible {
                            rt.mmap_had_scene = false;
                        }
                    }
                    let want_mmap_cap_vis = !ctx.session_rec_active
                        && cfg_snap.nav_hud_capture_visible
                        && tick_out.overlay_capture_safe;
                    if cfg_snap.nav_hud_capture_visible {
                        let wgc_gen = state.capturer.wgc_window_status_gen();
                        if wgc_gen == 0 || wgc_gen != rt.last_wgc_win_status_gen {
                            rt.last_wgc_win_status_gen = wgc_gen;
                            let wgc_st = state.capturer.window_capture_status();
                            if wgc_st != rt.last_wgc_win_status {
                                if wgc_st.contains("failed") {
                                    tracing::warn!(
                                        "[MMap-OBS] Per-window WGC capture unavailable ({wgc_st}); keeping M-Map overlay excluded from capture"
                                    );
                                    state.record_diag_event("wgc_status", &wgc_st);
                                } else if wgc_st.starts_with("active(") {
                                    tracing::info!(
                                        "[MMap-OBS] Per-window WGC capture ready ({wgc_st}); M-Map overlay visible to OBS/recorders"
                                    );
                                    state.record_diag_event("wgc_status", &wgc_st);
                                }
                                rt.last_wgc_win_status = wgc_st;
                            }
                        }
                    } else if !rt.last_wgc_win_status.is_empty() || rt.last_wgc_win_status_gen != 0
                    {
                        rt.last_wgc_win_status.clear();
                        rt.last_wgc_win_status_gen = 0;
                    }
                    state.mmap_overlay.set_capture_visible(want_mmap_cap_vis);
                    let engine_epoch = state.mmap_view.as_ref().map(|e| e.epoch()).unwrap_or(0);
                    let stale_view_tick = tick_out
                        .view
                        .is_some_and(|v| engine_epoch > 0 && v.epoch > 0 && v.epoch < engine_epoch);
                    if let Some(sc) = next_scene {
                        if !stale_view_tick {
                            let scene_gen = tick_out
                                .view
                                .map(|v| v.epoch)
                                .unwrap_or(engine_epoch);
                            state.mmap_overlay.update(sc.with_generation(scene_gen));
                        }
                    } else if !keep_visible {
                        state.mmap_overlay.hide();
                        if let Some(engine) = state.mmap_view.as_ref() {
                            engine.sync_epoch_at_least(state.mmap_overlay.active_generation());
                        }
                    }
                    if let Some(line) = state.mmap_view.as_ref().and_then(|e| e.take_stats_line()) {
                        tracing::info!("{line}");
                    }
                }
            }
        }
        TickMode::Minimap | TickMode::MinimapFast => {
            rt.reset_mmap_overlay_state();
            on_hide_mmap_overlay();
            // Saving gamepad settings also sets the HUD mode, so compare with the HUD itself too.
            if let Some(eff_gp) = tick_out.active_gamepad_hud
                && (rt.last_nav_hud_gamepad_mode != Some(eff_gp)
                    || (emit_ui && state.nav_hud.is_gamepad_mode() != eff_gp))
            {
                let prev = rt.last_nav_hud_gamepad_mode.replace(eff_gp);
                if emit_ui {
                    state.set_game_gamepad_hud(eff_gp);
                }
                rt.last_hud_sig = None;
                if prev != Some(eff_gp) && (prev.is_some() || eff_gp) {
                    let layout_lbl = if eff_gp { "gamepad" } else { "desktop" };
                    tracing::info!("[HUD] Effective CV HUD layout: {layout_lbl}");
                    state.record_diag_event("hud_layout", layout_lbl);
                }
            }
            if let Some(ref pose) = tick_out.pose {
                if pose.hdr_clipped {
                    rt.hdr_clip_streak += 1;
                    if rt.hdr_clip_streak >= HDR_CLIP_STREAK_WARN && !rt.hdr_warned {
                        rt.hdr_warned = true;
                        tracing::warn!("[HDR] {}", t("hdr.warning.short", &[]));
                        if emit_ui {
                            state.hud_toast.show_toast(
                                &t("hdr.warning.title", &[]),
                                &t("hdr.warning.short", &[]),
                                ToastKind::Warning,
                                5500,
                                Some(game_rect),
                            );
                        }
                    }
                } else {
                    rt.hdr_clip_streak = 0;
                }

                let pose_valid = pose.state == TrackerState::Tracking
                    && pose.map_id.is_some()
                    && pose.lat.is_some()
                    && pose.lng.is_some();
                let should_bc_pos = pose.should_broadcast_web;
                let allow_heading_only = pose.stationary
                    && matches!(
                        pose.match_method.as_str(),
                        "stationary_skip" | "heading_fast"
                    );

                if pose_valid && (should_bc_pos || allow_heading_only) {
                    let prev_last = if !should_bc_pos && allow_heading_only {
                        state
                            .game_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .last_pos
                            .clone()
                    } else {
                        None
                    };

                    let heading_val = pose.body_heading.or(pose.view_heading);
                    let cam_val = pose.camera_heading.or(pose.view_heading);

                    let (eff_mid, eff_lat, eff_lng, eff_wx, eff_wy, eff_ug, eff_fid, eff_fname) =
                        if !should_bc_pos
                            && allow_heading_only
                            && let Some(ref pl) = prev_last
                            && let (Some(plat), Some(plng)) =
                                (json_f64(pl.get("lat")), json_f64(pl.get("lng")))
                        {
                            (
                                json_i64(pl.get("map_id"))
                                    .map(|i| i as i32)
                                    .unwrap_or_else(|| pose.map_id.unwrap_or(2)),
                                plat,
                                plng,
                                json_f64(pl.get("world_x")).unwrap_or(plng),
                                json_f64(pl.get("world_y")).unwrap_or(plat),
                                json_truthy(pl.get("is_underground"), pose.is_underground),
                                pl.get("floor_id")
                                    .and_then(|v| json_i64(Some(v)))
                                    .map(|i| i as i32)
                                    .or(pose.floor_id),
                                pl.get("floor_name")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| pose.floor_name.clone()),
                            )
                        } else {
                            let mid = pose.map_id.unwrap_or(2);
                            let lat = pose.lat.unwrap_or(0.0);
                            let lng = pose.lng.unwrap_or(0.0);
                            (
                                mid,
                                lat,
                                lng,
                                pose.world_x.unwrap_or(lng),
                                pose.world_y.unwrap_or(lat),
                                pose.is_underground,
                                pose.floor_id,
                                pose.floor_name.clone(),
                            )
                        };

                    let lang = get_language();
                    let (eff_area_id, raw_area_name) = if !should_bc_pos
                        && allow_heading_only
                        && let Some(ref pl) = prev_last
                        && let Some(aid) = json_i64(pl.get("area_id")).map(|i| i as i32)
                    {
                        let aname = pl
                            .get("area_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                DEFAULT_AREA_NAMES
                                    .iter()
                                    .find(|&&(id, _)| id == aid)
                                    .map(|&(_, n)| n.to_owned())
                            });
                        (Some(aid), aname)
                    } else {
                        let assets = state.live_assets();
                        resolve_minimap_area(
                            &assets.maps_db,
                            assets.locator.as_deref(),
                            eff_mid,
                            eff_wx,
                            eff_wy,
                        )
                    };
                    let eff_area_name = state.localize_area(
                        eff_mid,
                        eff_area_id,
                        raw_area_name.as_deref(),
                        &lang,
                    );
                    let eff_fname = if eff_ug && eff_fid.is_some_and(|f| f > 0) {
                        state
                            .localize_floor(eff_mid, eff_fid, &eff_fname, None, true, &lang)
                            .short
                    } else {
                        eff_fname
                    };
                    let eff_group_id = if eff_ug {
                        let maps_db = state.maps_db();
                        eff_fid
                            .and_then(|fid| maps_db.resolve_floor_group_id(eff_mid, fid))
                            .or_else(|| {
                                if !should_bc_pos && allow_heading_only {
                                    prev_last
                                        .as_ref()
                                        .and_then(|pl| json_i64(pl.get("group_id")))
                                        .map(|i| i as i32)
                                } else {
                                    None
                                }
                            })
                    } else {
                        None
                    };

                    let pos_info = json!({
                        "map_id": eff_mid,
                        "area_id": eff_area_id,
                        "area_name": eff_area_name,
                        "lat": eff_lat,
                        "lng": eff_lng,
                        "world_x": eff_wx,
                        "world_y": eff_wy,
                        "heading": heading_val,
                        "camera_heading": cam_val,
                        "view_heading": pose.view_heading,
                        "is_underground": eff_ug,
                        "group_id": eff_group_id,
                        "floor_id": eff_fid,
                        "floor_name": eff_fname,
                    });
                    {
                        let mut gs = state.game_state.lock().unwrap_or_else(|e| e.into_inner());
                        gs.last_pos = Some(pos_info);
                        gs.last_pos_at = Some(Instant::now());
                    }

                    if state.has_active_route_doc() {
                        if rt
                            .last_respawn_check_ts
                            .is_none_or(|t0| (tick_out.tick_ts - t0) >= RESPAWN_CHECK_S)
                        {
                            rt.last_respawn_check_ts = Some(tick_out.tick_ts);
                            state.restart_respawned_route_in_game();
                        }
                        let floor_id_str = eff_fid.map(|f| f.to_string());
                        let adv = {
                            let mut nav = state
                                .nav_controller
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            nav.advance_route_on_position_on_floor(
                                eff_mid,
                                eff_lat,
                                eff_lng,
                                floor_id_str.as_deref(),
                            )
                        };
                        if let Some(ev) = adv {
                            let is_collectible_pass =
                                ev.passed_kind == Some(gh_core::route_doc::RouteStopKind::Collectible);
                            let section_pushed = if is_collectible_pass {
                                let pushed = state.maybe_notify_route_section_completion();
                                state.audio.play_cue(AudioCue::Nav, "info", false);
                                pushed
                            } else {
                                false
                            };
                            state.persist_active_route_state();
                            if emit_ui && !section_pushed {
                                state.push_route_state_update();
                            }
                        }
                    }

                    let now_ts = tick_out.tick_ts;
                    let space_changed = rt.last_mm_bcast_state.as_ref().is_some_and(|prev| {
                        prev.map_id != eff_mid
                            || prev.area_id != eff_area_id
                            || prev.is_underground != eff_ug
                            || prev.floor_id != eff_fid
                    });
                    let web_tab_visible = !emit_ui
                        || !state.server.has_active_client(5.0)
                        || !state.server.has_reported_tab_visibility()
                        || state.server.any_map_tab_visible();
                    let visibility_woke = web_tab_visible && !rt.last_web_tab_visible;
                    rt.last_web_tab_visible = web_tab_visible;
                    let (min_interval_s, min_move_world, min_angle_deg) =
                        minimap_bcast_thresholds(!web_tab_visible);
                    let rate_ok = if should_bc_pos {
                        space_changed
                            || visibility_woke
                            || rt
                                .last_mm_pos_bcast_ts
                                .is_none_or(|t0| (now_ts - t0) >= min_interval_s)
                    } else {
                        web_tab_visible
                            && rt
                                .last_mm_bcast_ts
                                .is_none_or(|t0| (now_ts - t0) >= min_interval_s)
                    };
                    if rate_ok {
                        let should_send = if visibility_woke {
                            true
                        } else if !should_bc_pos && allow_heading_only {
                            rt.last_mm_bcast_state.as_ref().is_some_and(|prev| {
                                angle_diff_deg(heading_val, prev.heading) >= min_angle_deg
                                    || angle_diff_deg(cam_val, prev.camera_heading) >= min_angle_deg
                            })
                        } else if let Some(ref prev) = rt.last_mm_bcast_state {
                            space_changed
                                || (eff_lat - prev.lat).hypot(eff_lng - prev.lng) >= min_move_world
                                || angle_diff_deg(heading_val, prev.heading) >= min_angle_deg
                                || angle_diff_deg(cam_val, prev.camera_heading) >= min_angle_deg
                        } else {
                            true
                        };

                        if should_send {
                            rt.last_mm_bcast_ts = Some(now_ts);
                            if should_bc_pos {
                                rt.last_mm_pos_bcast_ts = Some(now_ts);
                            }
                            rt.last_mm_bcast_state = Some(MmBcastState {
                                map_id: eff_mid,
                                area_id: eff_area_id,
                                lat: eff_lat,
                                lng: eff_lng,
                                heading: heading_val,
                                camera_heading: cam_val,
                                is_underground: eff_ug,
                                floor_id: eff_fid,
                            });
                            summary.broadcast_minimap_pos = true;
                            // Live positions only move the marker on the map the page already shows.
                            // Teleporting to another map needs the sync an opened M-Map would send.
                            if should_bc_pos {
                                let left_web_map = rt.web_map_id.is_some_and(|m| m != eff_mid);
                                rt.web_map_id = Some(eff_mid);
                                if left_web_map && cfg_snap.auto_sync_m {
                                    let payload = web_sync_payload(
                                        state,
                                        &lang,
                                        &WebPlace {
                                            map_id: eff_mid,
                                            area_id: eff_area_id,
                                            area_name: raw_area_name.clone(),
                                            x: eff_wx,
                                            y: eff_wy,
                                            heading: heading_val.unwrap_or(0.0),
                                            floor: eff_ug.then(|| (eff_fid, eff_group_id, eff_fname.clone())),
                                        },
                                    );
                                    if emit_ui {
                                        let seq = state.server.broadcast(payload.clone(), false, false);
                                        state.record_engine_sync_chime(seq);
                                    }
                                    tracing::info!("[Web] Following the player to map {eff_mid}");
                                    summary.web_follow_payload = Some(payload);
                                }
                            }
                            if emit_ui {
                                let conf_r = (pose.confidence * 1000.0).round() / 1000.0;
                                let eff_map_name = HoYoLABLabelCatalog::get_map_name(
                                    eff_mid,
                                    Some(&lang),
                                    state.maps_db().map_name(eff_mid).unwrap_or(""),
                                );
                                state.server.broadcast_ephemeral(json!({
                                    "type": "MINIMAP_POSITION",
                                    "source": "minimap",
                                    "has_world_coords": true,
                                    "map_id": eff_mid,
                                    "map_name": eff_map_name,
                                    "area_id": eff_area_id,
                                    "area_name": eff_area_name,
                                    "world_x": eff_wx,
                                    "world_y": eff_wy,
                                    "lat": eff_lat,
                                    "lng": eff_lng,
                                    "heading": heading_val,
                                    "camera_heading": cam_val,
                                    "body_heading": pose.body_heading,
                                    "view_heading": pose.view_heading,
                                    "minimap_mode": pose.minimap_mode.as_str(),
                                    "zoom_regime": pose.zoom_regime.as_str(),
                                    "is_underground": eff_ug,
                                    "group_id": eff_group_id,
                                    "floor_id": eff_fid,
                                    "floor_short": eff_fname,
                                    "floor_name": eff_fname,
                                    "confidence": conf_r,
                                    "hdr_clipped": pose.hdr_clipped,
                                    "state": pose.state.as_str(),
                                }));
                            }
                        }
                    }

                    if emit_ui {
                        state.push_lan_snapshot(false);
                    }
                }

                // Navigation target resolution (always active for Web Map / Radar / LAN / Alt+F)
                // + Mini-HUD & Native Floating Live Radar Map update
                let radar_active = state.is_radar_active();
                if matches!(
                    pose.match_method.as_str(),
                    "gate_rejected" | "gate_hold" | "paimon_pause" | "loading_pause" | "paused"
                ) {
                    if !cfg_snap.nav_hud_enabled {
                        rt.hide_nav_hud(state, emit_ui);
                    }
                    rt.gate_reject_streak += 1;
                    if (cfg_snap.auto_sync_m || state.world_map.is_open())
                        && matches!(pose.match_method.as_str(), "paimon_pause" | "loading_pause")
                    {
                        summary.web_ahead_payload = send_web_ahead(
                            state,
                            rt,
                            tick_out.tick_ts,
                            emit_ui,
                            cfg_snap.auto_sync_m,
                        );
                    }
                    if rt.gate_reject_streak >= 3 {
                        rt.hide_nav_hud(state, emit_ui);
                        if emit_ui {
                            state.hide_radar();
                        }
                    } else if emit_ui && radar_active {
                        // Keep the Radar lease alive during the 1-2 tick transient grace window
                        // across all pause/gate methods so slow/busy ticks (>200 ms) do not
                        // expire RADAR_LEASE_MS (400 ms) and flicker Radar before
                        // `gate_reject_streak >= 3` hides Mini-HUD and Radar together.
                        state.renew_radar_lease();
                    }
                } else {
                    rt.gate_reject_streak = 0;
                    let fallback_pos = if pose.lat.is_none() {
                        state
                            .game_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .last_pos
                            .clone()
                    } else {
                        None
                    };
                    let use_fallback = pose.lat.is_none()
                        && fallback_pos
                            .as_ref()
                            .and_then(|v| json_f64(v.get("lat")))
                            .is_some();

                    let eff_map_id = pose
                        .map_id
                        .or_else(|| {
                            fallback_pos
                                .as_ref()
                                .and_then(|v| json_i64(v.get("map_id")))
                                .map(|i| i as i32)
                        })
                        .unwrap_or(2);
                    let eff_lat = pose
                        .lat
                        .or_else(|| fallback_pos.as_ref().and_then(|v| json_f64(v.get("lat"))))
                        .unwrap_or(0.0);
                    let eff_lng = pose
                        .lng
                        .or_else(|| fallback_pos.as_ref().and_then(|v| json_f64(v.get("lng"))))
                        .unwrap_or(0.0);
                    let eff_heading = pose.view_heading.or(pose.camera_heading);
                    let eff_is_ug = if use_fallback {
                        fallback_pos
                            .as_ref()
                            .map(|v| json_truthy(v.get("is_underground"), pose.is_underground))
                            .unwrap_or(pose.is_underground)
                    } else {
                        pose.is_underground
                    };
                    let eff_floor_id = if use_fallback {
                        fallback_pos
                            .as_ref()
                            .and_then(|v| json_i64(v.get("floor_id")))
                            .map(|i| i as i32)
                            .or(pose.floor_id)
                    } else {
                        pose.floor_id
                    };
                    let mut eff_floor_name = if use_fallback {
                        fallback_pos
                            .as_ref()
                            .and_then(|v| v.get("floor_name").and_then(Value::as_str))
                            .unwrap_or(&pose.floor_name)
                            .trim()
                            .to_owned()
                    } else {
                        pose.floor_name.trim().to_owned()
                    };
                    if eff_is_ug
                        && (eff_floor_name.is_empty()
                            || eff_floor_name.eq_ignore_ascii_case("G")
                            || eff_floor_name.chars().all(|c| c.is_ascii_digit()))
                        && let Some(fid) = eff_floor_id
                        && let Some(ref loc) = state.locator()
                    {
                        let resolved_lbl = loc.resolve_floor_label(eff_map_id, fid);
                        if !resolved_lbl.is_empty() {
                            eff_floor_name = resolved_lbl;
                        }
                    }

                    let cur_lang = get_language();
                    state.refresh_local_pins_if_needed(eff_map_id, eff_lat, eff_lng);
                    if eff_is_ug && eff_floor_id.is_some_and(|f| f > 0) {
                        eff_floor_name = state
                            .localize_floor(
                                eff_map_id,
                                eff_floor_id,
                                &eff_floor_name,
                                None,
                                true,
                                &cur_lang,
                            )
                            .short;
                    }

                    let fid_str = eff_floor_id.map(|f| f.to_string());
                    let mut guidance = {
                        let mut nav = state
                            .nav_controller
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        nav.compute_guidance(
                            eff_lat,
                            eff_lng,
                            eff_heading,
                            eff_map_id,
                            fid_str.as_deref(),
                            eff_is_ug,
                            pose.state.as_str(),
                            &eff_floor_name,
                        )
                    };
                    if guidance.target_is_underground
                        && let Some(fid) = guidance
                            .target_floor_id
                            .as_deref()
                            .and_then(|s| s.trim().parse::<i32>().ok())
                            .filter(|&f| f > 0)
                    {
                        let tmap_id = guidance
                            .target
                            .as_ref()
                            .map(|t| t.map_id)
                            .unwrap_or(eff_map_id);
                        guidance.target_floor_name = state
                            .localize_floor(
                                tmap_id,
                                Some(fid),
                                &guidance.target_floor_name,
                                None,
                                true,
                                &cur_lang,
                            )
                            .short;
                    }
                    summary.nav_state = Some(guidance.state.as_str().to_owned());

                    {
                        let diag = NavDiagSnapshot {
                            state: guidance.state,
                            target_pin: guidance.target.clone(),
                            distance_m: guidance.distance_m,
                            bearing_deg: guidance.bearing_deg,
                            delta_deg: guidance.delta_deg,
                            route_mode: guidance.route_mode,
                            floor_mismatch: guidance.floor_mismatch,
                            remaining_count: guidance.remaining_count,
                            player_lat: eff_lat,
                            player_lng: eff_lng,
                            player_map_id: eff_map_id,
                            player_floor_id: eff_floor_id,
                            player_floor_name: eff_floor_name.clone(),
                            player_is_underground: eff_is_ug,
                            view_heading: pose.view_heading,
                            camera_heading: pose.camera_heading,
                            body_heading: pose.body_heading,
                            used_heading: eff_heading,
                            hud_visible: rt.nav_hud_visible,
                            lang: cur_lang.clone(),
                        };
                        *state
                            .nav_diag_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(diag);
                    }

                    let cur_target_id = guidance.target.as_ref().map(|t| t.id.clone());
                    if cur_target_id != rt.last_nav_target_id {
                        rt.last_nav_target_id = cur_target_id.clone();
                        if emit_ui {
                            state.broadcast_active_target_state(false);
                            state.push_lan_snapshot(false);
                            if state.world_map.is_open() {
                                state.refresh_world_map_if_open();
                            }
                        }
                    }

                    if cfg_snap.nav_hud_enabled && state.nav_hud.is_user_enabled() {
                        if cur_target_id != rt.last_guide_target_id {
                            rt.last_guide_target_id = cur_target_id;
                            if emit_ui {
                                state.ensure_guide(guidance.target.as_ref());
                            }
                        }

                        if emit_ui {
                            if guidance.state == NavState::Idle
                                && guidance.target.is_none()
                                && !guidance.is_route_mode
                            {
                                let idle_hint = if !state.server.has_active_client(5.0)
                                    && !(state.pin_source_mode() == "no_browser_local"
                                        && state.local_catalog.get_loaded_index(eff_map_id).is_some())
                                {
                                    t_lang("hud.idle.connect_map", Some(&cur_lang), &[])
                                } else {
                                    t_lang("hud.idle.enable_filters", Some(&cur_lang), &[])
                                };
                                guidance.delta_deg = None;
                                guidance.route_target_name = idle_hint;
                            }

                            let (sync_label, guide_label, _, _) = state.cached_nav_hud_labels();
                            update_nav_hud_if_changed(
                                state,
                                &mut rt.nav_hud_visible,
                                &mut rt.last_hud_sig,
                                &mut rt.last_work_area,
                                guidance,
                                game_rect,
                                &cfg_snap.nav_hud_position,
                                cur_lang,
                                sync_label,
                                guide_label,
                            );
                        }
                    } else {
                        rt.hide_nav_hud(state, emit_ui);
                    }

                    if emit_ui && radar_active && (pose.lat.is_some() || use_fallback) {
                        state.push_radar_frame(
                            game_rect,
                            eff_map_id,
                            eff_lng,
                            eff_lat,
                            pose.body_heading.or(eff_heading),
                            pose.camera_heading.or(eff_heading),
                            eff_is_ug,
                            eff_floor_id,
                            eff_floor_name.clone(),
                            cfg_snap.nav_hud_capture_visible && !ctx.session_rec_active,
                        );
                    }
                    if emit_ui
                        && (pose.lat.is_some() || use_fallback)
                        && (state.world_map.is_visible_on_screen()
                            || (state.world_map.is_open()
                                && state
                                    .world_map
                                    .is_teleport_jump(eff_map_id, eff_lng, eff_lat)))
                    {
                        state.push_world_map_player(
                            eff_map_id,
                            eff_lng,
                            eff_lat,
                            pose.body_heading.or(eff_heading),
                            pose.camera_heading.or(eff_heading),
                            eff_is_ug,
                            eff_floor_id,
                            eff_floor_name,
                        );
                    }
                }
            } else {
                rt.hide_nav_hud(state, emit_ui);
                if emit_ui {
                    state.hide_radar();
                }
            }
        }
        TickMode::IdleClosed => {
            rt.reset_mmap_overlay_state();
            on_hide_mmap_overlay();
            if emit_ui {
                state.hide_radar();
            }
            if state.has_active_route_doc() {
                let guidance = {
                    let mut nav = state
                        .nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    nav.compute_guidance(0.0, 0.0, None, 2, None, false, "UNLOCALIZED", "")
                };
                summary.nav_state = Some(guidance.state.as_str().to_owned());
                let cur_target_id = guidance.target.as_ref().map(|t| t.id.clone());
                if cur_target_id != rt.last_nav_target_id {
                    rt.last_nav_target_id = cur_target_id.clone();
                    if emit_ui {
                        state.broadcast_active_target_state(false);
                        state.push_lan_snapshot(false);
                        if state.world_map.is_open() {
                            state.refresh_world_map_if_open();
                        }
                    }
                }
                if cfg_snap.nav_hud_enabled && state.nav_hud.is_user_enabled() {
                    if cur_target_id != rt.last_guide_target_id {
                        rt.last_guide_target_id = cur_target_id;
                        if emit_ui {
                            state.ensure_guide(guidance.target.as_ref());
                        }
                    }
                    if emit_ui {
                        let cur_lang = get_language();
                        let (sync_label, guide_label, _, _) = state.cached_nav_hud_labels();
                        update_nav_hud_if_changed(
                            state,
                            &mut rt.nav_hud_visible,
                            &mut rt.last_hud_sig,
                            &mut rt.last_work_area,
                            guidance,
                            game_rect,
                            &cfg_snap.nav_hud_position,
                            cur_lang,
                            sync_label,
                            guide_label,
                        );
                    }
                } else {
                    rt.hide_nav_hud(state, emit_ui);
                }
            } else {
                rt.hide_nav_hud(state, emit_ui);
            }
        }
    }

    summary.gate_reject_streak = rt.gate_reject_streak;
    summary.hdr_clip_streak = rt.hdr_clip_streak;
    drop(tick_out.session_frame);
    if let Some(slot) = recycle_mmap_dst
        && let Some(frame_arc) = tick_out.full_frame.take()
        && let Ok(buf) = Arc::try_unwrap(frame_arc)
    {
        *slot = Some(buf);
    }
    summary
}

fn unfocused_overlay_keep_flags(
    game_visible: bool,
    nav_hud_enabled: bool,
    nav_hud_user_enabled: bool,
    minimap_active: bool,
    has_active_route: bool,
    nav_hud_shown: bool,
    radar_active: bool,
) -> (bool, bool) {
    if !game_visible {
        return (false, false);
    }
    let keep_nav_hud = nav_hud_shown
        && nav_hud_enabled
        && nav_hud_user_enabled
        && (minimap_active || has_active_route);
    let keep_radar = radar_active && minimap_active;
    (keep_nav_hud, keep_radar)
}

fn sync_unfocused_overlays(
    rt: &mut LoopRuntimeState,
    state: &AppState,
    keep_nav_hud: bool,
    keep_radar: bool,
) {
    if !keep_nav_hud {
        rt.hide_nav_hud(state, true);
    }
    if keep_radar {
        state.renew_radar_lease();
    } else {
        state.hide_radar();
    }
}

/// Evaluates passive combat dimming for Mini-HUD and Live Radar, posting updates only on state
/// transitions (`false <-> true`).
pub(crate) fn update_combat_auto_fade(
    rt: &mut LoopRuntimeState,
    state: &AppState,
    enabled: bool,
    game_foreground: bool,
    now_s: f64,
    sample: gh_hud::CombatInputSample,
) -> bool {
    let want_faded = if enabled && game_foreground {
        rt.combat_detector.step(now_s, sample)
    } else {
        rt.combat_detector.reset();
        false
    };
    if want_faded != rt.last_combat_faded {
        rt.last_combat_faded = want_faded;
        state.set_overlays_combat_faded(want_faded);
    }
    want_faded
}

async fn sleep_or_shutdown(dur: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    if dur.is_zero() {
        tokio::task::yield_now().await;
        return *shutdown_rx.borrow();
    }
    tokio::select! {
        _ = tokio::time::sleep(dur) => *shutdown_rx.borrow(),
        _ = shutdown_rx.changed() => *shutdown_rx.borrow(),
    }
}

#[allow(clippy::too_many_arguments)]
fn update_nav_hud_if_changed(
    state: &AppState,
    nav_hud_visible: &mut bool,
    last_hud_sig: &mut Option<HudSig>,
    last_work_area: &mut Option<CachedWorkArea>,
    guidance: gh_core::nav_controller::NavGuidance,
    game_rect: RectI32,
    position: &str,
    cur_lang: String,
    sync_label: String,
    guide_label: String,
) {
    if *nav_hud_visible
        && state.nav_hud.want_visible()
        && last_hud_sig.as_ref().is_some_and(|prev| {
            prev.matches(
                &guidance,
                game_rect,
                position,
                &cur_lang,
                &sync_label,
                &guide_label,
            )
        })
    {
        return;
    }

    let sig = HudSig {
        state: guidance.state,
        target_id: guidance.target.as_ref().map(|t| t.id.clone()),
        dist_key: Some(hud_dist_key(guidance.distance_m)),
        delta_key: hud_delta_key(guidance.distance_m, guidance.delta_deg),
        floor_mismatch: guidance.floor_mismatch,
        route_target_name: guidance.route_target_name.clone(),
        route_step: guidance.route_step,
        route_total: guidance.route_total,
        route_target_map_id: guidance.route_target_map_id,
        route_section_label: guidance.route_section_label.clone(),
        route_stop_kind: guidance.route_stop_kind.clone(),
        remaining_count: guidance.remaining_count,
        show_spot_card: guidance.show_spot_card,
        rect: (game_rect.x, game_rect.y, game_rect.width, game_rect.height),
        position: position.to_owned(),
        lang: cur_lang.clone(),
        sync_label: sync_label.clone(),
        guide_label: guide_label.clone(),
        desc: guidance
            .target
            .as_ref()
            .map(|t| t.description.clone())
            .unwrap_or_default(),
        image_url: guidance
            .target
            .as_ref()
            .map(|t| t.image_url.clone())
            .unwrap_or_default(),
    };

    let wa = match *last_work_area {
        Some((cached_rect, cached_wa)) if cached_rect == game_rect => cached_wa,
        _ => {
            let fresh = query_monitor_work_area(
                game_rect.x + game_rect.width / 2,
                game_rect.y + game_rect.height / 2,
            );
            *last_work_area = Some((game_rect, fresh));
            fresh
        }
    };
    if state.nav_hud.update(
        guidance,
        Some(game_rect),
        Some(wa),
        None,
        Some(position),
        Some(&cur_lang),
        Some(&sync_label),
        0.0,
        None,
        Some(&guide_label),
    ) {
        *nav_hud_visible = true;
        *last_hud_sig = Some(sig);
    } else {
        *nav_hud_visible = false;
        *last_hud_sig = None;
    }
    // Keep hidden Escape edit-cancel hotkey disarmed once 120s edit auto-timeout expires.
    state.sync_edit_mode_escape_hotkey();
}

enum TrackCmd {
    Tick {
        state: Arc<AppState>,
        params: TickParams,
        recycled_mmap: Option<FrameBuf>,
        /// Tick result and the part of it spent waiting for captures (ms).
        reply: tokio::sync::oneshot::Sender<(TickOutput, f64)>,
    },
    LocatePlayer {
        locator: Arc<gh_cv::locator::MapLocator>,
        frame: Arc<FrameBuf>,
        slider: Option<gh_cv::zoom_slider::ZoomSliderResult>,
        reply: tokio::sync::oneshot::Sender<Option<LocateResult>>,
    },
    ReleaseScratch,
}

struct TrackingWorker {
    tx: Option<std::sync::mpsc::SyncSender<TrackCmd>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TrackingWorker {
    fn spawn() -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<TrackCmd>(2);
        let handle = std::thread::Builder::new()
            .name("gh-track-worker".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                let mut scratch = TickCaptureScratch::default();
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        TrackCmd::Tick {
                            state,
                            params,
                            recycled_mmap,
                            reply,
                        } => {
                            let out = run_tick_worker_with_scratch(
                                &state,
                                params,
                                &mut scratch,
                                recycled_mmap,
                            );
                            let _ = reply.send((out, scratch.capture_ms));
                        }
                        TrackCmd::LocatePlayer {
                            locator,
                            frame,
                            slider,
                            reply,
                        } => {
                            let res = locator.locate_player_frame(
                                frame.as_view(),
                                false,
                                slider.as_ref(),
                            );
                            gh_cv::locator::release_thread_scratch();
                            let _ = reply.send(res);
                        }
                        TrackCmd::ReleaseScratch => {
                            scratch.clear();
                            gh_cv::locator::release_thread_scratch();
                        }
                    }
                }
                scratch.clear();
                gh_cv::locator::release_thread_scratch();
            })
            .ok()?;
        Some(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    async fn run_tick(
        &self,
        state: Arc<AppState>,
        params: TickParams,
        recycled_mmap: Option<FrameBuf>,
    ) -> Option<(TickOutput, f64)> {
        let tx = self.tx.as_ref()?;
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(TrackCmd::Tick {
                state,
                params,
                recycled_mmap,
                reply: reply_tx,
            })
            .is_err()
        {
            return None;
        }
        reply_rx.await.ok()
    }

    async fn locate_player(
        &self,
        locator: Arc<gh_cv::locator::MapLocator>,
        frame: Arc<FrameBuf>,
        slider: Option<gh_cv::zoom_slider::ZoomSliderResult>,
    ) -> Option<LocateResult> {
        let tx = self.tx.as_ref()?;
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(TrackCmd::LocatePlayer {
                locator,
                frame,
                slider,
                reply: reply_tx,
            })
            .is_err()
        {
            return None;
        }
        reply_rx.await.ok().flatten()
    }

    fn release_scratch(&self) {
        if let Some(ref tx) = self.tx {
            let _ = tx.try_send(TrackCmd::ReleaseScratch);
        }
    }
}

impl Drop for TrackingWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub async fn run_tracking_loop(state: Arc<AppState>, mut shutdown_rx: watch::Receiver<bool>) {
    tracing::info!(
        "Tracking loop running (v5.4 Hybrid Minimap + 3-Anchor Map M FSM). Waiting for Genshin Impact window..."
    );
    state.sync_tracker_ug_route_hints();

    let worker = TrackingWorker::spawn();
    let mut hires_timer = HighResTimer::new();
    let mut window_attached = false;
    let mut was_game_fg = false;
    let mut was_paused_or_cutscene = false;
    let mut paused_minimap_streak: usize = 0;
    let mut heading_idle_streak: usize = 0;
    let mut last_heading_sample: (Option<f64>, Option<f64>) = (None, None);
    let mut lost_since: Option<Instant> = None;
    let mut last_res: Option<(i32, i32)> = None;
    let mut uipi_checked_hwnd: Option<isize> = None;
    let mut last_full_step_mono: Option<Instant> = None;
    let mut step_pacer = AdaptiveStepPacer::default();
    let mut capture_pacer = CapturePacer::default();
    let mut cached_win_info: Option<(isize, i32, i32, i32, i32)> = None;
    let mut cached_win_mono: Option<Instant> = None;
    let mut in_standby = false;
    let mut idle_capture_since: Option<Instant> = None;
    let mut captures_released_idle = false;
    let mut mmap_closed_since: Option<Instant> = None;
    let mut mmap_idle_released = false;
    let mut last_client_live_for_wm = state.server.has_active_client(10.0);
    let mut last_client_live_check = Instant::now();
    let mut recycled_mmap: Option<FrameBuf> = None;
    let mmap_overlay_dirty = std::sync::atomic::AtomicBool::new(false);
    let mut cached_cfg: (u64, AppConfig) = (
        state.config_gen.load(Ordering::Acquire),
        state.config.read().expect("config lock poisoned").clone(),
    );
    let mut rt = LoopRuntimeState::new();

    let mut rate_win_start: Option<Instant> = None;
    let mut rate_minimap_full: usize = 0;
    let mut rate_minimap_fast: usize = 0;
    let mut rate_work_ms: Vec<f64> = Vec::new();
    let mut rate_cap_ms: Vec<f64> = Vec::new();

    let reset_rate_window = |start: &mut Option<Instant>,
                             full: &mut usize,
                             fast: &mut usize,
                             work: &mut Vec<f64>,
                             cap: &mut Vec<f64>| {
        *start = None;
        *full = 0;
        *fast = 0;
        work.clear();
        cap.clear();
    };

    let mut hide_mmap_overlay = || {
        if !mmap_overlay_dirty.load(Ordering::Relaxed) {
            return;
        }
        mmap_overlay_dirty.store(false, Ordering::Relaxed);
        state.mmap_overlay.hide();
        state.mmap_overlay.set_capture_visible(false);
        state.capturer.release_window_capture();
        if let Some(engine) = state.mmap_view.as_ref() {
            engine.reset();
            engine.sync_epoch_at_least(state.mmap_overlay.active_generation());
        }
        if let Some(ref w) = worker {
            w.release_scratch();
        }
    };

    while state.server.is_running() && !*shutdown_rx.borrow() {
        if last_client_live_check.elapsed() >= Duration::from_secs(1) {
            last_client_live_check = Instant::now();
            let now_live = state.server.has_active_map_client(10.0);
            if now_live != last_client_live_for_wm {
                last_client_live_for_wm = now_live;
                state.refresh_tray_state();
                if !now_live {
                    let prov = state.server.active_provider();
                    state.on_active_owner_changed(None, &prov);
                } else {
                    state.refresh_world_map_if_open();
                }
            }
        }
        if !state.engine_active.load(Ordering::Acquire) {
            if !in_standby {
                if window_attached {
                    window_attached = false;
                    last_res = None;
                }
                state
                    .state_machine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reset();
                rt.reset_bcast_and_verify();
                paused_minimap_streak = 0;
                heading_idle_streak = 0;
                last_heading_sample = (None, None);
                step_pacer.reset();
                capture_pacer.reset();
                uipi_checked_hwnd = None;
                state.pause_minimap_tracker("standby");
                state.hotkey_mgr.set_chat_ui_open(false);
                state.trim_minimap_ug_overlay_cache(0);
                rt.hide_nav_hud(&state, true);
                state.hide_radar();
                rt.reset_mmap_overlay_state();
                hide_mmap_overlay();
                if let Some(engine) = state.mmap_view.as_ref() {
                    engine.release_idle_resources();
                }
                if let Some(ref w) = worker {
                    w.release_scratch();
                }
                mmap_closed_since = None;
                mmap_idle_released = true;
                if !captures_released_idle {
                    state.capturer.release_idle_captures();
                    recycled_mmap = None;
                    captures_released_idle = true;
                }
                idle_capture_since = None;
                hires_timer.set(false);
                reset_rate_window(
                    &mut rate_win_start,
                    &mut rate_minimap_full,
                    &mut rate_minimap_fast,
                    &mut rate_work_ms,
                    &mut rate_cap_ms,
                );
                in_standby = true;
            }
            let notified = state.engine_wake.notified();
            tokio::pin!(notified);
            if state.engine_active.load(Ordering::Acquire) {
                in_standby = false;
                continue;
            }
            tokio::select! {
                _ = &mut notified => {
                    in_standby = false;
                    continue;
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
            }
        }
        in_standby = false;

        let tick_start = Instant::now();
        let win_info = if let (Some(cached), Some(ts)) = (cached_win_info, cached_win_mono)
            && tick_start.duration_since(ts).as_secs_f64() < WINDOW_LOOKUP_CACHE_S
        {
            Some(cached)
        } else {
            let found = WindowFinder::get_game_window(&WINDOW_TITLES, false);
            cached_win_info = found;
            cached_win_mono = Some(tick_start);
            found
        };

        let Some((hwnd, left, top, width, height)) = win_info else {
            if window_attached {
                tracing::warn!("Genshin Impact window lost. Waiting for window...");
                window_attached = false;
                was_game_fg = false;
                was_paused_or_cutscene = false;
                state.suppress_ctx.set_game_hwnd(None);
                {
                    let mut gs = state.game_state.lock().unwrap_or_else(|e| e.into_inner());
                    gs.hwnd = None;
                    gs.rect = None;
                    gs.uipi_status = None;
                }
                last_res = None;
                uipi_checked_hwnd = None;
                if let Some(tray) = state
                    .tray
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    tray.set_uipi_warning(false);
                }
            }
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            rt.reset_bcast_and_verify();
            paused_minimap_streak = 0;
            heading_idle_streak = 0;
            last_heading_sample = (None, None);
            step_pacer.reset();
            capture_pacer.reset();
            state.pause_minimap_tracker("window_lost");
            state.hotkey_mgr.set_chat_ui_open(false);
            update_combat_auto_fade(
                &mut rt,
                &state,
                false,
                false,
                0.0,
                gh_hud::CombatInputSample::default(),
            );
            rt.hide_nav_hud(&state, true);
            state.hide_radar();
            state.hide_video_overlay();
            // Game closed (e.g. Alt+F4 with M-Map open): the M-Map overlay windows are
            // independent topmost windows and would otherwise linger over the desktop.
            hide_mmap_overlay();
            if let Some(engine) = state.mmap_view.as_ref() {
                engine.release_idle_resources();
            }
            if let Some(ref w) = worker {
                w.release_scratch();
            }
            mmap_closed_since = None;
            mmap_idle_released = true;
            if !captures_released_idle {
                state.capturer.release_idle_captures();
                recycled_mmap = None;
                captures_released_idle = true;
            }
            idle_capture_since = None;
            hires_timer.set(false);
            reset_rate_window(
                &mut rate_win_start,
                &mut rate_minimap_full,
                &mut rate_minimap_fast,
                &mut rate_work_ms,
                &mut rate_cap_ms,
            );
            if sleep_or_shutdown(Duration::from_millis(800), &mut shutdown_rx).await {
                break;
            }
            continue;
        };

        let game_rect = RectI32 {
            x: left,
            y: top,
            width,
            height,
        };
        {
            let mut gs = state.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.hwnd = Some(hwnd);
            gs.rect = Some(game_rect);
        }
        state.suppress_ctx.set_game_hwnd(Some(hwnd));
        state.suppress_ctx.set_nav_hud_hwnd(state.nav_hud.hwnd());
        if !cfg!(test) && gh_win32::virtual_desktop::active().is_none() {
            state.maybe_show_restored_route_notice(Some(game_rect));
        }

        if width < 800 || height < 500 {
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            rt.clear_pending_verify();
            state.pause_minimap_tracker("window_small");
            state.hotkey_mgr.set_chat_ui_open(false);
            update_combat_auto_fade(
                &mut rt,
                &state,
                false,
                false,
                0.0,
                gh_hud::CombatInputSample::default(),
            );
            rt.hide_nav_hud(&state, true);
            state.hide_radar();
            state.hide_video_overlay();
            rt.reset_mmap_overlay_state();
            hide_mmap_overlay();
            let now_idle = Instant::now();
            let since = *idle_capture_since.get_or_insert(now_idle);
            if !captures_released_idle && now_idle.duration_since(since) >= Duration::from_secs(10) {
                state.capturer.release_idle_captures();
                recycled_mmap = None;
                captures_released_idle = true;
            }
            let closed_since = *mmap_closed_since.get_or_insert(now_idle);
            if !mmap_idle_released && now_idle.duration_since(closed_since) >= Duration::from_secs(10)
            {
                if let Some(engine) = state.mmap_view.as_ref() {
                    engine.release_idle_resources();
                }
                if let Some(ref w) = worker {
                    w.release_scratch();
                }
                recycled_mmap = None;
                state.capturer.release_large_buffers(1024 * 768);
                mmap_idle_released = true;
            }
            hires_timer.set(false);
            reset_rate_window(
                &mut rate_win_start,
                &mut rate_minimap_full,
                &mut rate_minimap_fast,
                &mut rate_work_ms,
                &mut rate_cap_ms,
            );
            step_pacer.reset();
            capture_pacer.reset();
            heading_idle_streak = 0;
            last_heading_sample = (None, None);
            if sleep_or_shutdown(Duration::from_millis(500), &mut shutdown_rx).await {
                break;
            }
            continue;
        }

        if !window_attached || last_res != Some((width, height)) {
            tracing::info!("Attached to Genshin Impact window ({width}x{height})");
            window_attached = true;
            last_res = Some((width, height));
        }

        if hwnd != 0 && uipi_checked_hwnd != Some(hwnd) {
            uipi_checked_hwnd = Some(hwnd);
            if let Ok(uipi) = tokio::task::spawn_blocking(move || check_uipi_status(Some(hwnd))).await
            {
                let mismatch = uipi.mismatch;
                {
                    let mut gs = state.game_state.lock().unwrap_or_else(|e| e.into_inner());
                    gs.uipi_status = Some(uipi.clone());
                }
                if let Some(tray) = state
                    .tray
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    tray.set_uipi_warning(mismatch);
                }
                if mismatch {
                    tracing::warn!("[UIPI] {}", uipi.reason);
                    state.hud_toast.show_toast(
                        &t("uipi.warning.title", &[]),
                        &t("uipi.warning.short", &[]),
                        ToastKind::Warning,
                        5500,
                        Some(game_rect),
                    );
                }
            }
        }

        let cur_cfg_gen = state.config_gen.load(Ordering::Acquire);
        if cur_cfg_gen != cached_cfg.0 {
            cached_cfg = (
                cur_cfg_gen,
                state.config.read().expect("config lock poisoned").clone(),
            );
        }
        let cfg_snap = &cached_cfg.1;
        let has_tracker = state
            .tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let minimap_active = has_tracker && cfg_snap.minimap_tracking;
        let overlay_mode = MMapOverlayMode::from_str_lossy(&cfg_snap.mmap_overlay_mode);
        let route_needs_mmap = overlay_mode != MMapOverlayMode::Off && state.has_mmap_guide_target();
        let want_mmap_probe = cfg_snap.auto_sync_m || route_needs_mmap;
        if !want_mmap_probe && !minimap_active {
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            rt.clear_pending_verify();
            state.pause_minimap_tracker("disabled");
            state.hotkey_mgr.set_chat_ui_open(false);
            state.trim_minimap_ug_overlay_cache(0);
            rt.hide_nav_hud(&state, true);
            state.hide_radar();
            if state.is_video_overlay_active() {
                let fg_now = WindowFinder::is_window_foreground(hwnd);
                state.sync_video_overlay_game_window(game_rect, fg_now);
            }
            rt.reset_mmap_overlay_state();
            hide_mmap_overlay();
            if let Some(engine) = state.mmap_view.as_ref() {
                engine.release_idle_resources();
            }
            if let Some(ref w) = worker {
                w.release_scratch();
            }
            mmap_closed_since = None;
            mmap_idle_released = true;
            if !captures_released_idle {
                state.capturer.release_idle_captures();
                recycled_mmap = None;
                captures_released_idle = true;
            }
            idle_capture_since = None;
            hires_timer.set(false);
            reset_rate_window(
                &mut rate_win_start,
                &mut rate_minimap_full,
                &mut rate_minimap_fast,
                &mut rate_work_ms,
                &mut rate_cap_ms,
            );
            step_pacer.reset();
            capture_pacer.reset();
            heading_idle_streak = 0;
            last_heading_sample = (None, None);
            if sleep_or_shutdown(Duration::from_millis(500), &mut shutdown_rx).await {
                break;
            }
            continue;
        }

        let is_fg = WindowFinder::is_window_foreground(hwnd);
        if is_fg && !was_game_fg {
            state.record_diag_event("game_focus", "gained");
            if state
                .hotkey_mgr
                .rearm_kb_hook_if_stale(Duration::from_secs(20))
            {
                state.record_diag_event("hook_rearm", "focus_regained");
            }
        } else if !is_fg && was_game_fg {
            state.record_diag_event("game_focus", "lost");
        }
        was_game_fg = is_fg;
        let sm_state = state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state();
        if !is_fg && sm_state != MapState::Settling && !rt.has_pending_verify() {
            state.pause_minimap_tracker("background");
            state.hotkey_mgr.set_chat_ui_open(false);
            update_combat_auto_fade(
                &mut rt,
                &state,
                false,
                false,
                0.0,
                gh_hud::CombatInputSample::default(),
            );
            hires_timer.set(false);
            rt.reset_mmap_overlay_state();
            hide_mmap_overlay();
            let now_idle = Instant::now();
            let since = *idle_capture_since.get_or_insert(now_idle);
            if !captures_released_idle && now_idle.duration_since(since) >= Duration::from_secs(10) {
                state.capturer.release_idle_captures();
                recycled_mmap = None;
                captures_released_idle = true;
            }
            let closed_since = *mmap_closed_since.get_or_insert(now_idle);
            if !mmap_idle_released && now_idle.duration_since(closed_since) >= Duration::from_secs(10)
            {
                if let Some(engine) = state.mmap_view.as_ref() {
                    engine.release_idle_resources();
                }
                if let Some(ref w) = worker {
                    w.release_scratch();
                }
                recycled_mmap = None;
                state.capturer.release_large_buffers(1024 * 768);
                mmap_idle_released = true;
            }
            reset_rate_window(
                &mut rate_win_start,
                &mut rate_minimap_full,
                &mut rate_minimap_fast,
                &mut rate_work_ms,
                &mut rate_cap_ms,
            );
            step_pacer.reset();
            capture_pacer.reset();
            heading_idle_streak = 0;
            last_heading_sample = (None, None);
            let mut hud_hwnds: Vec<isize> = state.nav_hud.hwnd().into_iter().collect();
            hud_hwnds.extend(state.mmap_overlay.hwnds());
            if state.is_radar_active()
                && let Ok(guard) = state.radar_map.lock()
                && let Some(ref ctrl) = *guard
                && let Some(rh) = ctrl.raw_hwnd()
            {
                hud_hwnds.push(rh);
            }
            if let Some(vh) = state.video_overlay_raw_hwnd() {
                hud_hwnds.push(vh);
            }
            let nav_hud_shown =
                rt.nav_hud_visible() || state.nav_hud.is_visible() || state.nav_hud.want_visible();
            let radar_active = state.is_radar_active();
            let video_ov_active = state.is_video_overlay_active();
            let game_visible = (nav_hud_shown || radar_active || video_ov_active)
                && WindowFinder::is_game_visible_unfocused(
                    hwnd,
                    (left, top, width, height),
                    &hud_hwnds,
                    true,
                );
            if video_ov_active {
                state.sync_video_overlay_game_window(game_rect, game_visible);
            }
            let (keep_nav_hud, keep_radar) = unfocused_overlay_keep_flags(
                game_visible,
                cfg_snap.nav_hud_enabled,
                state.nav_hud.is_user_enabled(),
                minimap_active,
                state.has_active_route_doc(),
                nav_hud_shown,
                radar_active,
            );
            sync_unfocused_overlays(&mut rt, &state, keep_nav_hud, keep_radar);
            if sleep_or_shutdown(Duration::from_millis(250), &mut shutdown_rx).await {
                break;
            }
            continue;
        }

        if state.is_video_overlay_active() {
            state.sync_video_overlay_game_window(game_rect, true);
        }

        if !want_mmap_probe && sm_state != MapState::Closed {
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            rt.clear_pending_verify();
            rt.reset_mmap_overlay_state();
            hide_mmap_overlay();
        }

        let in_closed_state = state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state()
            == MapState::Closed;
        let combat_now_s = state.start_instant.elapsed().as_secs_f64();
        let combat_sample = if cfg_snap.combat_auto_fade && is_fg && in_closed_state {
            gh_hud::poll_combat_input_sample()
        } else {
            gh_hud::CombatInputSample::default()
        };
        update_combat_auto_fade(
            &mut rt,
            &state,
            cfg_snap.combat_auto_fade,
            is_fg && in_closed_state,
            combat_now_s,
            combat_sample,
        );
        let recorder_active = state
            .minimap_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|r| r.active());
        let session_rec_opt = state
            .session_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|r| r.active());
        let session_rec_active = session_rec_opt.is_some();
        let want_session_frame = session_rec_opt
            .as_ref()
            .is_some_and(|r| r.should_capture_at(state.start_instant.elapsed().as_secs_f64()));
        if session_rec_active {
            // Keep overlays strictly excluded from capture during clean session recording.
            state.mmap_overlay.set_capture_visible(false);
            state.hud_toast.set_capture_visible(false);
        }
        let det_rec = recorder_active || want_session_frame;
        let capture_floor_s = capture_pacer.capture_floor_s(det_rec);
        let full_step_budget_s = step_pacer.target_full_step_s(det_rec);
        let effective_full_step_s = if det_rec {
            full_step_budget_s
        } else {
            full_step_budget_s.max(capture_floor_s)
        };
        let has_live_heading_consumer = (cfg_snap.nav_hud_enabled
            && state.nav_hud.is_user_enabled())
            || state.is_radar_active()
            || state.world_map.is_visible_on_screen();
        let base_fast_ok = should_run_heading_fast(
            in_closed_state,
            minimap_active,
            rt.last_pose_tracking(),
            last_full_step_mono,
            tick_start,
            det_rec,
            effective_full_step_s,
        );
        let heading_fast_enabled = has_live_heading_consumer
            && heading_idle_streak < 6
            && capture_floor_s < effective_full_step_s;
        let heading_fast_ok = should_capture_heading_fast(
            base_fast_ok,
            has_live_heading_consumer,
            heading_idle_streak,
            capture_floor_s,
            effective_full_step_s,
        );
        let do_auto_sync = want_mmap_probe;
        let guide_map = if !in_closed_state && route_needs_mmap {
            state.mmap_guide_map_id()
        } else {
            2
        };

        let cursor_client = if (!in_closed_state && route_needs_mmap) || session_rec_active {
            WindowFinder::cursor_screen_pos()
                .map(|(x, y)| (f64::from(x - left), f64::from(y - top)))
                .filter(|&(x, y)| x >= 0.0 && y >= 0.0 && x < f64::from(width) && y < f64::from(height))
        } else {
            None
        };
        let tick_params = TickParams {
            game_hwnd: hwnd,
            cl: left,
            ct: top,
            cw: width,
            ch: height,
            is_closed: in_closed_state,
            do_auto_sync,
            do_minimap: minimap_active,
            fast_ok: heading_fast_ok,
            guide_view: route_needs_mmap,
            guide_map,
            want_window_capture: !session_rec_active
                && cfg_snap.nav_hud_capture_visible
                && route_needs_mmap
                && hwnd != 0,
            now_s: None,
            cursor_client,
            capture_session_frame: want_session_frame,
            session_rec_active,
        };
        idle_capture_since = None;
        captures_released_idle = false;
        if in_closed_state
            && minimap_active
            && !heading_fast_ok
            && state.is_radar_active()
            && rt.gate_reject_streak < 3
        {
            // Give an active Radar scene headroom across legitimate full-tick CV work
            // (e.g., 450-700 ms post-teleport or cave relocation) so its 400 ms lease never
            // expires mid-tick and blinks off before `apply_tick_output_inner` refreshes or
            // explicitly hides it.
            state.renew_radar_lease();
        }
        let mmap_scratch_in = recycled_mmap.take();
        let (mut tick_out, capture_ms) = if let Some(ref w) = worker {
            match w
                .run_tick(Arc::clone(&state), tick_params, mmap_scratch_in)
                .await
            {
                Some(out) => out,
                None => continue,
            }
        } else {
            let st_for_worker = Arc::clone(&state);
            match tokio::task::spawn_blocking(move || {
                let mut local_scratch = TickCaptureScratch::default();
                let out = run_tick_worker_with_scratch(
                    &st_for_worker,
                    tick_params,
                    &mut local_scratch,
                    mmap_scratch_in,
                );
                (out, local_scratch.capture_ms)
            })
            .await
            {
                Ok(out) => out,
                Err(_) => continue,
            }
        };

        // Stage the exact atomic frame captured inside `run_tick_worker` (zero second capture,
        // zero timestamp skew against the tracker pose) and enqueue it immediately AFTER
        // `apply_tick_output` so the recorded `nav` snapshot reflects the live navigation state
        // after this tick.
        let rec_tick_mode = tick_out.mode;
        let rec_map_pre_state = tick_out.map_pre_state;
        let rec_map_post_state = tick_out.step_res.as_ref().map(|s| s.state);
        let rec_tick_ts = tick_out.tick_ts;
        let pending_session_frame = if session_rec_opt.is_some() {
            let decision = decide_session_frame_keep(
                true,
                want_session_frame,
                rec_tick_mode,
                rec_map_pre_state,
                rec_map_post_state,
            );
            if decision.should_keep()
                && let Some(frame_arc) = tick_out.session_frame.take()
            {
                let mut extra = Map::new();
                extra.insert("mode".to_owned(), json!(tick_mode_str(rec_tick_mode)));
                if let Some(ref pose) = tick_out.pose {
                    extra.insert("state".to_owned(), json!(pose.state.as_str()));
                    extra.insert("match".to_owned(), json!(pose.match_method));
                    extra.insert("map_id".to_owned(), json!(pose.map_id));
                    extra.insert("world_x".to_owned(), json!(pose.world_x));
                    extra.insert("world_y".to_owned(), json!(pose.world_y));
                    extra.insert("underground".to_owned(), json!(pose.is_underground));
                    extra.insert("floor_id".to_owned(), json!(pose.floor_id));
                    extra.insert("camera".to_owned(), json!(pose.camera_heading));
                    extra.insert("body".to_owned(), json!(pose.body_heading));
                    extra.insert("view".to_owned(), json!(pose.view_heading));
                } else if let Some(ref sr) = tick_out.step_res {
                    extra.insert("state".to_owned(), json!(format!("MAP_M_{:?}", sr.state)));
                }
                let cap_path = tick_out.session_capture_path.unwrap_or("gdi").to_owned();
                Some((frame_arc, extra, cap_path, decision.is_forced()))
            } else {
                None
            }
        } else {
            None
        };

        match tick_out.mode {
            TickMode::Minimap => {
                let work_ms = tick_start.elapsed().as_secs_f64() * 1000.0;
                last_full_step_mono = Some(Instant::now());
                if !det_rec {
                    step_pacer.record_full_step_ms(work_ms, work_ms - capture_ms);
                    capture_pacer.record_capture_ms(capture_ms);
                }
                if let Some(ref pose) = tick_out.pose {
                    let cur_h = (pose.camera_heading, pose.body_heading);
                    let h_moved = angle_diff_deg(cur_h.0, last_heading_sample.0) >= 1.5
                        || angle_diff_deg(cur_h.1, last_heading_sample.1) >= 1.5;
                    last_heading_sample = cur_h;
                    if pose.stationary && !h_moved {
                        heading_idle_streak = heading_idle_streak.saturating_add(1);
                    } else {
                        heading_idle_streak = 0;
                    }
                }
                if rate_win_start.is_none() {
                    rate_win_start = Some(tick_start);
                }
                rate_minimap_full += 1;
                rate_work_ms.push(work_ms);
                rate_cap_ms.push(capture_ms);
            }
            TickMode::MinimapFast => {
                if !det_rec {
                    capture_pacer.record_capture_ms(capture_ms);
                }
                if let Some(ref pose) = tick_out.pose {
                    let cur_h = (pose.camera_heading, pose.body_heading);
                    let h_moved = angle_diff_deg(cur_h.0, last_heading_sample.0) >= 1.5
                        || angle_diff_deg(cur_h.1, last_heading_sample.1) >= 1.5;
                    last_heading_sample = cur_h;
                    if pose.stationary && !h_moved {
                        heading_idle_streak = heading_idle_streak.saturating_add(1);
                    } else {
                        heading_idle_streak = 0;
                    }
                }
                if rate_win_start.is_none() {
                    rate_win_start = Some(tick_start);
                }
                rate_minimap_fast += 1;
                rate_work_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
                rate_cap_ms.push(capture_ms);
            }
            _ => {
                step_pacer.reset();
                heading_idle_streak = 0;
                last_heading_sample = (None, None);
                reset_rate_window(
                    &mut rate_win_start,
                    &mut rate_minimap_full,
                    &mut rate_minimap_fast,
                    &mut rate_work_ms,
                    &mut rate_cap_ms,
                );
            }
        }

        if let Some(win_t0) = rate_win_start {
            let elapsed_s = win_t0.elapsed().as_secs_f64();
            if elapsed_s >= 10.0 {
                let n_ticks = rate_minimap_full + rate_minimap_fast;
                if n_ticks > 0 && !rate_work_ms.is_empty() {
                    rate_work_ms.sort_by(f64::total_cmp);
                    let med = rate_work_ms[rate_work_ms.len() / 2];
                    let p90_idx = ((rate_work_ms.len() as f64) * 0.9)
                        .floor()
                        .min((rate_work_ms.len() - 1) as f64)
                        as usize;
                    let p90 = rate_work_ms[p90_idx];
                    let (cap_med, cap_p90) = if !rate_cap_ms.is_empty() {
                        rate_cap_ms.sort_by(f64::total_cmp);
                        let cm = rate_cap_ms[rate_cap_ms.len() / 2];
                        let ci = ((rate_cap_ms.len() as f64) * 0.9)
                            .floor()
                            .min((rate_cap_ms.len() - 1) as f64)
                            as usize;
                        (cm, rate_cap_ms[ci])
                    } else {
                        (0.0, 0.0)
                    };
                    tracing::info!(
                        "[Loop] minimap {:.1} Hz (heading fast {:.0}%, full {:.1} Hz), tick work med {med:.1} ms / p90 {p90:.1} ms, cap med {cap_med:.1} / p90 {cap_p90:.1} ms, step_budget={:.0}ms, cap_floor={:.0}ms",
                        n_ticks as f64 / elapsed_s,
                        (rate_minimap_fast as f64 / n_ticks as f64) * 100.0,
                        rate_minimap_full as f64 / elapsed_s,
                        step_pacer.target_full_step_s(false) * 1000.0,
                        capture_pacer.capture_floor_s(false) * 1000.0,
                    );
                }
                reset_rate_window(
                    &mut rate_win_start,
                    &mut rate_minimap_full,
                    &mut rate_minimap_fast,
                    &mut rate_work_ms,
                    &mut rate_cap_ms,
                );
            }
        }

        let locate_res = if let Some(kind) = prepare_tick_locate(&mut rt, cfg_snap, &tick_out)
            && let Some(ref loc) = state.locator()
            && let Some(ref frame_arc) = tick_out.full_frame
        {
            let slider_hint = tick_out
                .step_res
                .as_ref()
                .and_then(|s| s.check.slider_res.clone());
            let found = if let Some(ref w) = worker {
                w.locate_player(Arc::clone(loc), Arc::clone(frame_arc), slider_hint)
                    .await
            } else {
                let loc_clone = Arc::clone(loc);
                let frame_for_loc = Arc::clone(frame_arc);
                tokio::task::spawn_blocking(move || {
                    let res = loc_clone.locate_player_frame(
                        frame_for_loc.as_view(),
                        false,
                        slider_hint.as_ref(),
                    );
                    gh_cv::locator::release_thread_scratch();
                    res
                })
                .await
                .ok()
                .flatten()
            };
            Some((kind, found))
        } else {
            None
        };

        let post_ctx = PostTickContext {
            game_rect,
            route_needs_mmap,
            overlay_mode,
            session_rec_active,
            enable_ui_side_effects: true,
        };
        let tick_is_paused_minimap = matches!(tick_out.mode, TickMode::Minimap | TickMode::MinimapFast)
            && tick_out.pose.as_ref().is_some_and(|p| {
                matches!(
                    p.match_method.as_str(),
                    "gate_rejected" | "gate_hold" | "paimon_pause" | "loading_pause" | "paused"
                )
            });
        let cap_path_for_perf = tick_out.session_capture_path;
        let last_overlay_capture_safe = tick_out.overlay_capture_safe;
        if rec_tick_mode == TickMode::MapM || locate_res.is_some() {
            mmap_overlay_dirty.store(true, Ordering::Relaxed);
        }
        let _ = apply_tick_output_inner(
            &state,
            &mut rt,
            cfg_snap,
            &post_ctx,
            tick_out,
            locate_res,
            &mut hide_mmap_overlay,
            Some(&mut recycled_mmap),
        );
        let tick_is_lost_minimap = rec_tick_mode == TickMode::Minimap
            && !tick_is_paused_minimap
            && !rt.last_pose_tracking();
        if tick_is_lost_minimap {
            lost_since.get_or_insert(tick_start);
        } else {
            lost_since = None;
        }
        if tick_is_paused_minimap {
            paused_minimap_streak = paused_minimap_streak.saturating_add(1);
        } else {
            paused_minimap_streak = 0;
        }
        state.diag_perf.record_tick(
            tick_start.elapsed().as_secs_f64() * 1000.0,
            state.start_instant.elapsed().as_millis() as u64,
            cap_path_for_perf,
        );
        let now_paused = !rt.last_pose_tracking();
        if !was_paused_or_cutscene && now_paused {
            state.diag_perf.record_cutscene_pause();
            state.record_diag_event("tracking_pause", "cutscene_or_paused");
        } else if was_paused_or_cutscene && !now_paused && is_fg {
            state.record_diag_event("tracking_resume", "tracking_restored");
            if state
                .hotkey_mgr
                .rearm_kb_hook_if_stale(Duration::from_secs(20))
            {
                state.record_diag_event("hook_rearm", "post_cutscene");
            }
        }
        was_paused_or_cutscene = now_paused;

        if let Some(ref srec) = session_rec_opt {
            let mut kept = false;
            if let Some((frame_arc, mut extra, cap_path, forced)) = pending_session_frame {
                extra.insert(
                    "nav".to_owned(),
                    serde_json::to_value(state.snapshot_nav_state()).unwrap_or(Value::Null),
                );
                kept = srec.add_frame_arc(
                    &frame_arc,
                    rec_tick_ts,
                    SessionFrameMeta {
                        client_rect: game_rect,
                        cursor_client_pos: cursor_client,
                        capture_path: cap_path,
                        extra,
                    },
                    forced,
                );
            }
            if !kept {
                let bucket =
                    unrecorded_tick_bucket(rec_tick_mode, rec_map_pre_state, rec_map_post_state);
                srec.record_unrecorded_tick(bucket);
            }
        }

        let cur_state = state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state();
        if cur_state == MapState::Closed || !route_needs_mmap {
            let now_mono = Instant::now();
            let closed_since = *mmap_closed_since.get_or_insert(now_mono);
            if !mmap_idle_released
                && now_mono.duration_since(closed_since) >= Duration::from_secs(10)
            {
                if let Some(engine) = state.mmap_view.as_ref() {
                    engine.release_idle_resources();
                }
                if let Some(ref w) = worker {
                    w.release_scratch();
                }
                recycled_mmap = None;
                state.capturer.release_large_buffers(1024 * 768);
                mmap_idle_released = true;
            }
        } else {
            mmap_closed_since = None;
            mmap_idle_released = false;
        }
        let live_minimap = cur_state == MapState::Closed && minimap_active;
        let guiding_mmap =
            route_needs_mmap && cur_state != MapState::Closed && state.mmap_view.is_some();
        hires_timer.set(live_minimap || guiding_mmap);

        let sleep_dur = if guiding_mmap {
            let target_s = capture_pacer.mmap_guide_target_s(
                session_rec_active || recorder_active,
                last_overlay_capture_safe,
                capture_ms,
            );
            let rem = target_s - tick_start.elapsed().as_secs_f64();
            if rem > 0.001 {
                Duration::from_secs_f64(rem)
            } else {
                Duration::ZERO
            }
        } else if cur_state == MapState::Settling {
            Duration::from_millis(25)
        } else if live_minimap {
            let elapsed = tick_start.elapsed().as_secs_f64();
            let target_s = effective_minimap_interval_s(
                session_rec_active,
                recorder_active,
                paused_minimap_streak,
                lost_since.map(|t0| t0.elapsed().as_secs_f64()),
                effective_full_step_s,
                elapsed - capture_ms / 1000.0,
                capture_floor_s,
                heading_fast_enabled,
            );
            let rem = target_s - elapsed;
            if rem > 0.001 {
                Duration::from_secs_f64(rem)
            } else {
                Duration::ZERO
            }
        } else if cur_state == MapState::Closed {
            Duration::from_millis(75)
        } else if route_needs_mmap {
            Duration::from_millis(70)
        } else {
            Duration::from_millis(110)
        };

        if sleep_or_shutdown(sleep_dur, &mut shutdown_rx).await {
            break;
        }
    }

    hires_timer.set(false);
    state.hotkey_mgr.set_chat_ui_open(false);
    state.stop_guide_video(true, true);
    state.mmap_overlay.hide();
    state.nav_hud.hide();
    state.hide_radar();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacingTier {
    Fast,
    Normal,
    Eco1,
    Eco2,
}

impl PacingTier {
    fn interval_s(self) -> f64 {
        match self {
            Self::Fast => 0.035,
            Self::Normal => MINIMAP_FULL_STEP_S,
            Self::Eco1 => 0.067,
            Self::Eco2 => 0.100,
        }
    }
}

/// Tracks EWMA screen-capture latency to keep synchronous GDI `BitBlt` duty cycle <= 25%.
#[derive(Debug, Clone, Default)]
struct CapturePacer {
    ewma_capture_ms: Option<f64>,
}

impl CapturePacer {
    const EWMA_ALPHA: f64 = 0.2;

    fn reset(&mut self) {
        self.ewma_capture_ms = None;
    }

    fn record_capture_ms(&mut self, capture_ms: f64) {
        if !capture_ms.is_finite() || capture_ms <= 0.0 {
            return;
        }
        self.ewma_capture_ms = Some(match self.ewma_capture_ms {
            Some(prev) => prev * (1.0 - Self::EWMA_ALPHA) + capture_ms * Self::EWMA_ALPHA,
            None => capture_ms,
        });
    }

    fn capture_floor_s(&self, deterministic_recording: bool) -> f64 {
        if deterministic_recording {
            return MINIMAP_TICK_S;
        }
        match self.ewma_capture_ms {
            Some(ms) if ms >= 4.0 => ((ms / 1000.0) * 4.0).clamp(MINIMAP_TICK_S, 0.100),
            _ => MINIMAP_TICK_S,
        }
    }

    fn mmap_guide_target_s(
        &self,
        deterministic_recording: bool,
        overlay_capture_safe: bool,
        last_capture_ms: f64,
    ) -> f64 {
        if deterministic_recording || overlay_capture_safe {
            return MMAP_GUIDE_TICK_S;
        }
        let ms = if last_capture_ms.is_finite() {
            last_capture_ms.max(0.0)
        } else {
            0.0
        };
        MMAP_GUIDE_TICK_S.max((ms / 1000.0) * 2.5).min(0.100)
    }
}

/// Self-adapting full-step CV interval pacer with EWMA smoothing and hysteresis.
/// Scales up to ~28.6 Hz on fast CPUs and eases down to 15/10 Hz under load with zero UI knobs.
#[derive(Debug, Clone)]
struct AdaptiveStepPacer {
    ewma_work_ms: Option<f64>,
    /// Same average without the capture wait: the real CPU load of a step.
    ewma_compute_ms: f64,
    tier: PacingTier,
    pending_tier: Option<PacingTier>,
    pending_streak: u8,
}

impl Default for AdaptiveStepPacer {
    fn default() -> Self {
        Self {
            ewma_work_ms: None,
            ewma_compute_ms: 0.0,
            tier: PacingTier::Normal,
            pending_tier: None,
            pending_streak: 0,
        }
    }
}

impl AdaptiveStepPacer {
    const EWMA_ALPHA: f64 = 0.2;
    const HYSTERESIS_STEPS: u8 = 4;

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn target_full_step_s(&self, deterministic_recording: bool) -> f64 {
        if deterministic_recording {
            MINIMAP_FULL_STEP_S
        } else {
            self.tier.interval_s()
        }
    }

    /// `wall` is the whole step, `compute` leaves out the capture wait. Only `compute` may slow
    /// tracking down: a screen capture blocks for 5 ms or more whatever the CPU can do.
    fn desired_tier(current: PacingTier, wall: f64, compute: f64) -> PacingTier {
        match current {
            PacingTier::Fast => {
                if compute >= 22.0 {
                    PacingTier::Eco1
                } else if wall >= 12.0 {
                    PacingTier::Normal
                } else {
                    PacingTier::Fast
                }
            }
            PacingTier::Normal => {
                if wall <= 8.0 {
                    PacingTier::Fast
                } else if compute >= 22.0 {
                    PacingTier::Eco1
                } else {
                    PacingTier::Normal
                }
            }
            PacingTier::Eco1 => {
                if compute >= 35.0 {
                    PacingTier::Eco2
                } else if compute <= 16.0 {
                    PacingTier::Normal
                } else {
                    PacingTier::Eco1
                }
            }
            PacingTier::Eco2 => {
                if compute <= 26.0 {
                    PacingTier::Eco1
                } else {
                    PacingTier::Eco2
                }
            }
        }
    }

    fn record_full_step_ms(&mut self, work_ms: f64, compute_ms: f64) {
        if !work_ms.is_finite() || work_ms < 0.0 || !compute_ms.is_finite() {
            return;
        }
        let compute_ms = compute_ms.clamp(0.0, work_ms);
        let mix = |prev: f64, new: f64| prev * (1.0 - Self::EWMA_ALPHA) + new * Self::EWMA_ALPHA;
        let (wall, compute) = match self.ewma_work_ms {
            Some(prev) => (mix(prev, work_ms), mix(self.ewma_compute_ms, compute_ms)),
            None => (work_ms, compute_ms),
        };
        self.ewma_work_ms = Some(wall);
        self.ewma_compute_ms = compute;
        let desired = Self::desired_tier(self.tier, wall, compute);
        if desired == self.tier {
            self.pending_tier = None;
            self.pending_streak = 0;
            return;
        }
        if self.pending_tier == Some(desired) {
            self.pending_streak = self.pending_streak.saturating_add(1);
        } else {
            self.pending_tier = Some(desired);
            self.pending_streak = 1;
        }
        if self.pending_streak >= Self::HYSTERESIS_STEPS {
            self.tier = desired;
            self.pending_tier = None;
            self.pending_streak = 0;
        }
    }
}

fn should_run_heading_fast(
    in_closed_state: bool,
    minimap_active: bool,
    last_pose_tracking: bool,
    last_full_step_mono: Option<Instant>,
    tick_start: Instant,
    recorder_active: bool,
    full_step_s: f64,
) -> bool {
    in_closed_state
        && minimap_active
        && last_pose_tracking
        && last_full_step_mono.is_some_and(|t0| {
            tick_start.saturating_duration_since(t0).as_secs_f64() < full_step_s
        })
        && !recorder_active
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_step_pacer_transitions_with_hysteresis_and_pins_recording() {
        let mut p = AdaptiveStepPacer::default();
        assert_eq!(p.target_full_step_s(false), MINIMAP_FULL_STEP_S);

        // Single fast or slow spike must not switch tier.
        p.record_full_step_ms(2.0, 2.0);
        assert_eq!(p.tier, PacingTier::Normal);
        p.record_full_step_ms(60.0, 60.0);
        assert_eq!(p.tier, PacingTier::Normal);

        // Sustained fast work drops to Fast (35ms).
        for _ in 0..20 {
            p.record_full_step_ms(4.0, 4.0);
        }
        assert_eq!(p.tier, PacingTier::Fast);
        assert!((p.target_full_step_s(false) - 0.035).abs() < 1e-9);
        // Deterministic recording always pins to 0.05s.
        assert_eq!(p.target_full_step_s(true), MINIMAP_FULL_STEP_S);

        // Hysteresis keeps Fast at 10ms (between 8ms and 12ms).
        for _ in 0..20 {
            p.record_full_step_ms(10.0, 10.0);
        }
        assert_eq!(p.tier, PacingTier::Fast);

        // Sustained heavy load transitions up to Eco1 (67ms) then Eco2 (100ms).
        for _ in 0..25 {
            p.record_full_step_ms(28.0, 28.0);
        }
        assert_eq!(p.tier, PacingTier::Eco1);
        for _ in 0..30 {
            p.record_full_step_ms(45.0, 45.0);
        }
        assert_eq!(p.tier, PacingTier::Eco2);
        assert!((p.target_full_step_s(false) - 0.100).abs() < 1e-9);

        // Recovery below 26ms steps back to Eco1, and reset restores Normal.
        for _ in 0..30 {
            p.record_full_step_ms(20.0, 20.0);
        }
        assert_eq!(p.tier, PacingTier::Eco1);
        p.reset();
        assert_eq!(p.tier, PacingTier::Normal);

        // A long capture wait with light CV work is not a slow CPU.
        for _ in 0..60 {
            p.record_full_step_ms(39.0, 5.0);
        }
        assert_eq!(p.tier, PacingTier::Normal);
        // The same wall time spent computing is.
        for _ in 0..60 {
            p.record_full_step_ms(39.0, 38.0);
        }
        assert_eq!(p.tier, PacingTier::Eco2);
    }

    #[test]
    fn lost_loop_searches_at_full_speed_first_then_keeps_the_core_partly_free() {
        // A teleport or loading screen recovers at full loop speed.
        assert_eq!(lost_loop_interval_s(0.0, 0.05, 0.04), MINIMAP_TICK_S);
        assert_eq!(lost_loop_interval_s(1.9, 0.05, 0.04), MINIMAP_TICK_S);
        // Afterwards it follows the full-step pace, the cadence every QA session is recorded at.
        assert_eq!(lost_loop_interval_s(2.0, 0.05, 0.02), 0.05);
        // On a machine where one search outlasts the pace, a third of the time stays idle.
        assert!((lost_loop_interval_s(9.0, 0.10, 0.12) - 0.18).abs() < 1e-9);
    }

    #[test]
    fn capture_pacer_caps_bitblt_duty_cycle_and_preserves_recording_and_wgc() {
        let mut p = CapturePacer::default();
        assert_eq!(p.capture_floor_s(false), MINIMAP_TICK_S);
        // Zero/non-finite samples ignored.
        p.record_capture_ms(0.0);
        p.record_capture_ms(f64::NAN);
        assert_eq!(p.capture_floor_s(false), MINIMAP_TICK_S);

        // Fast capture (< 4 ms) stays at 60 Hz.
        for _ in 0..10 {
            p.record_capture_ms(3.0);
        }
        assert_eq!(p.capture_floor_s(false), MINIMAP_TICK_S);

        // 5.5 ms capture -> 22 ms floor (~45 Hz).
        for _ in 0..30 {
            p.record_capture_ms(5.5);
        }
        assert!((p.capture_floor_s(false) - 0.022).abs() < 1e-3);

        // 20 ms capture -> 80 ms floor; >= 25 ms clamps to 100 ms.
        for _ in 0..40 {
            p.record_capture_ms(20.0);
        }
        assert!((p.capture_floor_s(false) - 0.080).abs() < 1e-3);
        for _ in 0..40 {
            p.record_capture_ms(40.0);
        }
        assert!((p.capture_floor_s(false) - 0.100).abs() < 1e-9);
        assert_eq!(p.capture_floor_s(true), MINIMAP_TICK_S);

        // M-Map guide target keeps 60 Hz for recording / WGC, backs off on slow GDI BitBlt.
        assert_eq!(p.mmap_guide_target_s(true, false, 40.0), MMAP_GUIDE_TICK_S);
        assert_eq!(p.mmap_guide_target_s(false, true, 40.0), MMAP_GUIDE_TICK_S);
        assert!((p.mmap_guide_target_s(false, false, 18.0) - 0.045).abs() < 1e-9);
        assert!((p.mmap_guide_target_s(false, false, 60.0) - 0.100).abs() < 1e-9);

        p.reset();
        assert_eq!(p.capture_floor_s(false), MINIMAP_TICK_S);
    }

    #[test]
    fn heading_fast_consumer_idle_and_capture_floor_gates() {
        assert!(should_capture_heading_fast(true, true, 0, MINIMAP_TICK_S, 0.05));
        assert!(should_capture_heading_fast(true, true, 5, MINIMAP_TICK_S, 0.05));
        assert!(!should_capture_heading_fast(false, true, 0, MINIMAP_TICK_S, 0.05));
        assert!(!should_capture_heading_fast(true, false, 0, MINIMAP_TICK_S, 0.05));
        assert!(!should_capture_heading_fast(true, true, 6, MINIMAP_TICK_S, 0.05));
        assert!(!should_capture_heading_fast(true, true, 0, 0.05, 0.05));
        assert!(!should_capture_heading_fast(true, true, 0, 0.08, 0.05));
    }

    #[test]
    fn effective_minimap_interval_backs_off_when_lost_paused_or_capture_slow() {
        // Recording pins to minimap_loop_target_interval_s.
        assert_eq!(
            effective_minimap_interval_s(true, false, 20, Some(10.0), 0.05, 0.02, 0.10, false),
            MINIMAP_TICK_S
        );
        // Active with heading fast & fast capture stays 60 Hz.
        assert_eq!(
            effective_minimap_interval_s(false, false, 0, None, 0.05, 0.01, MINIMAP_TICK_S, true),
            MINIMAP_TICK_S
        );
        // Without heading fast, sleeps for full_step_s.
        assert_eq!(
            effective_minimap_interval_s(false, false, 0, None, 0.05, 0.01, 0.022, false),
            0.05
        );
        // Extended paused streak (>= 16) drops to >= 100 ms.
        assert!((effective_minimap_interval_s(false, false, 16, None, 0.05, 0.01, 0.02, true) - 0.100).abs() < 1e-9);
        assert!((effective_minimap_interval_s(false, false, 16, None, 0.05, 0.01, 0.10, true) - 0.150).abs() < 1e-9);
        // Extended lost eases to 150 ms (>=5s) then 250 ms (>=8s).
        assert!((effective_minimap_interval_s(false, false, 0, Some(5.0), 0.05, 0.02, 0.02, true) - 0.150).abs() < 1e-9);
        assert!((effective_minimap_interval_s(false, false, 0, Some(8.0), 0.05, 0.02, 0.02, true) - 0.250).abs() < 1e-9);
    }

    #[test]
    fn minimap_bcast_thresholds_and_hud_quantization_reduce_idle_wakeups() {
        assert_eq!(minimap_bcast_thresholds(false), (0.05, 0.8, 2.0));
        let (interval, move_w, ang) = minimap_bcast_thresholds(true);
        assert!((interval - 0.40).abs() < 1e-9);
        assert!((move_w - 4.0).abs() < 1e-9);
        assert!(ang.is_infinite());

        // Radar mode (<= 25 m): 0.25 m / 1 deg.
        assert_eq!(hud_dist_key(10.0), hud_dist_key(10.1));
        assert_eq!(hud_delta_key(10.0, Some(12.2)), hud_delta_key(10.0, Some(12.4)));
        // Compass needle mode (> 25 m): 0.5 m / 2 deg.
        assert_eq!(hud_dist_key(40.0), hud_dist_key(40.2));
        assert_eq!(hud_delta_key(40.0, Some(20.0)), hud_delta_key(40.0, Some(20.8)));
    }

    #[test]
    fn heading_fast_schedule_uses_completion_time_not_tick_start() {
        let base = Instant::now();
        let full_start = base;
        let completed_at = base + Duration::from_millis(80);
        let next_tick = completed_at + Duration::from_millis(16);

        // Stamping tick_start starves 60 Hz heading after any slow (>42ms) full step.
        assert!(!should_run_heading_fast(
            true,
            true,
            true,
            Some(full_start),
            next_tick,
            false,
            MINIMAP_FULL_STEP_S,
        ));

        // Stamping completion time runs fast heading ticks inside the budget,
        // then yields to the next full step after MINIMAP_FULL_STEP_S elapses.
        assert!(should_run_heading_fast(
            true,
            true,
            true,
            Some(completed_at),
            next_tick,
            false,
            MINIMAP_FULL_STEP_S,
        ));
        assert!(!should_run_heading_fast(
            true,
            true,
            true,
            Some(completed_at),
            completed_at + Duration::from_millis(55),
            false,
            MINIMAP_FULL_STEP_S,
        ));
    }

    #[test]
    fn resolve_minimap_area_handles_teyvat_fallback_and_submaps() {
        let sample = r#"{
            "version": "4.0.0",
            "maps": {
                "2": {
                    "id": 2,
                    "name": "Teyvat",
                    "areas": [
                        {"id": 1, "name": "Mondstadt"}
                    ],
                    "waypoints": [
                        {"id": 1, "label_id": 2, "is_primary": true, "x_pos": 100.0, "y_pos": 100.0, "area_id": 1},
                        {"id": 2, "label_id": 2, "is_primary": true, "x_pos": -4000.0, "y_pos": 2500.0, "area_id": 11}
                    ]
                },
                "9": {
                    "id": 9,
                    "name": "The Chasm",
                    "areas": [{"id": 6, "name": "Chasm"}],
                    "waypoints": [
                        {"id": 3, "label_id": 2, "is_primary": true, "x_pos": 0.0, "y_pos": 0.0, "area_id": 6}
                    ]
                }
            }
        }"#;
        let db = MultimapDb::from_json_str(sample).expect("parse db");
        assert_eq!(
            resolve_minimap_area(&db, None, 2, 120.0, 90.0),
            (Some(1), Some("Mondstadt".to_owned()))
        );
        // Missing from `areas` table -> falls back to DEFAULT_AREA_NAMES ("Natlan").
        assert_eq!(
            resolve_minimap_area(&db, None, 2, -3950.0, 2480.0),
            (Some(11), Some("Natlan".to_owned()))
        );
        // Non-Teyvat submaps never emit Map-2 area switches.
        assert_eq!(resolve_minimap_area(&db, None, 9, 0.0, 0.0), (None, None));
        assert_eq!(
            resolve_minimap_area(&db, None, 2, f64::NAN, 0.0),
            (None, None)
        );
    }

    #[test]
    fn session_capture_uses_single_atomic_bgra_capture_and_matches_hud_crop() {
        use crate::capture_backend::FrameCapturer;
        use gh_cv::minimap_tracker::{HybridMinimapTracker, MinimapTrackerConfig};
        use gh_cv::tile_cache::{LruTerrainTileCache, TileCacheConfig};
        use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicUsize;

        struct CountingCapturer {
            bgra_calls: AtomicUsize,
            bgra_rects: Mutex<Vec<(i32, i32, i32, i32)>>,
            full_w: u32,
            full_h: u32,
        }

        impl CountingCapturer {
            fn make_pattern(&self, left: i32, top: i32, width: u32, height: u32) -> FrameBuf {
                let mut fb = FrameBuf::new_zeroed(width, height, PixelFormat::Bgra8);
                for y in 0..height as usize {
                    let row = y * fb.stride;
                    for x in 0..width as usize {
                        let gx = (x as i32 + left) as u32;
                        let gy = (y as i32 + top) as u32;
                        let o = row + x * 4;
                        fb.data[o] = (gx & 0xFF) as u8;
                        fb.data[o + 1] = (gy & 0xFF) as u8;
                        fb.data[o + 2] = ((gx ^ gy) & 0xFF) as u8;
                        fb.data[o + 3] = 0xFF;
                    }
                }
                fb
            }
        }

        impl FrameCapturer for CountingCapturer {
            fn capture_region(&self, _l: i32, _t: i32, _w: i32, _h: i32) -> Option<FrameBuf> {
                // Return None for close/slider probes so we take the minimap branch cleanly.
                None
            }

            fn capture_region_bgra(&self, l: i32, t: i32, w: i32, h: i32) -> Option<FrameBuf> {
                self.bgra_calls.fetch_add(1, Ordering::Relaxed);
                self.bgra_rects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((l, t, w, h));
                if w <= 0 || h <= 0 || (w as u32) > self.full_w || (h as u32) > self.full_h {
                    return None;
                }
                Some(self.make_pattern(l, t, w as u32, h as u32))
            }

            fn capture_window_client_outcome(
                &self,
                _hwnd: isize,
                _l: i32,
                _t: i32,
                _w: i32,
                _h: i32,
            ) -> WgcWindowCaptureOutcome {
                WgcWindowCaptureOutcome::Failed
            }

            fn window_capture_status(&self) -> String {
                "test".to_owned()
            }

            fn release_window_capture(&self) {}
            fn close(&self) {}
        }

        let tmp = std::env::temp_dir().join(format!(
            "gh_single_cap_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let cap = Arc::new(CountingCapturer {
            bgra_calls: AtomicUsize::new(0),
            bgra_rects: Mutex::new(Vec::new()),
            full_w: 1920,
            full_h: 1080,
        });
        let state = crate::state::make_test_state_with_capturer(&tmp, Arc::clone(&cap) as Arc<dyn FrameCapturer>);
        let cache = Arc::new(
            LruTerrainTileCache::from_config(TileCacheConfig {
                use_default_npz: false,
                disk_cache_dir: Some(tmp.join("tiles")),
                async_fetch: false,
                ..Default::default()
            })
            .expect("empty tile cache"),
        );
        let tracker = HybridMinimapTracker::new(cache, MinimapTrackerConfig::production_defaults())
            .expect("tracker init");
        *state.tracker.lock().unwrap_or_else(|e| e.into_inner()) = Some((tracker, 0.0));

        // 1) Session recording ON + explicit now_s: must execute ONE full-frame BGRA capture,
        // slice hud_bgra from that exact buffer, and honor now_s verbatim.
        let out_rec = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 1920,
                ch: 1080,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: true,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(12.34),
                cursor_client: None,
                capture_session_frame: true,
                session_rec_active: true,
            },
        );
        assert_eq!(out_rec.mode, TickMode::Minimap);
        assert!((out_rec.tick_ts - 12.34).abs() < 1e-9);
        assert_eq!(out_rec.session_capture_path, Some("gdi"));
        assert_eq!(
            cap.bgra_calls.load(Ordering::Relaxed),
            1,
            "capture_session_frame must capture once, not twice"
        );
        assert_eq!(
            *cap.bgra_rects.lock().unwrap_or_else(|e| e.into_inner()),
            vec![(0, 0, 1920, 1080)]
        );
        let full = out_rec
            .session_frame
            .as_ref()
            .expect("session_frame must be populated");
        assert_eq!((full.width, full.height), (1920, 1080));

        // Verify the HUD crop pushed to minimap_ring came bit-for-bit from the top-left of `full`.
        let ring = state.minimap_ring.snapshot();
        assert_eq!(ring.len(), 1);
        let hud = &ring[0].frame;
        assert!(hud.width < 1920 && hud.height < 1080);
        for y in 0..hud.height as usize {
            let h_off = y * hud.stride;
            let f_off = y * full.stride;
            let row_len = hud.width as usize * 4;
            assert_eq!(
                &hud.data[h_off..h_off + row_len],
                &full.data[f_off..f_off + row_len],
                "row {y} mismatch between atomic full frame and sliced hud_bgra"
            );
        }

        // 2) Session recording OFF + now_s: None: captures only HUD crop and resolves live clock.
        let out_live = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 1920,
                ch: 1080,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: true,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: None,
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: false,
            },
        );
        assert_eq!(out_live.mode, TickMode::Minimap);
        assert!(out_live.session_frame.is_none());
        assert!(out_live.tick_ts >= 0.0);
        let rects = cap.bgra_rects.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[1], (0, 0, hud.width as i32, hud.height as i32));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ultrawide_live_and_session_capture_cover_shifted_minimap() {
        use crate::capture_backend::FrameCapturer;
        use gh_cv::minimap_tracker::{HybridMinimapTracker, MinimapTrackerConfig};
        use gh_cv::tile_cache::{LruTerrainTileCache, TileCacheConfig};
        use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
        use std::sync::Mutex;

        struct UltrawideMockCapturer {
            bgra_rects: Mutex<Vec<(i32, i32, i32, i32)>>,
            full_w: u32,
            full_h: u32,
        }

        impl FrameCapturer for UltrawideMockCapturer {
            fn capture_region(&self, _l: i32, _t: i32, _w: i32, _h: i32) -> Option<FrameBuf> {
                None
            }

            fn capture_region_bgra(&self, l: i32, t: i32, w: i32, h: i32) -> Option<FrameBuf> {
                self.bgra_rects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((l, t, w, h));
                if w <= 0 || h <= 0 || (w as u32) > self.full_w || (h as u32) > self.full_h {
                    return None;
                }
                let mut fb = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgra8);
                fb.data.fill(0x80);
                Some(fb)
            }

            fn capture_window_client_outcome(
                &self,
                _hwnd: isize,
                _l: i32,
                _t: i32,
                _w: i32,
                _h: i32,
            ) -> WgcWindowCaptureOutcome {
                WgcWindowCaptureOutcome::Failed
            }

            fn window_capture_status(&self) -> String {
                "test".to_owned()
            }

            fn release_window_capture(&self) {}
            fn close(&self) {}
        }

        let (full_w, full_h) = (2560_u32, 1080_u32);
        let layout = compute_ui_layout(full_w, full_h, false).expect("ultrawide layout");
        let (hud_w, hud_h) = compute_tracker_hud_crop(&layout);
        assert_eq!((hud_w, hud_h), (397, 261));
        let (union_w, union_h) =
            compute_tracker_hud_crop_union(full_w, full_h).expect("ultrawide union crop");
        assert_eq!((union_w, union_h), (397, 261));
        assert!(union_w >= hud_w && union_h >= hud_h);
        assert!(
            (hud_w as f64) >= 241.0 + 106.5 && (hud_h as f64) >= 124.0 + 106.5,
            "ultrawide HUD crop ({hud_w}x{hud_h}) must contain shifted minimap circle"
        );

        let tmp = std::env::temp_dir().join(format!(
            "gh_ultrawide_hud_crop_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let cap = Arc::new(UltrawideMockCapturer {
            bgra_rects: Mutex::new(Vec::new()),
            full_w,
            full_h,
        });
        let state = crate::state::make_test_state_with_capturer(
            &tmp,
            Arc::clone(&cap) as Arc<dyn FrameCapturer>,
        );
        let cache = Arc::new(
            LruTerrainTileCache::from_config(TileCacheConfig {
                use_default_npz: false,
                disk_cache_dir: Some(tmp.join("tiles")),
                async_fetch: false,
                ..Default::default()
            })
            .expect("empty tile cache"),
        );
        let tracker = HybridMinimapTracker::new(cache, MinimapTrackerConfig::production_defaults())
            .expect("tracker init");
        *state.tracker.lock().unwrap_or_else(|e| e.into_inner()) = Some((tracker, 0.0));

        let out_rec = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: full_w as i32,
                ch: full_h as i32,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: true,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(1.0),
                cursor_client: None,
                capture_session_frame: true,
                session_rec_active: true,
            },
        );
        assert_eq!(out_rec.mode, TickMode::Minimap);
        let ring = state.minimap_ring.snapshot();
        assert_eq!(ring.len(), 1);
        assert_eq!(
            (ring[0].frame.width as i32, ring[0].frame.height as i32),
            (union_w, union_h)
        );

        let out_live = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: full_w as i32,
                ch: full_h as i32,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: true,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(2.0),
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: false,
            },
        );
        assert_eq!(out_live.mode, TickMode::Minimap);
        let rects = cap.bgra_rects.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            *rects,
            vec![(0, 0, full_w as i32, full_h as i32), (0, 0, union_w, union_h)]
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_sync_position_only_payload_matches_legacy_inline_json() {
        let sample = LocateResult {
            detected: true,
            has_world_coords: true,
            map_id: Some(34),
            map_name: Some("Sea of Bygone Eras".to_owned()),
            area_id: Some(9),
            area_name: Some("Fontaine".to_owned()),
            world_x: Some(123.5),
            world_y: Some(-456.25),
            lat: Some(456.25),
            lng: Some(123.5),
            pixel_x: 1280.0,
            pixel_y: 720.0,
            heading: 90.0,
            scale: Some(1.25),
            inliers_count: Some(6),
            rmse: Some(1.1),
            is_underground: true,
            in_game_is_underground: Some(true),
            floor_idx: 1,
            total_floors: 2,
            active_floor_idx: 1,
            surface_idx: 0,
            floor_name: "Lower".to_owned(),
            floor_short: "sub".to_owned(),
            hoyolab_floor_name: Some("Lower Level".to_owned()),
            group_id: Some(101),
            group_name: Some("Cavern".to_owned()),
            floor_id: Some(202),
            has_layers: true,
            zoom_ratio_t: Some(0.45),
            candidates: None,
            inliers: None,
            slider_res: None,
            region_text: None,
            target_map_id: None,
            target_area_id: None,
            slot_types: None,
            reason: None,
            debug_included: false,
        };

        for lang in ["en", "vi"] {
            let mid = sample.map_id.unwrap_or(2);
            let loc_map = HoYoLABLabelCatalog::get_map_name(
                mid,
                Some(lang),
                sample.map_name.as_deref().unwrap_or(""),
            );
            let mut expected = match sample.to_json_value() {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            expected.insert(
                "type".to_owned(),
                Value::String("SYNC_POSITION_ONLY".to_owned()),
            );
            expected.insert("map_name".to_owned(), Value::String(loc_map.clone()));

            let actual = build_sync_position_only_payload(&sample, lang);
            assert_eq!(actual, Value::Object(expected));
            assert_eq!(actual["type"], "SYNC_POSITION_ONLY");
            assert_eq!(actual["map_name"], loc_map);
            assert_eq!(actual["map_id"], 34);
            assert_eq!(actual["has_world_coords"], true);
            assert_eq!(actual["lat"], 456.25);
            assert_eq!(actual["lng"], 123.5);
        }
    }

    #[test]
    fn decide_session_frame_keep_covers_gate_settling_minimap_idle_and_inactive() {
        // 1. Gate ok -> keep by gate across all modes when recording is active
        for mode in [
            TickMode::Minimap,
            TickMode::MinimapFast,
            TickMode::MapM,
            TickMode::MapMPaused,
            TickMode::IdleClosed,
        ] {
            let d = decide_session_frame_keep(true, true, mode, None, None);
            assert_eq!(d, SessionFrameDecision::KeepByGate, "mode={mode:?}");
            assert!(d.should_keep());
            assert!(!d.is_forced());
        }

        // 2. Gate not ok + pre or post state Settling (MapM tick) -> keep forced
        for (pre, post) in [
            (MapState::Closed, MapState::Settling),     // open tick
            (MapState::Settling, MapState::Settling),   // settling step
            (MapState::Settling, MapState::SyncedIdle), // sync tick
            (MapState::Settling, MapState::Closed),     // quick close from settling
            (MapState::SyncedIdle, MapState::Settling), // retry / scene-cut re-entering settling
            (MapState::Panning, MapState::Settling),
        ] {
            let d = decide_session_frame_keep(true, false, TickMode::MapM, Some(pre), Some(post));
            assert_eq!(
                d,
                SessionFrameDecision::KeepForcedSettling,
                "transition {pre:?} -> {post:?}"
            );
            assert!(d.should_keep());
            assert!(d.is_forced());
        }

        // 3. Gate not ok + minimap / closed / paused ticks -> drop (even if Settling were passed)
        for mode in [
            TickMode::Minimap,
            TickMode::MinimapFast,
            TickMode::MapMPaused,
            TickMode::IdleClosed,
        ] {
            let d = decide_session_frame_keep(true, false, mode, None, None);
            assert_eq!(d, SessionFrameDecision::Drop, "mode={mode:?}");
            assert!(!d.should_keep());
            let d_s = decide_session_frame_keep(
                true,
                false,
                mode,
                Some(MapState::Settling),
                Some(MapState::Settling),
            );
            assert_eq!(d_s, SessionFrameDecision::Drop, "non-MapM must not force");
        }

        // 4. Gate not ok + SyncedIdle / Panning / Closed with no Settling involved -> drop
        for (pre, post) in [
            (Some(MapState::SyncedIdle), Some(MapState::SyncedIdle)),
            (Some(MapState::SyncedIdle), Some(MapState::Panning)),
            (Some(MapState::Panning), Some(MapState::Panning)),
            (Some(MapState::Panning), Some(MapState::SyncedIdle)),
            (Some(MapState::SyncedIdle), Some(MapState::Closed)),
            (Some(MapState::Closed), Some(MapState::Closed)),
            (None, None),
        ] {
            let d = decide_session_frame_keep(true, false, TickMode::MapM, pre, post);
            assert_eq!(
                d,
                SessionFrameDecision::Drop,
                "non-settling MapM {pre:?} -> {post:?}"
            );
        }

        // 5. Recording inactive -> always drop (even if gate_ok or Settling)
        assert_eq!(
            decide_session_frame_keep(false, true, TickMode::Minimap, None, None),
            SessionFrameDecision::Drop
        );
        assert_eq!(
            decide_session_frame_keep(
                false,
                false,
                TickMode::MapM,
                Some(MapState::Settling),
                Some(MapState::SyncedIdle),
            ),
            SessionFrameDecision::Drop
        );
        assert_eq!(
            decide_session_frame_keep(
                false,
                true,
                TickMode::MapM,
                Some(MapState::Closed),
                Some(MapState::Settling),
            ),
            SessionFrameDecision::Drop
        );
    }

    #[test]
    fn unrecorded_tick_bucket_separates_settling_map_ticks() {
        assert_eq!(
            unrecorded_tick_bucket(TickMode::Minimap, None, None),
            "minimap"
        );
        assert_eq!(
            unrecorded_tick_bucket(TickMode::MinimapFast, None, None),
            "minimap_fast"
        );
        assert_eq!(
            unrecorded_tick_bucket(TickMode::MapMPaused, None, None),
            "map_m_paused"
        );
        assert_eq!(
            unrecorded_tick_bucket(TickMode::IdleClosed, None, None),
            "idle_closed"
        );
        assert_eq!(
            unrecorded_tick_bucket(
                TickMode::MapM,
                Some(MapState::SyncedIdle),
                Some(MapState::SyncedIdle)
            ),
            "map_m"
        );
        assert_eq!(
            unrecorded_tick_bucket(
                TickMode::MapM,
                Some(MapState::Closed),
                Some(MapState::Settling)
            ),
            "map_m_settling"
        );
        assert_eq!(
            unrecorded_tick_bucket(
                TickMode::MapM,
                Some(MapState::Settling),
                Some(MapState::SyncedIdle)
            ),
            "map_m_settling"
        );
    }

    #[test]
    fn step_map_frame_reuses_single_capture_for_settling_when_recording_and_skips_when_inactive() {
        use crate::capture_backend::FrameCapturer;
        use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
        use std::sync::atomic::AtomicUsize;

        struct FullCountingCapturer {
            region_calls: AtomicUsize,
        }

        impl FrameCapturer for FullCountingCapturer {
            fn capture_region(&self, _l: i32, _t: i32, w: i32, h: i32) -> Option<FrameBuf> {
                self.region_calls.fetch_add(1, Ordering::Relaxed);
                Some(FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8))
            }

            fn capture_region_bgra(&self, _l: i32, _t: i32, _w: i32, _h: i32) -> Option<FrameBuf> {
                None
            }

            fn capture_window_client_outcome(
                &self,
                _hwnd: isize,
                _l: i32,
                _t: i32,
                _w: i32,
                _h: i32,
            ) -> WgcWindowCaptureOutcome {
                WgcWindowCaptureOutcome::Failed
            }

            fn window_capture_status(&self) -> String {
                "test".to_owned()
            }

            fn release_window_capture(&self) {}
            fn close(&self) {}
        }

        let tmp = std::env::temp_dir().join(format!(
            "gh_settling_reuse_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let cap = Arc::new(FullCountingCapturer {
            region_calls: AtomicUsize::new(0),
        });
        let state = crate::state::make_test_state_with_capturer(
            &tmp,
            Arc::clone(&cap) as Arc<dyn FrameCapturer>,
        );

        // Force FSM into Settling (request_retry sets state = Settling)
        state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request_retry();
        assert_eq!(
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .state(),
            MapState::Settling
        );

        // 1) Recording active + gate NOT ok (capture_session_frame = false):
        //    must reuse the single M-Map full capture without adding a second capture.
        let out_rec = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 640,
                ch: 360,
                is_closed: false,
                do_auto_sync: true,
                do_minimap: false,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(5.0),
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: true,
            },
        );
        assert_eq!(out_rec.mode, TickMode::MapM);
        assert_eq!(out_rec.map_pre_state, Some(MapState::Settling));
        assert_eq!(cap.region_calls.load(Ordering::Relaxed), 1);
        let full_arc = out_rec.full_frame.as_ref().expect("full_frame present");
        let sess_arc = out_rec
            .session_frame
            .as_ref()
            .expect("session_frame must be populated for Settling tick");
        assert!(
            Arc::ptr_eq(full_arc, sess_arc),
            "session_frame must reuse the exact same Arc<FrameBuf>"
        );

        // 2) Recording inactive: session_frame must stay None even during Settling.
        state
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request_retry();
        let out_off = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 640,
                ch: 360,
                is_closed: false,
                do_auto_sync: true,
                do_minimap: false,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(5.025),
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: false,
            },
        );
        assert_eq!(out_off.mode, TickMode::MapM);
        assert_eq!(out_off.map_pre_state, Some(MapState::Settling));
        assert!(out_off.session_frame.is_none());
        assert_eq!(cap.region_calls.load(Ordering::Relaxed), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tracker_worker_uses_union_hud_crop_and_active_gamepad_fast_rect() {
        use crate::capture_backend::FrameCapturer;
        use gh_core::ui_layout::compute_ui_layout;
        use gh_cv::minimap_tracker::{HybridMinimapTracker, MinimapTrackerConfig};
        use gh_cv::tile_cache::{LruTerrainTileCache, TileCacheConfig};
        use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
        use std::sync::Mutex;

        struct GamepadHudCapturer {
            rects: Mutex<Vec<(i32, i32, i32, i32)>>,
            full_hud: FrameBuf,
        }

        impl GamepadHudCapturer {
            fn point_in_tri(px: f64, py: f64, a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
                let sign = |p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)| -> f64 {
                    (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1)
                };
                let d1 = sign((px, py), a, b);
                let d2 = sign((px, py), b, c);
                let d3 = sign((px, py), c, a);
                let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
                let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
                !(has_neg && has_pos)
            }

            fn new() -> Self {
                let lay_gp = compute_ui_layout(1920, 1080, true).unwrap();
                let mut fb = FrameBuf::new_zeroed(347, 261, PixelFormat::Bgra8);
                // Paint dark background
                for px in fb.data.as_chunks_mut::<4>().0 {
                    px[0] = 20;
                    px[1] = 22;
                    px[2] = 24;
                    px[3] = 255;
                }
                let mx = lay_gp.minimap_rect.x;
                let my = lay_gp.minimap_rect.y;
                let mw = lay_gp.minimap_rect.width;
                let cx = mw as f64 * 0.5;
                let cy = mw as f64 * 0.5;
                let su = mw as f64 / 212.0;
                let nose = (cx, cy - 13.0 * su);
                let w_left = (cx - 8.5 * su, cy + 9.0 * su);
                let notch = (cx, cy + 4.0 * su);
                let w_right = (cx + 8.5 * su, cy + 9.0 * su);
                let outer_r = (0.46 * mw as f64).round_ties_even();
                for dy in 0..mw {
                    for dx in 0..mw {
                        let px_f = dx as f64;
                        let py_f = dy as f64;
                        let rr = (px_f - cx).hypot(py_f - cy);
                        let in_arrow = Self::point_in_tri(px_f, py_f, nose, w_left, notch)
                            || Self::point_in_tri(px_f, py_f, nose, notch, w_right);
                        let (b, g, r) = if in_arrow {
                            (255u8, 240u8, 0u8)
                        } else if rr <= outer_r - 1.0 {
                            let tex = (105.0
                                + 42.0 * (px_f * 0.16).sin() * (py_f * 0.14).cos()
                                + 28.0 * (px_f * 0.28).cos())
                            .clamp(25.0, 225.0) as u8;
                            (tex, tex, tex)
                        } else if (rr - outer_r).abs() <= 1.5 {
                            (218u8, 224u8, 232u8)
                        } else {
                            (18u8, 20u8, 24u8)
                        };
                        let px_x = (mx + dx) as usize;
                        let px_y = (my + dy) as usize;
                        let off = px_y * fb.stride + px_x * 4;
                        fb.data[off] = b;
                        fb.data[off + 1] = g;
                        fb.data[off + 2] = r;
                        fb.data[off + 3] = 255;
                    }
                }
                Self {
                    rects: Mutex::new(Vec::new()),
                    full_hud: fb,
                }
            }
        }

        impl FrameCapturer for GamepadHudCapturer {
            fn capture_region(&self, _l: i32, _t: i32, _w: i32, _h: i32) -> Option<FrameBuf> {
                None
            }
            fn capture_region_bgra(&self, l: i32, t: i32, w: i32, h: i32) -> Option<FrameBuf> {
                self.rects.lock().unwrap_or_else(|e| e.into_inner()).push((l, t, w, h));
                if w <= 0 || h <= 0 || l < 0 || t < 0 {
                    return None;
                }
                let uw = w as usize;
                let uh = h as usize;
                if l as usize + uw > self.full_hud.width as usize
                    || t as usize + uh > self.full_hud.height as usize
                {
                    return None;
                }
                let mut out = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgra8);
                for y in 0..uh {
                    let s_off = (t as usize + y) * self.full_hud.stride + (l as usize) * 4;
                    let d_off = y * out.stride;
                    out.data[d_off..d_off + uw * 4]
                        .copy_from_slice(&self.full_hud.data[s_off..s_off + uw * 4]);
                }
                Some(out)
            }
            fn capture_window_client_outcome(
                &self,
                _hwnd: isize,
                _l: i32,
                _t: i32,
                _w: i32,
                _h: i32,
            ) -> WgcWindowCaptureOutcome {
                WgcWindowCaptureOutcome::Failed
            }
            fn window_capture_status(&self) -> String {
                "test".to_owned()
            }
            fn release_window_capture(&self) {}
            fn close(&self) {}
        }

        let tmp = std::env::temp_dir().join(format!("gh_gp_worker_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let cap = Arc::new(GamepadHudCapturer::new());
        let state = crate::state::make_test_state_with_capturer(
            &tmp,
            Arc::clone(&cap) as Arc<dyn FrameCapturer>,
        );
        let cache = Arc::new(
            LruTerrainTileCache::from_config(TileCacheConfig {
                use_default_npz: false,
                disk_cache_dir: Some(tmp.join("tiles")),
                async_fetch: false,
                ..Default::default()
            })
            .expect("empty tile cache"),
        );
        let tracker = HybridMinimapTracker::new(cache, MinimapTrackerConfig::production_defaults())
            .expect("tracker init");
        *state.tracker.lock().unwrap_or_else(|e| e.into_inner()) = Some((tracker, 0.0));

        // 1) Even with hud_safe_area=false, run_tick_worker captures the union (347, 261) HUD crop
        // and auto-switches to Gamepad HUD after 2 frames.
        for step in 0..2 {
            let out = run_tick_worker(
                &state,
                TickParams {
                    game_hwnd: 0,
                    cl: 0,
                    ct: 0,
                    cw: 1920,
                    ch: 1080,
                    is_closed: true,
                    do_auto_sync: true,
                    do_minimap: true,
                    fast_ok: false,
                    guide_view: false,
                    guide_map: 2,
                    want_window_capture: false,
                    now_s: Some(1.0 + step as f64 * 0.2),
                    cursor_client: None,
                    capture_session_frame: false,
                    session_rec_active: false,
                },
            );
            assert_eq!(out.mode, TickMode::Minimap);
            if step == 1 {
                assert_eq!(out.active_gamepad_hud, Some(true));
            }
        }

        // 2) Set anchor so FSM is Tracking, then 60 Hz fast_ok must capture Gamepad rect (117, 45, 182, 182).
        {
            let mut tr_g = state.tracker.lock().unwrap_or_else(|e| e.into_inner());
            tr_g.as_mut()
                .unwrap()
                .0
                .set_map_m_anchor(2, 100.0, 200.0, false, None, "G", Some(1.5))
                .unwrap();
        }
        let fast_out = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 1920,
                ch: 1080,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: true,
                fast_ok: true,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(1.55),
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: false,
            },
        );
        assert_eq!(fast_out.mode, TickMode::MinimapFast);

        let rects = cap.rects.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(rects[0], (0, 0, 347, 261));
        assert_eq!(rects[1], (0, 0, 347, 261));
        assert_eq!(rects[2], (117, 45, 182, 182));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn controller_mmap_with_loaded_anchors_and_no_close_x_opens_map_m() {
        use crate::capture_backend::FrameCapturer;
        use gh_core::npz::{NpyArray, NpzArchive};
        use gh_cv::image_io::{ImageReadMode, decode_image_bytes};
        use gh_cv::map_state::MapState;
        use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
        use std::sync::Mutex;

        struct FullMapCapturer {
            rects: Mutex<Vec<(i32, i32, i32, i32)>>,
            frame: FrameBuf,
        }

        impl FullMapCapturer {
            fn new_controller_mmap_1440p() -> Self {
                const ZOOM_THUMB_PNG: &[u8] =
                    include_bytes!("../../../../assets/zoom_thumb_template.png");
                let tpl = decode_image_bytes(ZOOM_THUMB_PNG, ImageReadMode::Color)
                    .expect("decode zoom thumb")
                    .into_bgr()
                    .expect("bgr");
                let mut fb = FrameBuf::new_zeroed(2560, 1440, PixelFormat::Bgra8);
                for y in 0..1440usize {
                    for x in 0..2560usize {
                        let off = y * fb.stride + x * 4;
                        fb.data[off] = 28;
                        fb.data[off + 1] = 30;
                        fb.data[off + 2] = 34;
                        fb.data[off + 3] = 255;
                    }
                }
                let x0 = 48usize;
                let y0 = (1440.0 * 0.22) as usize + 80;
                for dy in 0..31usize {
                    for dx in 0..31usize {
                        let off = (y0 + dy) * fb.stride + (x0 + dx) * 4;
                        fb.data[off] = tpl[[dy, dx, 0]];
                        fb.data[off + 1] = tpl[[dy, dx, 1]];
                        fb.data[off + 2] = tpl[[dy, dx, 2]];
                        fb.data[off + 3] = 255;
                    }
                }
                Self {
                    rects: Mutex::new(Vec::new()),
                    frame: fb,
                }
            }
        }

        impl FrameCapturer for FullMapCapturer {
            fn capture_region(&self, l: i32, t: i32, w: i32, h: i32) -> Option<FrameBuf> {
                self.rects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((l, t, w, h));
                if w <= 0 || h <= 0 || l < 0 || t < 0 {
                    return None;
                }
                let (uw, uh) = (w as usize, h as usize);
                if l as usize + uw > self.frame.width as usize
                    || t as usize + uh > self.frame.height as usize
                {
                    return None;
                }
                let mut out = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8);
                for y in 0..uh {
                    for x in 0..uw {
                        let s_off = (t as usize + y) * self.frame.stride + (l as usize + x) * 4;
                        let d_off = y * out.stride + x * 3;
                        out.data[d_off] = self.frame.data[s_off];
                        out.data[d_off + 1] = self.frame.data[s_off + 1];
                        out.data[d_off + 2] = self.frame.data[s_off + 2];
                    }
                }
                Some(out)
            }
            fn capture_region_bgra(&self, _l: i32, _t: i32, _w: i32, _h: i32) -> Option<FrameBuf> {
                None
            }
            fn capture_window_client_outcome(
                &self,
                _hwnd: isize,
                _l: i32,
                _t: i32,
                _w: i32,
                _h: i32,
            ) -> WgcWindowCaptureOutcome {
                WgcWindowCaptureOutcome::Failed
            }
            fn window_capture_status(&self) -> String {
                "test".to_owned()
            }
            fn release_window_capture(&self) {}
            fn close(&self) {}
        }

        let tmp = std::env::temp_dir().join(format!("gh_ctrl_mmap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let mut dummy = vec![240u8; 16 * 16 * 3];
        for i in 0..16 {
            let p = (i * 16 + i) * 3;
            dummy[p] = 15;
            let q = (i * 16 + (15 - i)) * 3 + 2;
            dummy[q] = 15;
        }
        let mut archive = NpzArchive::new();
        archive.insert(
            "tpl_gear",
            NpyArray::from_u8(vec![16, 16, 3], dummy.clone()).expect("tpl_gear npy"),
        );
        archive.insert(
            "tpl_close_x",
            NpyArray::from_u8(vec![16, 16, 3], dummy).expect("tpl_close_x npy"),
        );
        let anchors_path = tmp.join("ui_anchors.npz");
        archive
            .write_file_atomic(&anchors_path)
            .expect("write anchors npz");

        let cap = Arc::new(FullMapCapturer::new_controller_mmap_1440p());
        let state = crate::state::make_test_state_with_capturer(
            &tmp,
            Arc::clone(&cap) as Arc<dyn FrameCapturer>,
        );
        {
            let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
            cfg.gamepad.hud_safe_area = true;
        }
        *state.state_machine.lock().unwrap_or_else(|e| e.into_inner()) =
            MapScreenStateMachine::with_anchors_path(Some(&anchors_path));
        assert!(
            state
                .state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .has_anchor_templates()
        );

        let out = run_tick_worker(
            &state,
            TickParams {
                game_hwnd: 0,
                cl: 0,
                ct: 0,
                cw: 2560,
                ch: 1440,
                is_closed: true,
                do_auto_sync: true,
                do_minimap: false,
                fast_ok: false,
                guide_view: false,
                guide_map: 2,
                want_window_capture: false,
                now_s: Some(1.0),
                cursor_client: None,
                capture_session_frame: false,
                session_rec_active: false,
            },
        );
        assert_eq!(out.mode, TickMode::MapM);
        assert!(
            out.step_res
                .as_ref()
                .is_some_and(|s| s.state != MapState::Closed)
        );
        let rects = cap.rects.lock().unwrap_or_else(|e| e.into_inner());
        let slider_rect = MapScreenStateMachine::get_slider_probe_rect(0, 0, 2560, 1440);
        assert_eq!(
            rects[0],
            (slider_rect.x, slider_rect.y, slider_rect.width, slider_rect.height)
        );
        assert_eq!(rects[1], (0, 0, 2560, 1440));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn heading_fast_broadcast_does_not_starve_minimap_position_broadcast() {
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};

        let tmp = std::env::temp_dir().join(format!("gh_mm_pos_bcast_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let state = crate::state::make_test_state(&tmp);
        let mut rt = LoopRuntimeState::new();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: false,
        };
        let cfg = state.config.read().expect("config lock poisoned").clone();

        let mk_pose = |wx: f64, wy: f64, h: f64, stationary: bool, method: &str, bc: bool| {
            MinimapPose {
                state: TrackerState::Tracking,
                map_id: Some(2),
                world_x: Some(wx),
                world_y: Some(wy),
                lat: Some(wy),
                lng: Some(wx),
                confidence: 0.9,
                timestamp: 1.0,
                hdr_clipped: false,
                is_underground: true,
                floor_id: Some(185),
                floor_name: "B1".to_owned(),
                camera_heading: Some(h),
                body_heading: Some(h),
                view_heading: Some(h),
                minimap_mode: MinimapMode::LockDirection,
                zoom_regime: ZoomRegime::OpenWorld,
                span_world: 180.0,
                map_rotation_deg: 0.0,
                match_method: method.to_owned(),
                reason: None,
                paimon_score: 1.0,
                sift_inliers: 0,
                zoom_tier: -1,
                cal_dx_px: 0,
                cal_dy_px: 0,
                stationary,
                should_broadcast_web: bc,
            }
        };

        // 1) Initial full-step position broadcast at t = 1.00s.
        let s1 = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(100.0, 200.0, 10.0, false, "hd_sobel", true)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.00,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        assert!(s1.broadcast_minimap_pos);

        // 2) MinimapFast heading-only update at t = 1.05s (>= 2 deg heading delta).
        let s2 = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::MinimapFast,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(100.0, 200.0, 25.0, true, "heading_fast", false)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.05,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        assert!(s2.broadcast_minimap_pos);

        // 3) Full-step position update 20ms later (t = 1.07s, moved 4.0w):
        // previously blocked because `last_mm_bcast_ts` was stamped by MinimapFast at t = 1.05s;
        // must send because last position broadcast was 70ms ago (t = 1.00s).
        let s3 = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(104.0, 200.0, 25.0, false, "hd_sobel", true)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.07,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        assert!(s3.broadcast_minimap_pos);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Ticket 7: a DualSense was plugged in but the player used the keyboard (the game showed
    /// `1 2 3 4` and `Z`), and the Mini-HUD still told them to press `R3 + X`.
    #[test]
    fn hud_hints_name_the_input_the_game_shows() {
        let tmp = std::env::temp_dir().join(format!("gh_hud_input_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let state = crate::state::make_test_state(&tmp);
        state
            .set_gamepad(&json!({"enabled": true, "glyph_style": "playstation", "preset": "safe"}))
            .expect("enable gamepad");
        let cfg = state.config.read().expect("config lock poisoned").clone();
        let ctx = PostTickContext {
            game_rect: RectI32 { x: 0, y: 0, width: 3840, height: 1200 },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: true,
        };
        let step = |rt: &mut LoopRuntimeState, gamepad_hud: bool| {
            let out = TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: None,
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.0,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(gamepad_hud),
            };
            apply_tick_output(&state, rt, &cfg, &ctx, out, None, &mut || {});
            let (mark, guide, _, _) = state.cached_nav_hud_labels();
            (mark, guide)
        };
        let keys = (
            state.hotkey_mgr.get_display_name("nav_mark"),
            state.hotkey_mgr.get_display_name("nav_guide"),
        );
        let buttons = ("R3 + □".to_owned(), "R3 + △".to_owned());
        let mut rt = LoopRuntimeState::new();
        assert_eq!(step(&mut rt, false), keys, "controller plugged in, keyboard in use");
        assert_eq!(step(&mut rt, true), buttons, "player picked up the controller");
        // Saving the settings resets the HUD mode; the next tick restores it.
        state.nav_hud.set_gamepad_mode(false);
        state.refresh_nav_hud_labels();
        assert_eq!(step(&mut rt, true), buttons, "after saving the settings");
        assert_eq!(step(&mut rt, false), keys, "back to the keyboard");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Report 2026-12-22 20:10: after a teleport the radar moved to the new map at once, but the
    /// web page stayed on the old one until the player opened the M-Map.
    #[test]
    fn web_page_follows_a_teleport_to_another_map_once() {
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};

        let tmp = std::env::temp_dir().join(format!("gh_web_follow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let state = crate::state::make_test_state(&tmp);
        let ctx = PostTickContext {
            game_rect: RectI32 { x: 0, y: 0, width: 1920, height: 1080 },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: false,
        };
        let step = |rt: &mut LoopRuntimeState, cfg: &AppConfig, map: i32, x: f64, ts: f64| {
            let pose = MinimapPose {
                state: TrackerState::Tracking,
                map_id: Some(map),
                world_x: Some(x),
                world_y: Some(416.0),
                lat: Some(416.0),
                lng: Some(x),
                confidence: 0.9,
                timestamp: ts,
                hdr_clipped: false,
                is_underground: map == 37,
                floor_id: (map == 37).then_some(284),
                floor_name: if map == 37 { "B2" } else { "G" }.to_owned(),
                camera_heading: Some(10.0),
                body_heading: Some(10.0),
                view_heading: Some(10.0),
                minimap_mode: MinimapMode::LockDirection,
                zoom_regime: ZoomRegime::OpenWorld,
                span_world: 180.0,
                map_rotation_deg: 0.0,
                match_method: "teleport_target".to_owned(),
                reason: None,
                paimon_score: 1.0,
                sift_inliers: 0,
                zoom_tier: -1,
                cal_dx_px: 0,
                cal_dy_px: 0,
                stationary: false,
                should_broadcast_web: true,
            };
            let out = TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(pose),
                view: None,
                overlay_capture_safe: false,
                tick_ts: ts,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            };
            apply_tick_output(&state, rt, cfg, &ctx, out, None, &mut || {}).web_follow_payload
        };
        let mut cfg = state.config.read().expect("config lock poisoned").clone();
        cfg.auto_sync_m = true;
        let mut rt = LoopRuntimeState::new();
        assert!(step(&mut rt, &cfg, 40, 10.0, 1.0).is_none(), "nothing known about the page yet");
        assert!(step(&mut rt, &cfg, 40, 20.0, 1.2).is_none(), "same map: live positions suffice");
        let sync = step(&mut rt, &cfg, 37, 102.0, 1.4).expect("another map must be synced");
        assert_eq!(sync["type"], "SYNC_POSITION_ONLY");
        assert_eq!((&sync["map_id"], &sync["floor_id"]), (&json!(37), &json!(284)));
        assert_eq!((&sync["lat"], &sync["lng"]), (&json!(416.0), &json!(102.0)));
        assert_eq!(sync["is_underground"], true);
        assert!(step(&mut rt, &cfg, 37, 110.0, 1.6).is_none(), "one sync per change of map");

        // Whoever turned off syncing from the game keeps control of the page.
        cfg.auto_sync_m = false;
        assert!(step(&mut rt, &cfg, 34, 50.0, 1.8).is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn minimap_loop_target_interval_backs_off_only_when_paused_and_not_recording() {
        for streak in 0..=2 {
            assert_eq!(minimap_loop_target_interval_s(false, streak), MINIMAP_TICK_S);
        }
        assert_eq!(minimap_loop_target_interval_s(false, 3), MINIMAP_PAUSED_TICK_S);
        assert_eq!(minimap_loop_target_interval_s(false, 100), MINIMAP_PAUSED_TICK_S);
        assert_eq!(minimap_loop_target_interval_s(true, 10), MINIMAP_TICK_S);
    }

    #[test]
    fn auto_sync_m_retries_low_inliers_on_map2_then_accepts_after_max_retries() {
        use gh_cv::map_state::{MAX_RETRIES, MapOpenCheck, MapStepResult};

        for inliers_n in [1usize, 0usize] {
            let tmp = std::env::temp_dir().join(format!(
                "gh_autosync_low_inl_{}_{}",
                inliers_n,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp).expect("create temp dir");

            let state = crate::state::make_test_state(&tmp);
            let mut rt = LoopRuntimeState::new();
            let mut hide_mmap_overlay = || {};
            let ctx = PostTickContext {
                game_rect: RectI32 {
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1440,
                },
                route_needs_mmap: false,
                overlay_mode: MMapOverlayMode::Off,
                session_rec_active: false,
                enable_ui_side_effects: false,
            };
            let cfg = state.config.read().expect("config lock poisoned").clone();
            let full_frame = Some(Arc::new(FrameBuf::new_zeroed(64, 64, PixelFormat::Bgr8)));

            let mk_locate = |inliers_count: usize| LocateResult {
                detected: true,
                has_world_coords: true,
                map_id: Some(2),
                map_name: Some("Teyvat".to_owned()),
                area_id: Some(16),
                area_name: Some("Snezhnaya".to_owned()),
                world_x: Some(-5208.9),
                world_y: Some(-7901.1),
                lat: Some(-7901.1),
                lng: Some(-5208.9),
                pixel_x: 1280.0,
                pixel_y: 720.0,
                heading: 24.0,
                scale: Some(0.5026),
                inliers_count: Some(inliers_count),
                rmse: Some(0.0),
                is_underground: true,
                in_game_is_underground: Some(true),
                floor_idx: 1,
                total_floors: 3,
                active_floor_idx: 1,
                surface_idx: 0,
                floor_name: "B1".to_owned(),
                floor_short: "B1".to_owned(),
                hoyolab_floor_name: Some("Novokitezhgrad".to_owned()),
                group_id: Some(235),
                group_name: Some("Novokitezhgrad".to_owned()),
                floor_id: Some(349),
                has_layers: true,
                zoom_ratio_t: Some(0.88),
                candidates: None,
                inliers: None,
                slider_res: None,
                region_text: None,
                target_map_id: None,
                target_area_id: None,
                slot_types: None,
                reason: None,
                debug_included: false,
            };

            let step_res = Some(MapStepResult {
                state: MapState::SyncedIdle,
                should_auto_sync: true,
                scene_cut: None,
                bhatt_dist: None,
                check: MapOpenCheck {
                    is_open: true,
                    anchor_count: 1,
                    slider_strict_ok: true,
                    slider_ccoeff: 0.99,
                    slider_res: None,
                    gear_score: 0.95,
                    close_score: 0.95,
                },
            });

            // Attempts 0..MAX_RETRIES retry cleanly without emitting a premature sync
            for attempt in 0..MAX_RETRIES {
                let s = apply_tick_output(
                    &state,
                    &mut rt,
                    &cfg,
                    &ctx,
                    TickOutput {
                        mode: TickMode::MapM,
                        full_frame: full_frame.clone(),
                        map_pre_state: Some(MapState::Settling),
                        step_res: step_res.clone(),
                        pose: None,
                        view: None,
                        overlay_capture_safe: false,
                        tick_ts: 1.0 + attempt as f64,
                        session_frame: None,
                        session_capture_path: None,
                        active_gamepad_hud: None,
                    },
                    Some((PendingLocateKind::AutoSync, Some(mk_locate(inliers_n)))),
                    &mut hide_mmap_overlay,
                );
                assert!(!s.map_m_synced, "attempt {attempt} must wait for retry");
                let sm = state.state_machine.lock().unwrap_or_else(|e| e.into_inner());
                assert_eq!(sm.retries(), attempt + 1);
                assert_eq!(sm.state(), MapState::Settling);
            }

            // Final attempt after MAX_RETRIES accepts guarded 0/1-inlier Map 2 match and schedules verify
            let s_final = apply_tick_output(
                &state,
                &mut rt,
                &cfg,
                &ctx,
                TickOutput {
                    mode: TickMode::MapM,
                    full_frame,
                    map_pre_state: Some(MapState::Settling),
                    step_res,
                    pose: None,
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: 5.0,
                    session_frame: None,
                    session_capture_path: None,
                    active_gamepad_hud: None,
                },
                Some((PendingLocateKind::AutoSync, Some(mk_locate(inliers_n)))),
                &mut hide_mmap_overlay,
            );
            assert!(
                s_final.map_m_synced,
                "inliers={inliers_n} guarded Map 2 result must sync once MAX_RETRIES exhausted"
            );
            assert!(s_final.pending_verify_scheduled);
            assert_eq!(
                s_final.map_m_anchor,
                Some((2, -5208.9, -7901.1, true))
            );

            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    #[test]
    fn sync_payload_localizes_floor_and_area_for_discord_1579772014506410045() {
        use gh_core::multimap::{AreaEntry, FloorEntry, MapMeta, PointGroupEntry};
        use std::collections::BTreeMap;

        let mk_db = |floor_name_en: Option<&str>| {
            let mut maps = BTreeMap::new();
            maps.insert(
                2,
                MapMeta {
                    id: 2,
                    name: "Bản Đồ Tương Tác Teyvat".to_owned(),
                    areas: vec![
                        AreaEntry {
                            id: 16,
                            name: "Snezhnaya".to_owned(),
                            name_en: None,
                        },
                        AreaEntry {
                            id: 6,
                            name: "Vực Đá Sâu - Khu Mỏ Ngầm".to_owned(),
                            name_en: None,
                        },
                    ],
                    point_groups: vec![
                        PointGroupEntry {
                            id: 242,
                            map_id: 2,
                            name: String::new(),
                            floors: vec![FloorEntry {
                                id: 362,
                                floor_name: "Cung Điện Băng Phản Chiếu".to_owned(),
                                floor_name_en: floor_name_en.map(str::to_owned),
                                floor_name_short: String::new(),
                                overlay: None,
                                index: 0,
                            }],
                            ..Default::default()
                        },
                        PointGroupEntry {
                            id: 200,
                            map_id: 2,
                            name: "Ruins Group".to_owned(),
                            floors: vec![
                                FloorEntry {
                                    id: 301,
                                    floor_name: "Phế Tích Tầng 1".to_owned(),
                                    floor_name_en: floor_name_en.map(|_| "Ruins Upper".to_owned()),
                                    floor_name_short: "B1".to_owned(),
                                    overlay: None,
                                    index: 0,
                                },
                                FloorEntry {
                                    id: 302,
                                    floor_name: "Phế Tích Tầng 2".to_owned(),
                                    floor_name_en: floor_name_en.map(|_| "Ruins Lower".to_owned()),
                                    floor_name_short: "B2".to_owned(),
                                    overlay: None,
                                    index: 1,
                                },
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            );
            MultimapDb {
                maps,
                ..Default::default()
            }
        };

        let mk_res = |floor_id: i32,
                      floor_short: &str,
                      hoyolab_floor_name: &str,
                      group_id: i32,
                      group_name: &str,
                      area_id: i32,
                      area_name: &str| LocateResult {
            detected: true,
            has_world_coords: true,
            map_id: Some(2),
            map_name: Some("Bản Đồ Tương Tác Teyvat".to_owned()),
            area_id: Some(area_id),
            area_name: Some(area_name.to_owned()),
            world_x: Some(-3618.0),
            world_y: Some(-6949.0),
            lat: Some(-6949.0),
            lng: Some(-3618.0),
            pixel_x: 1280.0,
            pixel_y: 720.0,
            heading: 0.0,
            scale: Some(1.0),
            inliers_count: Some(5),
            rmse: Some(1.0),
            is_underground: true,
            in_game_is_underground: Some(true),
            floor_idx: 1,
            total_floors: 2,
            active_floor_idx: 1,
            surface_idx: 0,
            floor_name: floor_short.to_owned(),
            floor_short: floor_short.to_owned(),
            hoyolab_floor_name: Some(hoyolab_floor_name.to_owned()),
            group_id: Some(group_id),
            group_name: Some(group_name.to_owned()),
            floor_id: Some(floor_id),
            has_layers: true,
            zoom_ratio_t: Some(0.5),
            candidates: None,
            inliers: None,
            slider_res: None,
            region_text: None,
            target_map_id: None,
            target_area_id: None,
            slot_types: None,
            reason: None,
            debug_included: false,
        };

        let db_legacy = mk_db(None);
        let res_362 = mk_res(
            362,
            "Cung Điện Băng Phản Chiếu",
            "Cung Điện Băng Phản Chiếu",
            242,
            "Cung Điện Băng Phản Chiếu",
            16,
            "Snezhnaya",
        );

        // 1. Seeded EN catalog -> full official English floor name, group_name & area_name.
        let cat_seeded = HoYoLABLabelCatalog::new_offline();
        cat_seeded.seed_floor_names(
            2,
            "en",
            BTreeMap::from([(362, "Palace of Glacial Reflections".to_owned())]),
        );
        let p_en_seeded =
            build_sync_position_only_payload_with_catalog(&res_362, "en", &db_legacy, &cat_seeded);
        assert_eq!(p_en_seeded["hoyolab_floor_name"], "Palace of Glacial Reflections");
        assert_eq!(p_en_seeded["floor_short"], "Palace of Glacial Reflections");
        assert_eq!(p_en_seeded["floor_name"], "Palace of Glacial Reflections");
        assert_eq!(p_en_seeded["group_name"], "Palace of Glacial Reflections");
        assert_eq!(p_en_seeded["area_name"], "Snezhnaya");

        // 2. Legacy vi-vn-only DB + offline EN catalog -> never leaks Vietnamese!
        let cat_offline = HoYoLABLabelCatalog::new_offline();
        let p_en_miss =
            build_sync_position_only_payload_with_catalog(&res_362, "en", &db_legacy, &cat_offline);
        assert_eq!(p_en_miss["hoyolab_floor_name"], "Underground");
        assert_eq!(p_en_miss["floor_short"], "B1");
        assert_eq!(p_en_miss["floor_name"], "B1");
        assert_eq!(p_en_miss["group_name"], "Underground");

        // 3. DB with floor_name_en populated + offline EN catalog -> returns English without network.
        let db_bilingual = mk_db(Some("Palace of Glacial Reflections"));
        let p_en_db = build_sync_position_only_payload_with_catalog(
            &res_362,
            "en",
            &db_bilingual,
            &cat_offline,
        );
        assert_eq!(p_en_db["hoyolab_floor_name"], "Palace of Glacial Reflections");

        // 4. VI mode preserves Vietnamese floor name.
        let p_vi =
            build_sync_position_only_payload_with_catalog(&res_362, "vi", &db_legacy, &cat_offline);
        assert_eq!(p_vi["hoyolab_floor_name"], "Cung Điện Băng Phản Chiếu");

        // 5. Multi-floor cave with explicit floor_name_short="B2".
        let res_302 = mk_res(
            302,
            "B2",
            "Phế Tích Tầng 2",
            200,
            "Ruins Group",
            16,
            "Snezhnaya",
        );
        let p_multi_en_db = build_sync_position_only_payload_with_catalog(
            &res_302,
            "en",
            &db_bilingual,
            &cat_offline,
        );
        assert_eq!(p_multi_en_db["hoyolab_floor_name"], "Ruins Lower");
        assert_eq!(p_multi_en_db["floor_short"], "B2");

        let p_multi_en_legacy =
            build_sync_position_only_payload_with_catalog(&res_302, "en", &db_legacy, &cat_offline);
        assert_eq!(p_multi_en_legacy["hoyolab_floor_name"], "B2");
        assert_eq!(p_multi_en_legacy["floor_short"], "B2");

        // 6. Sub-map area_id=6 ("Vực Đá Sâu - Khu Mỏ Ngầm") localizes to EN/VI.
        let res_area6 = mk_res(
            362,
            "Cung Điện Băng Phản Chiếu",
            "Cung Điện Băng Phản Chiếu",
            242,
            "Cung Điện Băng Phản Chiếu",
            6,
            "Vực Đá Sâu - Khu Mỏ Ngầm",
        );
        let p_area6_en = build_sync_position_only_payload_with_catalog(
            &res_area6,
            "en",
            &db_legacy,
            &cat_seeded,
        );
        assert_eq!(p_area6_en["area_name"], "The Chasm: Underground Mines");
        let p_area6_vi = build_sync_position_only_payload_with_catalog(
            &res_area6,
            "vi",
            &db_legacy,
            &cat_seeded,
        );
        assert_eq!(p_area6_vi["area_name"], "Vực Đá Sâu - Khu Mỏ Ngầm");
    }

    #[tokio::test]
    async fn auto_target_updates_when_nav_hud_disabled_on_move_and_teleport() {
        use gh_core::nav_controller::NavPin;
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};
        use std::io::{Read, Write};
        use std::net::{SocketAddr, TcpStream};

        let tmp = std::env::temp_dir().join(format!(
            "gh_auto_target_hud_off_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let state = crate::state::make_test_state(&tmp);
        {
            let mut cfg_w = state.config.write().expect("config lock poisoned");
            cfg_w.nav_hud_enabled = false;
            cfg_w.radar_enabled = false;
        }
        let port = state.server.start().await.expect("start sync server");

        {
            let mut nav = state.nav_controller.lock().expect("nav lock poisoned");
            let mut p_a = NavPin::new("p_a", "Chest A", 0.0, 0.0);
            p_a.map_id = 2;
            let mut p_b = NavPin::new("p_b", "Chest B", 0.0, 20.0);
            p_b.map_id = 2;
            let mut p_c = NavPin::new("p_c", "Chest C", 0.0, 500.0);
            p_c.map_id = 2;
            nav.set_pins(vec![p_a, p_b, p_c], true, None);
        }

        let poll_nav_target = |start_seq: u64| async move {
            let mut cur = start_seq;
            for _ in 0..8 {
                let (code, ev) = tokio::task::spawn_blocking(move || {
                    let addr = SocketAddr::from(([127, 0, 0, 1], port));
                    let mut stream = TcpStream::connect(addr).unwrap();
                    let req = format!(
                        "GET /poll?since={cur} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(req.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    let mut raw = Vec::new();
                    stream.read_to_end(&mut raw).unwrap();
                    let text = String::from_utf8_lossy(&raw);
                    let (head, body_str) = text.split_once("\r\n\r\n").unwrap();
                    let code: u16 = head
                        .lines()
                        .next()
                        .unwrap()
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .parse()
                        .unwrap();
                    let val: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                    (code, val)
                })
                .await
                .unwrap();
                assert_eq!(code, 200);
                let next_seq = ev["_seq"].as_u64().unwrap_or(cur + 1);
                if ev["type"] == "NAV_TARGET_UPDATED" {
                    return (next_seq, ev);
                }
                cur = next_seq;
            }
            panic!("did not observe NAV_TARGET_UPDATED after seq {start_seq}");
        };

        let mk_pose = |wx: f64, wy: f64, ts: f64| MinimapPose {
            state: TrackerState::Tracking,
            map_id: Some(2),
            world_x: Some(wx),
            world_y: Some(wy),
            lat: Some(wy),
            lng: Some(wx),
            confidence: 0.9,
            timestamp: ts,
            hdr_clipped: false,
            is_underground: false,
            floor_id: None,
            floor_name: "G".to_owned(),
            camera_heading: Some(0.0),
            body_heading: Some(0.0),
            view_heading: Some(0.0),
            minimap_mode: MinimapMode::LockDirection,
            zoom_regime: ZoomRegime::OpenWorld,
            span_world: 180.0,
            map_rotation_deg: 0.0,
            match_method: "hd_sobel".to_owned(),
            reason: None,
            paimon_score: 1.0,
            sift_inliers: 0,
            zoom_tier: -1,
            cal_dx_px: 0,
            cal_dy_px: 0,
            stationary: false,
            should_broadcast_web: true,
        };

        let mut rt = LoopRuntimeState::new();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: true,
        };
        let mut cfg = state.config.read().expect("config lock poisoned").clone();
        let empty_pins = Arc::new(Vec::new());

        let mut step_at = |rt_arg: &mut LoopRuntimeState, cfg_arg: &AppConfig, wx: f64, ts: f64| {
            apply_tick_output(
                &state,
                rt_arg,
                cfg_arg,
                &ctx,
                TickOutput {
                    mode: TickMode::Minimap,
                    full_frame: None,
                    map_pre_state: None,
                    step_res: None,
                    pose: Some(mk_pose(wx, 0.0, ts)),
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: ts,
                    session_frame: None,
                    session_capture_path: None,
                    active_gamepad_hud: Some(false),
                },
                None,
                &mut hide_mmap_overlay,
            )
        };

        let seq0 = state.server.latest_seq();
        let _ = step_at(&mut rt, &cfg, 0.0, 1.0);
        {
            let mut nav = state.nav_controller.lock().expect("nav lock poisoned");
            assert!(nav.selection_ready());
            let ov = crate::state::build_radar_route_overlay(&mut nav, 2, &empty_pins);
            let tgt = ov.target.expect("radar target on tick 1");
            assert_eq!(tgt.id, "p_a");
            assert!(!tgt.is_locked);
        }
        assert!(!rt.nav_hud_visible());
        assert!(rt.last_guide_target_id.is_none());
        let (seq1, ev1) = poll_nav_target(seq0).await;
        assert_eq!(ev1["target"]["id"], "p_a");

        // Move near p_b -> proximity takeover switches auto-target even with HUD & Radar off.
        let _ = step_at(&mut rt, &cfg, 19.0, 1.1);
        {
            let mut nav = state.nav_controller.lock().expect("nav lock poisoned");
            let ov = crate::state::build_radar_route_overlay(&mut nav, 2, &empty_pins);
            let tgt = ov.target.expect("radar target on tick 2");
            assert_eq!(tgt.id, "p_b");
            assert!(!tgt.is_locked);
        }
        assert!(!rt.nav_hud_visible());
        assert!(rt.last_guide_target_id.is_none());
        let (seq2, ev2) = poll_nav_target(seq1).await;
        assert_eq!(ev2["target"]["id"], "p_b");

        // Teleport far away -> relock_after_jump selects p_c.
        let _ = step_at(&mut rt, &cfg, 500.0, 1.2);
        {
            let mut nav = state.nav_controller.lock().expect("nav lock poisoned");
            let ov = crate::state::build_radar_route_overlay(&mut nav, 2, &empty_pins);
            let tgt = ov.target.expect("radar target on tick 3");
            assert_eq!(tgt.id, "p_c");
            assert!(!tgt.is_locked);
        }
        assert!(!rt.nav_hud_visible());
        assert!(rt.last_guide_target_id.is_none());
        let (_seq3, ev3) = poll_nav_target(seq2).await;
        assert_eq!(ev3["target"]["id"], "p_c");

        // Turning Mini-HUD back ON loads the Spot Card guide for the current target.
        cfg.nav_hud_enabled = true;
        let _ = step_at(&mut rt, &cfg, 500.0, 1.3);
        assert_eq!(rt.last_guide_target_id.as_deref(), Some("p_c"));

        state.server.set_callbacks(None);
        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn auto_pass_beeps_on_last_farm_spot_of_section() {
        use gh_core::route_doc::{RouteDocument, RouteSection, RouteSource, RouteStop, RouteStopKind};
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};

        let tmp = std::env::temp_dir().join(format!("gh_last_spot_beep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let (beep_tx, beep_rx) = std::sync::mpsc::channel::<usize>();
        let audio = Arc::new(gh_win32::audio::AudioFeedback::with_sink(
            true,
            50,
            Arc::new(move |wav: &[u8]| {
                let _ = beep_tx.send(wav.len());
            }),
        ));
        let state = crate::state::make_test_state_with_audio(&tmp, audio);

        let doc = RouteDocument {
            title: "Farm Route".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                ..Default::default()
            },
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Section 1".to_owned(),
                    color: "#38bdf8".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "spot_1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 100.0,
                            lng: 100.0,
                            name: "Spot 1".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "spot_2".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 120.0,
                            lng: 100.0,
                            name: "Spot 2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Section 2".to_owned(),
                    color: "#4ade80".to_owned(),
                    stops: vec![RouteStop {
                        id: "spot_3".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 200.0,
                        lng: 100.0,
                        name: "Spot 3".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_auto_pass_farm_collectibles(true);
            nav.load_route_document(doc, Some(0), &[]);
        }

        let mk_pose = |lat: f64, lng: f64, ts: f64| MinimapPose {
            state: TrackerState::Tracking,
            map_id: Some(2),
            world_x: Some(lng),
            world_y: Some(lat),
            lat: Some(lat),
            lng: Some(lng),
            confidence: 0.9,
            timestamp: ts,
            hdr_clipped: false,
            is_underground: false,
            floor_id: None,
            floor_name: "G".to_owned(),
            camera_heading: Some(0.0),
            body_heading: Some(0.0),
            view_heading: Some(0.0),
            minimap_mode: MinimapMode::LockDirection,
            zoom_regime: ZoomRegime::OpenWorld,
            span_world: 180.0,
            map_rotation_deg: 0.0,
            match_method: "hd_sobel".to_owned(),
            reason: None,
            paimon_score: 1.0,
            sift_inliers: 0,
            zoom_tier: -1,
            cal_dx_px: 0,
            cal_dy_px: 0,
            stationary: false,
            should_broadcast_web: true,
        };

        let mut rt = LoopRuntimeState::new();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: false,
        };
        let cfg = state.config.read().unwrap().clone();

        // Walk onto spot 1 (not last spot in section) -> should beep once.
        let _ = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(100.0, 100.0, 1.0)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.0,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        let wav1 = beep_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first farm spot must beep");
        assert!(wav1 > 44);

        // Walk onto spot 2 (LAST spot of Section 1) -> must ALSO beep!
        let _ = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(120.0, 100.0, 2.0)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 2.0,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        let wav2 = beep_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("last farm spot of a section must also beep");
        assert!(wav2 > 44);

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unfocused_keep_hud_renews_radar_lease_and_hides_when_covered() {
        let tmp = std::env::temp_dir().join(format!(
            "gh_unfocused_radar_lease_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let state = crate::state::make_test_state(&tmp);
        state.apply_radar_enabled(true);
        state.push_radar_frame(
            RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            2,
            100.0,
            -50.0,
            Some(0.0),
            Some(0.0),
            false,
            None,
            "G".to_owned(),
            false,
        );

        let mut rt = LoopRuntimeState::new();
        // Simulate 2 unfocused idle ticks (250 ms each = 500 ms > RADAR_LEASE_MS 400 ms) while
        // the game window remains visible on a second monitor.
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(250));
            sync_unfocused_overlays(&mut rt, &state, true, true);
        }
        let still_live = state
            .radar_map
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| c.has_live_scene());
        assert!(
            still_live,
            "radar lease must be renewed while unfocused game remains visible (keep_radar=true)"
        );

        // Once the game window is covered/minimized (keep_radar=false), radar hides immediately.
        sync_unfocused_overlays(&mut rt, &state, false, false);
        let after_hide = state
            .radar_map
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| c.has_live_scene());
        assert!(!after_hide, "keep_hud=false must hide radar immediately");

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn radar_lease_survives_transient_gate_hold_grace_and_hides_on_third_reject() {
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};

        let tmp = std::env::temp_dir().join(format!(
            "gh_radar_gate_hold_lease_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let state = crate::state::make_test_state(&tmp);
        state.apply_radar_enabled(true);
        let game_rect = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        state.push_radar_frame(
            game_rect,
            2,
            100.0,
            -50.0,
            Some(0.0),
            Some(0.0),
            false,
            None,
            "G".to_owned(),
            false,
        );

        let mk_gate_pose = |ts: f64, method: &str| MinimapPose {
            state: TrackerState::Lost,
            map_id: Some(2),
            world_x: None,
            world_y: None,
            lat: None,
            lng: None,
            confidence: 0.0,
            timestamp: ts,
            hdr_clipped: false,
            is_underground: false,
            floor_id: None,
            floor_name: "G".to_owned(),
            camera_heading: None,
            body_heading: None,
            view_heading: None,
            minimap_mode: MinimapMode::LockDirection,
            zoom_regime: ZoomRegime::OpenWorld,
            span_world: 180.0,
            map_rotation_deg: 0.0,
            match_method: method.to_owned(),
            reason: None,
            paimon_score: 0.2,
            sift_inliers: 0,
            zoom_tier: -1,
            cal_dx_px: 0,
            cal_dy_px: 0,
            stationary: false,
            should_broadcast_web: false,
        };

        let mut rt = LoopRuntimeState::new();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect,
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: true,
        };
        let cfg = state.config.read().unwrap().clone();

        // Two slow transient pause/gate ticks (230 ms apart = 460 ms > 400 ms
        // RADAR_LEASE_MS) must keep the live Radar scene alive without flickering off
        // (including paimon_pause, not just gate_hold/gate_rejected).
        for (i, method) in ["paimon_pause", "gate_rejected"].into_iter().enumerate() {
            std::thread::sleep(Duration::from_millis(230));
            let _ = apply_tick_output(
                &state,
                &mut rt,
                &cfg,
                &ctx,
                TickOutput {
                    mode: TickMode::Minimap,
                    full_frame: None,
                    map_pre_state: None,
                    step_res: None,
                    pose: Some(mk_gate_pose(1.0 + (i as f64) * 0.23, method)),
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: 1.0 + (i as f64) * 0.23,
                    session_frame: None,
                    session_capture_path: None,
                    active_gamepad_hud: Some(false),
                },
                None,
                &mut hide_mmap_overlay,
            );
            let still_live = state
                .radar_map
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|c| c.has_live_scene());
            assert!(
                still_live,
                "radar must stay live during transient grace tick {} ({method})",
                i + 1
            );
        }

        // The 3rd consecutive reject hits `gate_reject_streak >= 3` and hides Radar immediately.
        let _ = apply_tick_output(
            &state,
            &mut rt,
            &cfg,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_gate_pose(1.6, "gate_hold")),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.6,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        let after_third = state
            .radar_map
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| c.has_live_scene());
        assert!(
            !after_third,
            "radar must hide once gate_reject_streak reaches 3"
        );

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn combat_auto_fade_dims_and_restores_hud_and_radar_and_respects_toggle() {
        let tmp = std::env::temp_dir().join(format!(
            "gh_combat_auto_fade_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");

        let state = crate::state::make_test_state(&tmp);
        state.apply_radar_enabled(true);
        let mut rt = LoopRuntimeState::new();

        let q_press = gh_hud::CombatInputSample {
            cursor_hidden: true,
            q_down: true,
            r_down: false,
            lmb_down: false,
        };
        let idle_hidden = gh_hud::CombatInputSample {
            cursor_hidden: true,
            q_down: false,
            r_down: false,
            lmb_down: false,
        };

        assert!(!update_combat_auto_fade(&mut rt, &state, true, true, 1.0, idle_hidden));
        assert!(!state.nav_hud.is_combat_faded());

        // Pressing Q while cursor hidden dims both Mini-HUD and Live Radar.
        assert!(update_combat_auto_fade(&mut rt, &state, true, true, 2.0, q_press));
        assert!(state.nav_hud.is_combat_faded());
        assert!(
            state
                .radar_map
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|c| c.is_combat_faded())
        );

        // Cooldown expires after 3.0s -> restores full opacity on both overlays.
        assert!(!update_combat_auto_fade(&mut rt, &state, true, true, 5.1, idle_hidden));
        assert!(!state.nav_hud.is_combat_faded());
        assert!(
            !state
                .radar_map
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|c| c.is_combat_faded())
        );

        // Toggling combat_auto_fade off via set_nav_hud immediately clears active combat fade.
        assert!(update_combat_auto_fade(&mut rt, &state, true, true, 6.0, q_press));
        assert!(state.nav_hud.is_combat_faded());
        let res = state
            .set_nav_hud(&json!({ "combat_auto_fade": false }))
            .expect("set_nav_hud combat_auto_fade=false");
        assert_eq!(res["combat_auto_fade"], json!(false));
        assert!(!state.nav_hud.is_combat_faded());

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mini_hud_redraws_after_toggled_off_and_on_without_intervening_tick() {
        use gh_core::nav_controller::NavPin;
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};
        use gh_core::traits::ServerCallbacks;

        let tmp = std::env::temp_dir().join(format!(
            "gh_hud_toggle_redraw_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let state = crate::state::make_test_state(&tmp);
        let callbacks = crate::callbacks::AppServerCallbacks::new(Arc::clone(&state));
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let mut pin = NavPin::new("p1", "Anemoculus", 10.0, 20.0);
            pin.map_id = 2;
            nav.set_pins(vec![pin], true, None);
        }

        let mk_pose = |ts: f64| MinimapPose {
            state: TrackerState::Tracking,
            map_id: Some(2),
            world_x: Some(0.0),
            world_y: Some(0.0),
            lat: Some(0.0),
            lng: Some(0.0),
            confidence: 0.9,
            timestamp: ts,
            hdr_clipped: false,
            is_underground: false,
            floor_id: None,
            floor_name: "G".to_owned(),
            camera_heading: Some(0.0),
            body_heading: Some(0.0),
            view_heading: Some(0.0),
            minimap_mode: MinimapMode::LockDirection,
            zoom_regime: ZoomRegime::OpenWorld,
            span_world: 180.0,
            map_rotation_deg: 0.0,
            match_method: "hd_sobel".to_owned(),
            reason: None,
            paimon_score: 1.0,
            sift_inliers: 0,
            zoom_tier: -1,
            cal_dx_px: 0,
            cal_dy_px: 0,
            stationary: true,
            should_broadcast_web: false,
        };

        let mut rt = LoopRuntimeState::new();
        let mut off = state.nav_hud.offscreen();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: true,
        };
        let cfg = state.config.read().unwrap().clone();

        let mut run_tick = |rt_arg: &mut LoopRuntimeState, ts: f64| {
            apply_tick_output(
                &state,
                rt_arg,
                &cfg,
                &ctx,
                TickOutput {
                    mode: TickMode::Minimap,
                    full_frame: None,
                    map_pre_state: None,
                    step_res: None,
                    pose: Some(mk_pose(ts)),
                    view: None,
                    overlay_capture_safe: false,
                    tick_ts: ts,
                    session_frame: None,
                    session_capture_path: None,
                    active_gamepad_hud: Some(false),
                },
                None,
                &mut hide_mmap_overlay,
            )
        };

        // 1. Initial tick shows the Mini-HUD.
        let _ = run_tick(&mut rt, 1.0);
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 1.0, (1920, 1080))
                .is_some(),
            "Mini-HUD must be visible after initial tick"
        );

        // 2. Toggle Mini-HUD OFF then back ON in one popup visit (no foreground tick in between).
        state.set_nav_hud(&json!({ "enabled": false })).unwrap();
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 1.1, (1920, 1080))
                .is_none(),
            "Mini-HUD must hide when toggled OFF"
        );
        state.set_nav_hud(&json!({ "enabled": true })).unwrap();

        // Next tick at the exact same standing-still pose must redraw the Mini-HUD.
        let _ = run_tick(&mut rt, 2.0);
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 2.0, (1920, 1080))
                .is_some(),
            "Mini-HUD must redraw after set_nav_hud(false) -> set_nav_hud(true) even when standing still"
        );

        // 3. Toggle minimap tracking OFF then back ON in one popup visit (no tick in between).
        assert!(!callbacks.on_set_minimap_tracking(false).unwrap());
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 2.1, (1920, 1080))
                .is_none(),
            "Mini-HUD must hide when minimap tracking is toggled OFF"
        );
        assert!(callbacks.on_set_minimap_tracking(true).unwrap());

        // Next tick at the exact same pose must redraw the Mini-HUD again.
        let _ = run_tick(&mut rt, 3.0);
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 3.0, (1920, 1080))
                .is_some(),
            "Mini-HUD must redraw after minimap_tracking false -> true even when standing still"
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn set_nav_hud_off_blocks_stale_tick_and_unfocused_keep_hud() {
        use gh_core::nav_controller::NavPin;
        use gh_cv::minimap_tracker::{MinimapMode, MinimapPose, TrackerState, ZoomRegime};

        let tmp = std::env::temp_dir().join(format!(
            "gh_hud_off_race_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let state = crate::state::make_test_state(&tmp);
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let mut pin = NavPin::new("p1", "Anemoculus", 10.0, 20.0);
            pin.map_id = 2;
            nav.set_pins(vec![pin], true, None);
        }

        let mk_pose = |ts: f64, wx: f64| MinimapPose {
            state: TrackerState::Tracking,
            map_id: Some(2),
            world_x: Some(wx),
            world_y: Some(0.0),
            lat: Some(0.0),
            lng: Some(wx),
            confidence: 0.9,
            timestamp: ts,
            hdr_clipped: false,
            is_underground: false,
            floor_id: None,
            floor_name: "G".to_owned(),
            camera_heading: Some(0.0),
            body_heading: Some(0.0),
            view_heading: Some(0.0),
            minimap_mode: MinimapMode::LockDirection,
            zoom_regime: ZoomRegime::OpenWorld,
            span_world: 180.0,
            map_rotation_deg: 0.0,
            match_method: "hd_sobel".to_owned(),
            reason: None,
            paimon_score: 1.0,
            sift_inliers: 0,
            zoom_tier: -1,
            cal_dx_px: 0,
            cal_dy_px: 0,
            stationary: false,
            should_broadcast_web: false,
        };

        let mut rt = LoopRuntimeState::new();
        let mut off = state.nav_hud.offscreen();
        let mut hide_mmap_overlay = || {};
        let ctx = PostTickContext {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            route_needs_mmap: false,
            overlay_mode: MMapOverlayMode::Off,
            session_rec_active: false,
            enable_ui_side_effects: true,
        };
        // Snapshot taken BEFORE /set_nav_hud { enabled: false } arrives during the in-flight tick.
        let stale_cfg_snap = state.config.read().unwrap().clone();
        assert!(stale_cfg_snap.nav_hud_enabled);

        // 1. HUD appears on screen first.
        let _ = apply_tick_output(
            &state,
            &mut rt,
            &stale_cfg_snap,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(1.0, 0.0)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.0,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        assert!(state
            .nav_hud
            .render_offscreen(&mut off, 1.0, (1920, 1080))
            .is_some());

        // 2. While a second foreground tick is in flight with stale_cfg_snap.nav_hud_enabled=true,
        //    POST /set_nav_hud { enabled: false } completes and returns 200.
        let res = state.set_nav_hud(&json!({ "enabled": false })).unwrap();
        assert_eq!(res["nav_hud_enabled"], false);

        // 3. The in-flight tick finishes with stale_cfg_snap (changed pose so HudSig differs!).
        //    It MUST NOT resurrect the Mini-HUD!
        let _ = apply_tick_output(
            &state,
            &mut rt,
            &stale_cfg_snap,
            &ctx,
            TickOutput {
                mode: TickMode::Minimap,
                full_frame: None,
                map_pre_state: None,
                step_res: None,
                pose: Some(mk_pose(1.05, 3.0)),
                view: None,
                overlay_capture_safe: false,
                tick_ts: 1.05,
                session_frame: None,
                session_capture_path: None,
                active_gamepad_hud: Some(false),
            },
            None,
            &mut hide_mmap_overlay,
        );
        assert!(
            state
                .nav_hud
                .render_offscreen(&mut off, 1.1, (1920, 1080))
                .is_none(),
            "stale in-flight tick must NOT resurrect Mini-HUD after /set_nav_hud(false)"
        );
        assert!(
            !rt.nav_hud_visible(),
            "rt.nav_hud_visible must be cleared when nav_hud_enabled is false"
        );
        assert!(
            state.nav_hud.wait_until_render(Duration::from_secs(2), || !state.nav_hud.is_visible()),
            "Win32 Mini-HUD window must stay hidden after stale tick"
        );

        // 4. Unfocused branch when browser takes focus while game stays visible on a second monitor:
        //    with nav_hud_enabled=false and radar active, keep_nav_hud must be false while keep_radar stays true.
        let (keep_nav, keep_radar) = unfocused_overlay_keep_flags(true, false, false, true, false, true, true);
        assert!(!keep_nav, "unfocused branch must NOT keep disabled Mini-HUD");
        assert!(keep_radar, "unfocused branch must still keep enabled Radar");
        // Even with stale cfg_snap.nav_hud_enabled=true, live user_enabled=false must drop keep_nav_hud.
        let (keep_nav_stale, _) = unfocused_overlay_keep_flags(true, true, false, true, false, true, false);
        assert!(!keep_nav_stale, "unfocused branch must respect live nav_hud user_enabled=false");
        sync_unfocused_overlays(&mut rt, &state, keep_nav_stale, false);
        assert!(!rt.nav_hud_visible());

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
