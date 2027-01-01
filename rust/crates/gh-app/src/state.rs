//! Shared runtime state and cross-subsystem actions for `gh-app`.

use crate::capture_backend::FrameCapturer;
use crate::diagnostics::{DiagnosticManager, MinimapPreLostRingBuffer, RuntimeEventRing};
use crate::minimap_recorder::MinimapRecorder;
use crate::session_recorder::{NavFrameSnapshot, SessionRecorder, snapshot_nav_state};
use crate::updater::AppUpdater;
use crate::mmap_guide::{
    FallbackInput, GuideInput, SINGLE_PIN_MMAP_DISTANCE_M, build_single_pin_route_doc,
    compute_fallback_scene, compute_guide_scene, section_area_name,
};
use crate::mmap_view::MMapViewEngine;
use gh_core::atomic_io::{create_dir_all_no_reparse, ensure_no_reparse_in_path};
use gh_core::config::{AppConfig, AudioCue, VALID_GUIDE_SOURCES, VALID_MMAP_OVERLAY_MODES};
use gh_core::frame::RectI32;
use gh_core::gamepad::{
    GAMEPAD_ACTION_NAMES, GamepadGlyphStyle, format_gamepad_combo_display,
    safe_default_gamepad_bindings,
};
use gh_core::i18n::{get_language, set_language, t, t_lang};
use gh_core::local_pins::LocalFilterState;
use gh_core::map_bridge::PerMapAffineRegistry;
use gh_core::multimap::MultimapDb;
use gh_core::nav_controller::{
    FloorResolver, InitialNavControllerState, NavPin, NavigationController, RouteSectionStepResult,
    effective_localized_label_for_pin, resolve_localized_pin_name,
};
use gh_core::paths::AppPaths;
use gh_core::protocol::format_hotkey_display_name;
use gh_core::route_doc::{
    BuildRouteFromPinsOptions, PersistedRouteState, RouteDocument, RoutePinInput, RouteStopKind,
    SavedRouteMeta, build_route_doc_from_pins, delete_saved_route, list_saved_routes,
    load_persisted_route_state, load_saved_route, merge_route_documents, migrate_legacy_routes_dir,
    parse_hoyolab_route_share_url, parse_route_auto, save_persisted_route_state,
    save_route_to_library,
};
use gh_core::sync_journal::{
    AccountKey, PinOpAction, SyncJournalStore, SyncProvider, validate_pin_id,
};
use gh_core::traits::{ConflictAdvisor, ServerCallbacks};
use gh_core::{CoreError, CoreResult, DEFAULT_SYNC_HOST};
use gh_cv::locator::{LocateResult, MapLocator};
use gh_cv::map_state::{MapScreenStateMachine, MapState};
use gh_cv::minimap_tracker::HybridMinimapTracker;
use gh_cv::view_tracker::ViewTransform;
use gh_hud::mmap_overlay::{
    MMapGuideScene, MMapOverlayController, MMapOverlayMode, parse_hex_rgba,
};
use gh_hud::nav_hud::{
    GuideVideoControlAction, GuideVideoHudState, HudPalette, NavMiniHud, PositionMode,
};
use gh_hud::radar_map::{
    DEFAULT_RADAR_ROUTE_COLOR, RadarAssetSource, RadarEditPlaceholder, RadarMapController,
    RadarPin, RadarRouteLeg, RadarScene, RadarStreamerMarker, RadarTargetHint,
    parse_radar_pins_payload,
};
use gh_hud::toast::{HudToastOverlay, ToastKind};
use gh_net::community_guide::{CommunitySource, text_for_hud_lang};
use gh_net::community_routes::{
    CommunityCatalogRequest, CommunityDownloadProgress, CommunityDownloadRequest,
    CommunityPreviewRequest, DownloadProgressRegistry, download_community_route_detailed,
    enrich_route_doc_guide_pins, enrich_route_doc_guide_pins_cached_only,
    fetch_community_catalog, localize_bettergi_stop_texts, preview_community_pack_with_db,
    route_doc_needs_guide_enrichment,
};
use gh_net::guide_video::{
    GuideVideoFrameMeta, KongyingVideoIndex, VerifiedVideoUrl, decode_guide_video_jpeg,
    decode_video_follow_jpeg_bgr, parse_verified_video_url,
};
use gh_net::hd_assets::{HoyolabHdTileProvider, UndergroundOverlayProvider};
use gh_net::lan_companion::LanCompanionServer;
use gh_net::local_catalog::LocalCatalogManager;
use gh_net::pin_guide::{
    HoYoLABLabelCatalog, NextSuggestion, PinGuide, PinGuideFetcher, PinIconCache, clean_guide_text,
    hoyolab_lang_tag,
};
use gh_net::sync_server::{HOTKEY_ACTIONS, SyncServer};
use gh_win32::audio::AudioFeedback;
use gh_win32::capture::WindowFinder;
use gh_win32::game_settings::UipiStatus;
use gh_win32::gamepad::GamepadManager;
use gh_win32::hotkey::UnifiedHotkeyManager;
use gh_win32::hotkey_conflicts::HotkeyConflictAdvisor;
use gh_win32::locale::Win32LocaleProvider;
use gh_win32::switcher::WindowSwitcher;
use gh_win32::tray::{SystemTrayApp, TrayState};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub const WINDOW_TITLES: [&str; 2] = ["Genshin Impact", "原神"];
pub const NAV_MARK_CONFIRM_DIST_M: f64 = 25.0;
/// Minimum pause after arming a far-pin confirmation so rapid multi-taps cannot auto-confirm.
pub const NAV_MARK_CONFIRM_MIN_DELAY_SECS: f64 = 0.5;

/// Hotkey actions whose handlers are pure app-state changes safe to dispatch during offline replay.
/// Excludes `sync` (real game window capture), `switch` (real window focus), and `debug` (writes a
/// diagnostic bundle).
pub const REPLAY_DISPATCHABLE_HOTKEYS: &[&str] = &[
    "nav_next",
    "nav_unlock",
    "nav_detour",
    "nav_floor",
    "world_map_toggle",
    "nav_guide",
    "nav_layout",
    "nav_toggle",
    "nav_mark",
    "nav_undo",
    "radar_toggle",
    "route_prev",
    "route_next",
    "route_stop",
];

pub fn is_replay_dispatchable_hotkey(action: &str) -> bool {
    REPLAY_DISPATCHABLE_HOTKEYS.contains(&action)
}

/// Copies a loaded guide onto its pin. A community suggestion replaces the pin's text and image
/// outright (stepping to the next suggestion must swap them); other guides only fill gaps, so
/// the image the map sent is kept.
pub fn merge_guide_into_pin(pin: &mut NavPin, guide: &PinGuide) {
    if guide.suggestion.is_some() {
        pin.description = guide.description.clone();
        pin.image_url = guide.image_url.clone();
        return;
    }
    if !guide.description.is_empty() {
        pin.description = guide.description.clone();
    }
    if !guide.image_url.is_empty() && pin.image_url.is_empty() {
        pin.image_url = guide.image_url.clone();
    }
}

/// Toast title, detail, kind and chime for a finished diagnostic capture (`handle_debug_action`).
/// A bundle with a folder name was saved; anything else (`{"success": false, "error": ..}`) failed.
pub fn diagnostic_toast_content(bundle: &Value) -> (String, String, ToastKind, &'static str) {
    let folder = bundle.get("folder_name").and_then(Value::as_str).unwrap_or("").trim();
    let failed = bundle.get("success").and_then(Value::as_bool) == Some(false);
    if !folder.is_empty() && !failed {
        (
            t("toast.diagnostic_saved", &[("folder", folder)]),
            t("toast.diagnostic_saved_detail", &[]),
            ToastKind::Success,
            "success",
        )
    } else {
        let error = bundle.get("error").and_then(Value::as_str).unwrap_or("").trim();
        (
            t("toast.diagnostic_failed", &[("error", error)]),
            String::new(),
            ToastKind::Error,
            "error",
        )
    }
}

/// Shared production hotkey dispatcher invoked by both live `GenshinHelper.exe` and `gh-sim` replay.
pub fn dispatch_hotkey_action(state: &Arc<AppState>, action: &str) {
    match action {
        "debug" => {
            let _ = state.handle_debug_action("hotkey_debug", "", true);
        }
        "switch" => state.handle_switch_hotkey(),
        "nav_mark" => state.handle_nav_mark_hotkey(),
        "nav_undo" => state.handle_nav_undo_hotkey(),
        "nav_guide" => state.handle_nav_guide_hotkey(),
        "nav_guide_next" => state.handle_nav_guide_next_hotkey(),
        "nav_next" => state.handle_nav_next_hotkey(),
        "nav_layout" => state.handle_nav_layout_hotkey(),
        "nav_toggle" => state.handle_nav_toggle_hotkey(),
        "nav_unlock" => state.handle_nav_unlock_hotkey(),
        "nav_detour" => state.handle_nav_detour_hotkey(),
        "nav_floor" => state.handle_nav_floor_hotkey(),
        "world_map_toggle" => state.handle_world_map_toggle_hotkey(),
        "radar_toggle" => state.handle_radar_toggle_hotkey(),
        "route_prev" => state.handle_route_prev_hotkey(),
        "route_next" => state.handle_route_next_hotkey(),
        "route_stop" => state.handle_route_stop_hotkey(),
        "edit_mode_cancel" => state.handle_edit_mode_cancel(),
        _ => {}
    }
}

#[derive(Debug, Clone, Default)]
pub struct GameState {
    pub hwnd: Option<isize>,
    pub rect: Option<RectI32>,
    pub last_pos: Option<Value>,
    pub last_pos_at: Option<Instant>,
    pub uipi_status: Option<UipiStatus>,
}

/// Where `cmd_seq` starts in this run. The extension drops a command whose `cmd_seq` is not above the
/// last one it saw, and it keeps running while the app restarts, so every run must start higher.
pub fn initial_video_follow_cmd_seq() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

/// Lazy opt-in runtime for Video Follow-Play (strict zero-overhead when `video_follow_enabled == false`).
pub struct VideoFollowRuntime {
    pub engine: gh_core::follow_play::FollowPlayEngine,
    pub tracker: Option<HybridMinimapTracker>,
    pub active_tab_id: u64,
    pub active_map_id: i32,
    pub owner_browser_id: Option<String>,
    pub owner_last_seen_s: f64,
    pub owner_verified: bool,
    pub lost_streak: u32,
    pub last_cooldown_s: u8,
    pub last_span_world: f64,
    pub last_tp_hint: Option<String>,
    pub last_web_broadcast_s: f64,
    pub last_broadcast_active: bool,
    pub last_video_telemetry: Option<gh_core::follow_play::FollowPlayVideoTelemetry>,
}

impl Default for VideoFollowRuntime {
    fn default() -> Self {
        Self {
            engine: gh_core::follow_play::FollowPlayEngine::default(),
            tracker: None,
            active_tab_id: 0,
            active_map_id: 2,
            owner_browser_id: None,
            owner_last_seen_s: 0.0,
            owner_verified: false,
            lost_streak: 0,
            last_cooldown_s: 0,
            last_span_world: 315.0,
            last_tp_hint: None,
            last_web_broadcast_s: -10.0,
            last_broadcast_active: false,
            last_video_telemetry: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RouteState {
    pub legs: Vec<Value>,
    pub legs_gen: u64,
    pub last_route: Option<Value>,
    pub active_library_filename: Option<String>,
    pub active_route_key: Option<String>,
    pub persisted_state: PersistedRouteState,
    pub download_progress: DownloadProgressRegistry,
    pub guide_enrich_inflight_maps: HashSet<i32>,
}

/// Compact runtime navigation diagnostics captured in `AppState` on tracking ticks so
/// `serde_json::Value` formatting and `nearby_snapshot` sorting happen lazily on `Alt+F12`.
#[derive(Debug, Clone)]
pub struct NavDiagSnapshot {
    pub state: gh_core::nav_controller::NavState,
    pub target_pin: Option<NavPin>,
    pub distance_m: f64,
    pub bearing_deg: Option<f64>,
    pub delta_deg: Option<f64>,
    pub route_mode: gh_core::nav_controller::NavRouteMode,
    pub floor_mismatch: bool,
    pub remaining_count: usize,
    pub player_lat: f64,
    pub player_lng: f64,
    pub player_map_id: i32,
    pub player_floor_id: Option<i32>,
    pub player_floor_name: String,
    pub player_is_underground: bool,
    pub view_heading: Option<f64>,
    pub camera_heading: Option<f64>,
    pub body_heading: Option<f64>,
    pub used_heading: Option<f64>,
    pub hud_visible: bool,
    pub lang: String,
}

#[derive(Debug, Clone)]
pub struct CachedHudLabels {
    pub lang: String,
    pub mark: String,
    pub guide: String,
    pub layout: String,
    pub guide_next: String,
    pub radar_edit_hint: String,
}

#[derive(Clone)]
pub struct CachedRadarOverlay {
    pub map_id: i32,
    pub nav_sig: (u64, usize, usize, usize),
    pub radar_pins_gen: u64,
    pub legs_gen: u64,
    pub pins: Arc<Vec<RadarPin>>,
    pub excluded_ids: Arc<HashSet<String>>,
    pub focus_keys: Arc<HashSet<String>>,
    pub target: Option<RadarTargetHint>,
    pub route_anchor: Option<RadarTargetHint>,
    pub route_legs: Arc<Vec<RadarRouteLeg>>,
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default)]
pub struct NavMarkConfirm {
    pub pin_id: Option<String>,
    pub armed_at: Option<f64>,
    pub until: Option<f64>,
}

/// Runtime state for the opt-in in-game Pin Video Guide (`Alt+H`).
#[derive(Debug, Default)]
pub struct GuideVideoRuntimeState {
    pub next_session_id: u64,
    pub active_session_id: u64,
    pub active_pin_id: Option<String>,
    pub active_video: Option<VerifiedVideoUrl>,
    /// Pin ID whose user explicitly stepped from Video to Official/Community Images (`Alt+N` or `[Ảnh]`).
    /// Cleared on Guide close or target switch so subsequent `Alt+N` cycles images only.
    pub image_only_pin_id: Option<String>,
    /// Rate-limit stamp for loopback video frames (prevents redundant JPEG decodes on bursts).
    pub last_frame_at: Option<Instant>,
    /// Guards background Kongying video catalog hydration to at most 1 task per `map_id`.
    pub kongying_fetching_maps: HashSet<i32>,
    /// Last failed hydration per map, so an offline PC does not retry on every pin.
    pub kongying_failed_at: BTreeMap<i32, Instant>,
    /// Hotkeys run on plain threads, so background work needs the app's runtime from here.
    pub runtime: Option<tokio::runtime::Handle>,
    /// A browser answered that the user has not allowed the video site yet.
    pub no_permission: bool,
    /// When the last video was put away; the browser keeps its player for a while after that.
    pub last_watched_at: Option<Instant>,
    /// Video URL last handed to that waiting player.
    pub preloaded_url: Option<String>,
    pub playback: Option<VideoPlaybackStats>,
}

/// How one video session went. The last ones are kept in `cache/guide_video_stats.json`, so a
/// stutter can be traced to the site, the browser or the HUD without a bug report.
#[derive(Debug, Clone)]
pub struct VideoPlaybackStats {
    provider: &'static str,
    opened_at: Instant,
    first_picture_ms: Option<u64>,
    last_picture_at: Option<Instant>,
    pictures: u32,
    gaps_over_100ms: u32,
    longest_gap_ms: u64,
    longest_page_block_ms: f64,
    least_buffer_s: f64,
}

impl VideoPlaybackStats {
    fn new(provider: &'static str) -> Self {
        Self {
            provider,
            opened_at: Instant::now(),
            first_picture_ms: None,
            last_picture_at: None,
            pictures: 0,
            gaps_over_100ms: 0,
            longest_gap_ms: 0,
            longest_page_block_ms: 0.0,
            least_buffer_s: f64::INFINITY,
        }
    }

    fn on_frame(&mut self, meta: &GuideVideoFrameMeta, has_picture: bool, now: Instant) {
        if meta.paused {
            self.last_picture_at = None;
            return;
        }
        if !has_picture {
            return;
        }
        self.pictures += 1;
        self.least_buffer_s = self.least_buffer_s.min(meta.buffer_s);
        match self.last_picture_at {
            None => {
                let ms = now.saturating_duration_since(self.opened_at).as_millis() as u64;
                self.first_picture_ms.get_or_insert(ms);
            }
            Some(prev) => {
                let gap = now.saturating_duration_since(prev).as_millis() as u64;
                self.gaps_over_100ms += u32::from(gap > 100);
                self.longest_gap_ms = self.longest_gap_ms.max(gap);
                self.longest_page_block_ms = self.longest_page_block_ms.max(meta.block_ms);
            }
        }
        self.last_picture_at = Some(now);
    }

    fn to_json(&self, paint_gap_ms: Option<[u64; 3]>) -> Value {
        json!({
            "ended_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            "provider": self.provider,
            "first_picture_ms": self.first_picture_ms,
            "pictures": self.pictures,
            "gaps_over_100ms": self.gaps_over_100ms,
            "longest_gap_ms": self.longest_gap_ms,
            "longest_page_block_ms": self.longest_page_block_ms,
            "least_buffer_s": self.least_buffer_s.is_finite().then_some(self.least_buffer_s),
            "paint_gap_ms": paint_gap_ms,
        })
    }
}

fn save_video_playback_stats(path: &std::path::Path, session: Value) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut sessions: Vec<Value> =
        gh_core::atomic_io::read_bytes_no_follow_bounded(path, 2 * 1024 * 1024)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
    sessions.push(session);
    let excess = sessions.len().saturating_sub(30);
    sessions.drain(..excess);
    if let Ok(bytes) = serde_json::to_vec_pretty(&sessions) {
        let _ = gh_core::atomic_io::write_bytes_atomic(path, &bytes);
    }
}

/// The extension closes an unused player after 2 minutes (`GUIDE_VIDEO_IDLE_ALARM`).
const GUIDE_VIDEO_PLAYER_KEPT: std::time::Duration = std::time::Duration::from_secs(115);
/// Another browser profile may have the permission; by then it would have answered.
const GUIDE_VIDEO_PERMISSION_WAIT: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 150 } else { 2500 });
/// No picture for this long after that: the video does not open.
const GUIDE_VIDEO_START_WAIT: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 400 } else { 13_000 });

#[derive(Debug, Clone, Default)]
pub struct FloorCycleState {
    map_id: i32,
    origin_x: f64,
    origin_y: f64,
    remaining: VecDeque<Option<i32>>,
}

/// Read-only snapshot of user-visible HUD/Radar toggle and edit-mode flags captured post-tick
/// during offline replay scenarios.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiFrameSnapshot {
    pub guide_open: bool,
    pub guide_zoomed: bool,
    pub nav_edit_mode: bool,
    pub nav_hud_enabled: bool,
    pub radar_enabled: bool,
    pub radar_active: bool,
    pub radar_edit_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalizedFloor {
    pub short: String,
    pub full: Option<String>,
}

/// Resolves display-safe floor labels (`short` for badges/HUDs, `full` for toasts/B-map headers)
/// in `lang`. When `multimap_v4.json` was hydrated in `vi-vn` only and `lang` is English without
/// an English catalog hit, this falls back to `B{n}` / `"Underground"` instead of leaking Vietnamese.
#[allow(clippy::too_many_arguments)]
pub fn localize_floor_names(
    maps_db: &MultimapDb,
    catalog: &HoYoLABLabelCatalog,
    map_id: i32,
    floor_id: Option<i32>,
    raw_short: &str,
    raw_full: Option<&str>,
    is_underground: bool,
    lang: &str,
) -> LocalizedFloor {
    let clean_raw_short = raw_short.trim();
    let clean_raw_full = raw_full
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if !is_underground {
        return LocalizedFloor {
            short: if clean_raw_short.is_empty() {
                "G".to_owned()
            } else {
                clean_raw_short.to_owned()
            },
            full: clean_raw_full,
        };
    }

    if let Some(fid) = floor_id.filter(|&f| f > 0) {
        let db_entry = maps_db.find_floor(map_id, fid);
        let explicit_short = db_entry.and_then(|(_, fl)| fl.explicit_short());
        let loc_full = catalog
            .get_floor_name(map_id, fid, Some(lang))
            .or_else(|| {
                db_entry.and_then(|(_, fl)| fl.localized_floor_name(lang).map(str::to_owned))
            });
        if let Some(name) = loc_full {
            let short = explicit_short.unwrap_or_else(|| name.clone());
            return LocalizedFloor {
                short,
                full: Some(name),
            };
        }
        if let Some((f_idx, _)) = db_entry {
            let short = explicit_short
                .clone()
                .unwrap_or_else(|| format!("B{}", f_idx + 1));
            let full = explicit_short
                .or_else(|| Some(t_lang("hud.floor.underground_generic", Some(lang), &[])));
            return LocalizedFloor { short, full };
        }
    }

    LocalizedFloor {
        short: if clean_raw_short.is_empty() {
            "B1".to_owned()
        } else {
            clean_raw_short.to_owned()
        },
        full: clean_raw_full,
    }
}

pub fn localize_area_name(
    maps_db: &MultimapDb,
    catalog: &HoYoLABLabelCatalog,
    map_id: i32,
    area_id: Option<i32>,
    raw_area_name: Option<&str>,
    lang: &str,
) -> Option<String> {
    let raw_trimmed = raw_area_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(aid) = area_id.filter(|&a| a > 0) {
        return catalog
            .get_cached_area_name(map_id, aid, Some(lang))
            .or_else(|| {
                maps_db
                    .area_entry(map_id, aid)
                    .and_then(|a| a.localized_name(lang).map(str::to_owned))
            })
            .or_else(|| HoYoLABLabelCatalog::known_area_name(aid, Some(lang)).map(str::to_owned))
            .or(raw_trimmed);
    }
    raw_trimmed
}

pub fn localize_locate_payload(
    payload: &mut Map<String, Value>,
    res: &LocateResult,
    maps_db: &MultimapDb,
    catalog: &HoYoLABLabelCatalog,
    lang: &str,
) {
    let mid = res.map_id.unwrap_or(2);
    let loc_map =
        HoYoLABLabelCatalog::get_map_name(mid, Some(lang), res.map_name.as_deref().unwrap_or(""));
    payload.insert("map_name".to_owned(), Value::String(loc_map));

    if let Some(area) = localize_area_name(
        maps_db,
        catalog,
        mid,
        res.area_id,
        res.area_name.as_deref(),
        lang,
    ) {
        payload.insert("area_name".to_owned(), Value::String(area));
    }

    if res.is_underground {
        let loc = localize_floor_names(
            maps_db,
            catalog,
            mid,
            res.floor_id,
            &res.floor_short,
            res.hoyolab_floor_name.as_deref(),
            true,
            lang,
        );
        payload.insert("floor_short".to_owned(), Value::String(loc.short.clone()));
        payload.insert("floor_name".to_owned(), Value::String(loc.short));
        if let Some(ref hf_loc) = loc.full {
            payload.insert(
                "hoyolab_floor_name".to_owned(),
                Value::String(hf_loc.clone()),
            );
            if let (Some(orig_hf), Some(orig_grp)) = (
                res.hoyolab_floor_name.as_deref(),
                res.group_name.as_deref(),
            ) && !orig_hf.is_empty()
                && orig_grp == orig_hf
            {
                payload.insert("group_name".to_owned(), Value::String(hf_loc.clone()));
            }
        } else {
            payload.insert("hoyolab_floor_name".to_owned(), Value::Null);
        }
    }
}

pub struct AppFloorResolver {
    pub locator: Option<Arc<MapLocator>>,
    pub maps_db: Arc<MultimapDb>,
    pub label_catalog: HoYoLABLabelCatalog,
}

impl FloorResolver for AppFloorResolver {
    fn infer_unique_underground_floor(
        &self,
        map_id: i32,
        lat: f64,
        lng: f64,
    ) -> Option<(String, String)> {
        let (fid_str, raw_lbl) = if let Some(loc) = &self.locator {
            loc.infer_unique_underground_floor(map_id, lat, lng, 15.0)?
        } else {
            let (fid, lbl) = self
                .maps_db
                .infer_unique_underground_floor(map_id, lat, lng, 15.0)?;
            (fid.to_string(), lbl)
        };
        if let Ok(fid) = fid_str.trim().parse::<i32>()
            && fid > 0
        {
            let lang = get_language();
            let loc = localize_floor_names(
                &self.maps_db,
                &self.label_catalog,
                map_id,
                Some(fid),
                &raw_lbl,
                None,
                true,
                &lang,
            );
            return Some((fid_str, loc.short));
        }
        Some((fid_str, raw_lbl))
    }

    fn resolve_floor_label(&self, map_id: i32, floor_id: &str) -> Option<String> {
        let raw_lbl = if let Some(loc) = &self.locator {
            loc.resolve_floor_label_str(map_id, floor_id)
        } else {
            let fid: i32 = floor_id.trim().parse().ok()?;
            self.maps_db.resolve_floor_label(map_id, fid)?
        };
        if let Ok(fid) = floor_id.trim().parse::<i32>()
            && fid > 0
            && map_id > 0
            && self.maps_db.map(map_id).is_some()
            && (self.maps_db.find_floor(map_id, fid).is_some()
                || self
                    .label_catalog
                    .get_floor_name(map_id, fid, Some(&get_language()))
                    .is_some())
        {
            let lang = get_language();
            let loc = localize_floor_names(
                &self.maps_db,
                &self.label_catalog,
                map_id,
                Some(fid),
                &raw_lbl,
                None,
                true,
                &lang,
            );
            if !loc.short.is_empty() {
                return Some(loc.short);
            }
        }
        if raw_lbl.is_empty() {
            None
        } else {
            Some(raw_lbl)
        }
    }
}

pub fn json_truthy(v: Option<&Value>, default: bool) -> bool {
    match v {
        None => default,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn json_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

pub fn json_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub fn json_str_trimmed(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn get_hotkey_field(cfg: &AppConfig, action: &str) -> String {
    match action {
        "debug" => cfg.hotkey_debug.clone(),
        "switch" => cfg.hotkey_switch.clone(),
        "nav_mark" => cfg.hotkey_nav_mark.clone(),
        "nav_undo" => cfg.hotkey_nav_undo.clone(),
        "nav_guide" => cfg.hotkey_nav_guide.clone(),
        "nav_guide_next" => cfg.hotkey_nav_guide_next.clone(),
        "nav_next" => cfg.hotkey_nav_next.clone(),
        "nav_layout" => cfg.hotkey_nav_layout.clone(),
        "nav_toggle" => cfg.hotkey_nav_toggle.clone(),
        "nav_unlock" => cfg.hotkey_nav_unlock.clone(),
        "nav_detour" => cfg.hotkey_nav_detour.clone(),
        "nav_floor" => cfg.hotkey_nav_floor.clone(),
        "world_map_toggle" => cfg.hotkey_world_map_toggle.clone(),
        "radar_toggle" => cfg.hotkey_radar_toggle.clone(),
        "route_prev" => cfg.hotkey_route_prev.clone(),
        "route_next" => cfg.hotkey_route_next.clone(),
        "route_stop" => cfg.hotkey_route_stop.clone(),
        _ => String::new(),
    }
}

pub fn set_hotkey_field(cfg: &mut AppConfig, action: &str, new_hk: &str) -> bool {
    let norm = new_hk.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return false;
    }
    match action {
        "debug" => cfg.hotkey_debug = norm,
        "switch" => cfg.hotkey_switch = norm,
        "nav_mark" => cfg.hotkey_nav_mark = norm,
        "nav_undo" => cfg.hotkey_nav_undo = norm,
        "nav_guide" => cfg.hotkey_nav_guide = norm,
        "nav_guide_next" => cfg.hotkey_nav_guide_next = norm,
        "nav_next" => cfg.hotkey_nav_next = norm,
        "nav_layout" => cfg.hotkey_nav_layout = norm,
        "nav_toggle" => cfg.hotkey_nav_toggle = norm,
        "nav_unlock" => cfg.hotkey_nav_unlock = norm,
        "nav_detour" => cfg.hotkey_nav_detour = norm,
        "nav_floor" => cfg.hotkey_nav_floor = norm,
        "world_map_toggle" => cfg.hotkey_world_map_toggle = norm,
        "radar_toggle" => cfg.hotkey_radar_toggle = norm,
        "route_prev" => cfg.hotkey_route_prev = norm,
        "route_next" => cfg.hotkey_route_next = norm,
        "route_stop" => cfg.hotkey_route_stop = norm,
        _ => return false,
    }
    true
}

pub fn read_config_file_stamp(path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    Some((mtime, meta.len()))
}

/// Lock-free foreground/suppression state read synchronously inside `WH_KEYBOARD_LL`.
/// Zero locks or heap allocations so OS hook callbacks never risk `LowLevelHooksTimeout`.
#[derive(Debug, Default)]
pub struct HotkeySuppressContext {
    suppress_enabled: AtomicBool,
    game_hwnd: AtomicIsize,
    nav_hud_hwnd: AtomicIsize,
    radar_hwnd: AtomicIsize,
    world_map_hwnd: AtomicIsize,
}

impl HotkeySuppressContext {
    pub fn new(suppress_enabled: bool) -> Self {
        Self {
            suppress_enabled: AtomicBool::new(suppress_enabled),
            game_hwnd: AtomicIsize::new(0),
            nav_hud_hwnd: AtomicIsize::new(0),
            radar_hwnd: AtomicIsize::new(0),
            world_map_hwnd: AtomicIsize::new(0),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.suppress_enabled.store(enabled, Ordering::Release);
    }

    pub fn is_enabled(&self) -> bool {
        self.suppress_enabled.load(Ordering::Acquire)
    }

    pub fn set_game_hwnd(&self, hwnd: Option<isize>) {
        self.game_hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
    }

    pub fn set_nav_hud_hwnd(&self, hwnd: Option<isize>) {
        self.nav_hud_hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
    }

    pub fn set_radar_hwnd(&self, hwnd: Option<isize>) {
        self.radar_hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
    }

    pub fn set_world_map_hwnd(&self, hwnd: Option<isize>) {
        self.world_map_hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
    }

    pub fn should_suppress(&self) -> bool {
        if !self.suppress_enabled.load(Ordering::Acquire) {
            return false;
        }
        let fg = WindowFinder::foreground_window();
        if fg == 0 {
            return false;
        }
        let game = self.game_hwnd.load(Ordering::Acquire);
        let hud = self.nav_hud_hwnd.load(Ordering::Acquire);
        let radar = self.radar_hwnd.load(Ordering::Acquire);
        let wm = self.world_map_hwnd.load(Ordering::Acquire);
        (game != 0 && fg == game)
            || (hud != 0 && fg == hud)
            || (radar != 0 && fg == radar)
            || (wm != 0 && fg == wm)
    }
}

/// Lock-free tracking loop latency & capture backend counters for diagnostics.
#[derive(Debug, Default)]
pub struct TrackingPerfCounters {
    pub tick_count: AtomicU64,
    pub slow_tick_count: AtomicU64,
    pub max_tick_ms_x10: AtomicU64,
    pub last_tick_uptime_ms: AtomicU64,
    pub cutscene_pause_count: AtomicU64,
    pub last_capture_path_code: std::sync::atomic::AtomicU8,
}

impl TrackingPerfCounters {
    fn encode_capture_path(path: Option<&str>) -> u8 {
        match path {
            Some("gdi") => 1,
            Some("wgc_hdr") => 2,
            Some("wgc_window") => 3,
            _ => 0,
        }
    }

    const fn decode_capture_path(code: u8) -> &'static str {
        match code {
            1 => "gdi",
            2 => "wgc_hdr",
            3 => "wgc_window",
            _ => "none",
        }
    }

    pub fn record_tick(&self, elapsed_ms: f64, uptime_ms: u64, capture_path: Option<&str>) {
        self.tick_count.fetch_add(1, Ordering::Relaxed);
        self.last_tick_uptime_ms.store(uptime_ms, Ordering::Relaxed);
        if elapsed_ms.is_finite() && elapsed_ms > 50.0 {
            self.slow_tick_count.fetch_add(1, Ordering::Relaxed);
        }
        if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
            let scaled = (elapsed_ms * 10.0).round().clamp(0.0, u64::MAX as f64) as u64;
            let _ = self
                .max_tick_ms_x10
                .fetch_max(scaled, Ordering::Relaxed);
        }
        let code = Self::encode_capture_path(capture_path);
        if code != 0 {
            self.last_capture_path_code.store(code, Ordering::Relaxed);
        }
    }

    pub fn record_cutscene_pause(&self) {
        self.cutscene_pause_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self, now_uptime_ms: u64) -> Value {
        let last_ms = self.last_tick_uptime_ms.load(Ordering::Relaxed);
        let last_tick_age_ms = if last_ms == 0 {
            None
        } else {
            Some(now_uptime_ms.saturating_sub(last_ms))
        };
        let max_ms = self.max_tick_ms_x10.load(Ordering::Relaxed) as f64 / 10.0;
        let path_code = self.last_capture_path_code.load(Ordering::Relaxed);
        json!({
            "tick_count": self.tick_count.load(Ordering::Relaxed),
            "slow_tick_count_gt50ms": self.slow_tick_count.load(Ordering::Relaxed),
            "max_tick_ms": max_ms,
            "last_tick_age_ms": last_tick_age_ms,
            "cutscene_pause_count": self.cutscene_pause_count.load(Ordering::Relaxed),
            "last_capture_path": Self::decode_capture_path(path_code),
        })
    }
}

/// Fresh authoritative unmarked-pin coverage disc from the most recent `POST /nearby_pins`.
/// Used to reconcile `radar_pins` when `/lan_pins` lags, is throttled/deduped, or carries
/// stale `marked = 0` flags for pins already marked on the web map.
#[derive(Debug, Clone)]
pub struct RadarNearbyCoverage {
    pub map_id: i32,
    pub lat: f64,
    pub lng: f64,
    pub radius: f64,
    pub live_ids: HashSet<String>,
    pub received_at: Instant,
}

const RADAR_NEARBY_COVERAGE_INSIDE_FACTOR: f64 = 0.95;
const RADAR_NEARBY_COVERAGE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const NEARBY_PINS_QUERY_LIMIT: usize = 40;

#[derive(Clone)]
pub struct LiveMapAssets {
    pub locator: Option<Arc<MapLocator>>,
    pub maps_db: Arc<MultimapDb>,
    pub hd_provider: Arc<HoyolabHdTileProvider>,
    pub ug_provider: Arc<UndergroundOverlayProvider>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ForeignWebCategoryMeta {
    pub name: String,
    pub total_count: u32,
    pub collected_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ForeignWebMapMeta {
    pub total_visible: u32,
    pub marked_visible: u32,
    #[serde(default)]
    pub categories: Vec<ForeignWebCategoryMeta>,
    #[serde(default)]
    pub explicitly_empty: bool,
}

impl ForeignWebMapMeta {
    pub fn from_pins(pins: &[RadarPin], explicitly_empty: bool) -> Self {
        let mut by_cat: std::collections::HashMap<&str, (usize, u32, u32)> =
            std::collections::HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut marked_visible = 0u32;
        for p in pins {
            if p.marked {
                marked_visible = marked_visible.saturating_add(1);
            }
            let cname = if p.category.trim().is_empty() {
                "Pin"
            } else {
                p.category.trim()
            };
            if let Some(entry) = by_cat.get_mut(cname) {
                entry.1 = entry.1.saturating_add(1);
                if p.marked {
                    entry.2 = entry.2.saturating_add(1);
                }
            } else {
                let idx = order.len();
                order.push(cname.to_owned());
                by_cat.insert(cname, (idx, 1, u32::from(p.marked)));
            }
        }
        let mut categories: Vec<ForeignWebCategoryMeta> = order
            .into_iter()
            .filter_map(|name| {
                let &(_, tot, col) = by_cat.get(name.as_str())?;
                Some(ForeignWebCategoryMeta {
                    name,
                    total_count: tot,
                    collected_count: col,
                })
            })
            .collect();
        categories.sort_by(|a, b| {
            b.total_count
                .cmp(&a.total_count)
                .then_with(|| a.name.cmp(&b.name))
        });
        Self {
            total_visible: pins.len().min(u32::MAX as usize) as u32,
            marked_visible,
            categories,
            explicitly_empty: explicitly_empty && pins.is_empty(),
        }
    }

    pub fn from_payload(obj: &Map<String, Value>, pins: &[RadarPin]) -> Self {
        let mut pin_cat_counts: std::collections::HashMap<String, (u32, u32)> =
            std::collections::HashMap::new();
        let mut pin_marked = 0u32;
        for p in pins {
            if p.marked {
                pin_marked = pin_marked.saturating_add(1);
            }
            let key = p.category.trim().to_owned();
            if !key.is_empty() {
                let e = pin_cat_counts.entry(key).or_insert((0, 0));
                e.0 = e.0.saturating_add(1);
                if p.marked {
                    e.1 = e.1.saturating_add(1);
                }
            }
        }
        let mut categories: Vec<ForeignWebCategoryMeta> = Vec::new();
        if let Some(cats) = obj.get("categories").and_then(Value::as_array) {
            for c in cats.iter().take(256) {
                let Some(name) = c
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let fallback = pin_cat_counts.get(name).copied().unwrap_or((0, 0));
                let tot = json_i64(c.get("count"))
                    .filter(|&n| n >= 0)
                    .map(|n| n.min(i64::from(u32::MAX)) as u32)
                    .unwrap_or(fallback.0);
                let col = json_i64(c.get("marked_count"))
                    .filter(|&n| n >= 0)
                    .map(|n| n.min(i64::from(u32::MAX)) as u32)
                    .unwrap_or(fallback.1)
                    .min(tot);
                categories.push(ForeignWebCategoryMeta {
                    name: name.to_owned(),
                    total_count: tot,
                    collected_count: col,
                });
            }
        }
        let pins_explicitly_empty = obj
            .get("pins")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty);
        if categories.is_empty() && !pins.is_empty() {
            return Self::from_pins(pins, false);
        }
        let cat_tot_sum: u32 = categories
            .iter()
            .fold(0u32, |acc, c| acc.saturating_add(c.total_count));
        let cat_col_sum: u32 = categories
            .iter()
            .fold(0u32, |acc, c| acc.saturating_add(c.collected_count));
        let total_visible = json_i64(obj.get("total_visible"))
            .filter(|&n| n >= 0)
            .map(|n| n.min(i64::from(u32::MAX)) as u32)
            .unwrap_or_else(|| cat_tot_sum.max(pins.len().min(u32::MAX as usize) as u32));
        let marked_visible = json_i64(obj.get("marked_visible"))
            .filter(|&n| n >= 0)
            .map(|n| n.min(i64::from(u32::MAX)) as u32)
            .unwrap_or_else(|| cat_col_sum.max(pin_marked))
            .min(total_visible);
        Self {
            total_visible,
            marked_visible,
            categories,
            explicitly_empty: pins_explicitly_empty && total_visible == 0,
        }
    }
}

/// Tracks the active owner Web Map tab's enabled pin filters & foreign-provider metadata per `map_id`.
/// Strictly bound to `(owner_tab_id, provider)` so background tabs, other map providers, or
/// cross-map tabs can NEVER clobber or bleed into the active map.
#[derive(Debug, Clone)]
pub struct LiveWebFilterState {
    pub owner_tab_id: Option<String>,
    pub provider: String,
    pub filters_by_map: std::collections::HashMap<i32, std::collections::BTreeSet<u32>>,
    pub web_filter_hash_by_map: std::collections::HashMap<i32, u64>,
    pub local_override_by_map: std::collections::HashMap<i32, std::collections::BTreeSet<u32>>,
    pub foreign_meta_by_map: std::collections::HashMap<i32, ForeignWebMapMeta>,
    pub active_area_id: Option<i32>,
    pub last_active_map_id: Option<i32>,
    pub updated_at: Instant,
}

/// Tracks the last local pin query fed into `NavController` / `RadarPins` so stationary ticks
/// do zero work in No-Browser mode.
#[derive(Debug, Clone, Default)]
pub struct LocalPinFeedCache {
    pub last_map_id: i32,
    pub last_lat: f64,
    pub last_lng: f64,
    pub last_filter_gen: u64,
    pub last_journal_gen: u64,
    pub last_radar_on: bool,
    pub last_had_pins: bool,
    pub filter_gen: u64,
    pub journal_gen: u64,
}

#[derive(Debug, Clone)]
pub struct WmHotkeysCache {
    pub at: Instant,
    pub key_hash: u64,
    pub rows: Vec<gh_hud::world_map::HotkeyRow>,
}

#[derive(Debug, Clone, Default)]
pub struct WmRoutesRuntimeState {
    pub catalog_seq: u64,
    pub comm_packs: Vec<gh_hud::world_map::CommunityPackRow>,
    pub comm_total_count: usize,
    pub comm_has_more: bool,
    pub comm_loading: bool,
    pub comm_error: Option<String>,
    pub comm_search_hint: Option<String>,
    pub preview_seq: u64,
    pub comm_preview_loading: bool,
    pub comm_preview: Option<gh_hud::world_map::CommunityPreviewUiData>,
    pub comm_preview_error: Option<String>,
    pub comm_download_title: Option<String>,
    pub comm_download_done: usize,
    pub comm_download_total: usize,
    pub comm_download_error: Option<String>,
    pub route_export_status: Option<String>,
    pub cached_hotkeys: Option<WmHotkeysCache>,
    pub last_snapshot: Option<gh_hud::world_map::WorldMapSnapshot>,
}

pub const FOREIGN_PINS_CACHE_FILENAME: &str = "foreign_pins_cache_v1.json";
const MAX_CACHED_WEB_PINS_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHED_WEB_PINS_PER_MAP: usize = 10_000;

/// Persistent snapshot of the last pins synced from each Web Map provider (`appsample`,
/// `kongying`, `hoyolab`, `miyoushe`) per map so closing the browser or launching directly
/// into No-Browser mode preserves synced pins & progress across all 4 web maps.
type CachedWebPinsFingerprint = u64;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CachedWebPinsSnapshot {
    #[serde(default)]
    pub last_provider: String,
    #[serde(default)]
    pub by_provider: std::collections::BTreeMap<String, std::collections::BTreeMap<i32, Vec<RadarPin>>>,
    #[serde(default)]
    pub meta_by_provider:
        std::collections::BTreeMap<String, std::collections::BTreeMap<i32, ForeignWebMapMeta>>,
    #[serde(skip)]
    last_fp: std::collections::HashMap<(String, i32), CachedWebPinsFingerprint>,
}

impl CachedWebPinsSnapshot {
    pub fn load_from_disk(path: &std::path::Path) -> Self {
        let Ok(bytes) =
            gh_core::atomic_io::read_bytes_no_follow_bounded(path, MAX_CACHED_WEB_PINS_FILE_BYTES)
        else {
            return Self::default();
        };
        let Ok(mut parsed) = serde_json::from_slice::<Self>(&bytes) else {
            return Self::default();
        };
        parsed.by_provider.retain(|prov, maps| {
            matches!(prov.as_str(), "hoyolab" | "miyoushe" | "appsample" | "kongying")
                && !maps.is_empty()
        });
        parsed.meta_by_provider.retain(|prov, _| {
            matches!(prov.as_str(), "hoyolab" | "miyoushe" | "appsample" | "kongying")
        });
        for (prov, maps) in &mut parsed.by_provider {
            maps.retain(|&mid, pins| {
                LocalCatalogManager::is_allowed_map_id(mid) && !pins.is_empty()
            });
            for (&mid, pins) in maps.iter_mut() {
                pins.truncate(MAX_CACHED_WEB_PINS_PER_MAP);
                let meta = parsed
                    .meta_by_provider
                    .get(prov)
                    .and_then(|m| m.get(&mid));
                parsed
                    .last_fp
                    .insert((prov.clone(), mid), Self::fingerprint(pins, meta));
            }
        }
        parsed
    }

    fn fingerprint(
        pins: &[RadarPin],
        meta: Option<&ForeignWebMapMeta>,
    ) -> CachedWebPinsFingerprint {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        pins.len().hash(&mut h);
        for p in pins {
            p.id.hash(&mut h);
            p.marked.hash(&mut h);
            p.lat.to_bits().hash(&mut h);
            p.lng.to_bits().hash(&mut h);
            p.category.hash(&mut h);
        }
        if let Some(m) = meta {
            true.hash(&mut h);
            m.total_visible.hash(&mut h);
            m.marked_visible.hash(&mut h);
            m.explicitly_empty.hash(&mut h);
            m.categories.len().hash(&mut h);
            for c in &m.categories {
                c.name.hash(&mut h);
                c.total_count.hash(&mut h);
                c.collected_count.hash(&mut h);
            }
        } else {
            false.hash(&mut h);
        }
        h.finish()
    }

    pub fn update_provider_map(
        &mut self,
        provider: &str,
        map_id: i32,
        pins: Vec<RadarPin>,
    ) -> bool {
        self.update_provider_map_with_meta(provider, map_id, pins, None)
    }

    pub fn update_provider_map_with_meta(
        &mut self,
        provider: &str,
        map_id: i32,
        mut pins: Vec<RadarPin>,
        meta: Option<ForeignWebMapMeta>,
    ) -> bool {
        let prov = provider.trim().to_ascii_lowercase();
        if !matches!(prov.as_str(), "hoyolab" | "miyoushe" | "appsample" | "kongying")
            || !LocalCatalogManager::is_allowed_map_id(map_id)
        {
            return false;
        }
        pins.truncate(MAX_CACHED_WEB_PINS_PER_MAP);
        let fp = Self::fingerprint(&pins, meta.as_ref());
        let key = (prov.clone(), map_id);
        let provider_changed = self.last_provider != prov;
        self.last_provider = prov.clone();
        if self.last_fp.get(&key) == Some(&fp) && !provider_changed {
            return false;
        }
        self.last_fp.insert(key, fp);
        if pins.is_empty() {
            if let Some(m) = self.by_provider.get_mut(&prov) {
                m.remove(&map_id);
                if m.is_empty() {
                    self.by_provider.remove(&prov);
                }
            }
            if let Some(mm) = self.meta_by_provider.get_mut(&prov) {
                mm.remove(&map_id);
                if mm.is_empty() {
                    self.meta_by_provider.remove(&prov);
                }
            }
        } else {
            self.by_provider.entry(prov.clone()).or_default().insert(map_id, pins);
            if let Some(m) = meta {
                self.meta_by_provider.entry(prov).or_default().insert(map_id, m);
            }
        }
        true
    }

    fn infer_provider_scope<'a>(provider: Option<&'a str>, pin_id: &str) -> Option<&'a str> {
        if pin_id.starts_with("appsample:") {
            return Some("appsample");
        }
        if pin_id.starts_with("kongying:") {
            return Some("kongying");
        }
        if let Some(p) = provider {
            let p_trim = p.trim();
            if matches!(p_trim, "hoyolab" | "miyoushe" | "appsample" | "kongying") {
                return Some(p_trim);
            }
        }
        None
    }

    pub fn set_pin_marked_for_provider(
        &mut self,
        provider: Option<&str>,
        map_id: i32,
        pin_id: &str,
        marked: bool,
    ) -> Option<String> {
        let scoped = Self::infer_provider_scope(provider, pin_id);
        let mut flipped_cat: Option<String> = None;
        for (prov, maps) in &mut self.by_provider {
            if let Some(want) = scoped
                && prov != want
            {
                continue;
            }
            if let Some(pins) = maps.get_mut(&map_id) {
                let mut map_hit = false;
                let mut hit_cat = String::new();
                for p in pins.iter_mut() {
                    if p.id == pin_id && p.marked != marked {
                        p.marked = marked;
                        hit_cat = p.category.trim().to_owned();
                        map_hit = true;
                    }
                }
                if map_hit {
                    if flipped_cat.is_none() {
                        flipped_cat = Some(hit_cat.clone());
                    }
                    if let Some(meta) = self
                        .meta_by_provider
                        .get_mut(prov)
                        .and_then(|m| m.get_mut(&map_id))
                    {
                        if marked {
                            meta.marked_visible =
                                meta.marked_visible.saturating_add(1).min(meta.total_visible);
                        } else {
                            meta.marked_visible = meta.marked_visible.saturating_sub(1);
                        }
                        if !hit_cat.is_empty()
                            && let Some(cat) = meta.categories.iter_mut().find(|c| c.name == hit_cat)
                        {
                            if marked {
                                cat.collected_count =
                                    cat.collected_count.saturating_add(1).min(cat.total_count);
                            } else {
                                cat.collected_count = cat.collected_count.saturating_sub(1);
                            }
                        }
                    }
                    let meta_ref = self.meta_by_provider.get(prov).and_then(|m| m.get(&map_id));
                    self.last_fp
                        .insert((prov.clone(), map_id), Self::fingerprint(pins, meta_ref));
                }
            }
        }
        flipped_cat
    }

    pub fn set_pin_marked(&mut self, map_id: i32, pin_id: &str, marked: bool) -> bool {
        self.set_pin_marked_for_provider(None, map_id, pin_id, marked)
            .is_some()
    }

    /// Serializes the snapshot while guaranteeing the output stays under
    /// `MAX_CACHED_WEB_PINS_FILE_BYTES` so `load_from_disk` never drops the entire cache on restart.
    pub fn serialize_bounded(&mut self) -> Option<Vec<u8>> {
        let mut bytes = serde_json::to_vec(self).ok()?;
        while bytes.len() > MAX_CACHED_WEB_PINS_FILE_BYTES {
            // Evict largest map from non-active providers first, then largest map overall.
            let victim = self
                .by_provider
                .iter()
                .filter(|(p, _)| **p != self.last_provider)
                .flat_map(|(p, maps)| maps.iter().map(move |(&mid, v)| (p.clone(), mid, v.len())))
                .max_by_key(|(_, _, len)| *len)
                .or_else(|| {
                    self.by_provider
                        .iter()
                        .flat_map(|(p, maps)| {
                            maps.iter().map(move |(&mid, v)| (p.clone(), mid, v.len()))
                        })
                        .max_by_key(|(_, _, len)| *len)
                });
            let Some((vprov, vmid, vlen)) = victim else {
                break;
            };
            let total_maps: usize = self.by_provider.values().map(std::collections::BTreeMap::len).sum();
            if total_maps > 1 {
                if let Some(m) = self.by_provider.get_mut(&vprov) {
                    m.remove(&vmid);
                    if m.is_empty() {
                        self.by_provider.remove(&vprov);
                    }
                }
                if let Some(mm) = self.meta_by_provider.get_mut(&vprov) {
                    mm.remove(&vmid);
                    if mm.is_empty() {
                        self.meta_by_provider.remove(&vprov);
                    }
                }
                self.last_fp.remove(&(vprov, vmid));
            } else if vlen > 1 {
                if let Some(pins) = self
                    .by_provider
                    .get_mut(&vprov)
                    .and_then(|m| m.get_mut(&vmid))
                {
                    pins.truncate(vlen / 2);
                    let meta_ref = self
                        .meta_by_provider
                        .get(&vprov)
                        .and_then(|m| m.get(&vmid));
                    self.last_fp
                        .insert((vprov, vmid), Self::fingerprint(pins, meta_ref));
                }
            } else {
                break;
            }
            bytes = serde_json::to_vec(self).ok()?;
        }
        (bytes.len() <= MAX_CACHED_WEB_PINS_FILE_BYTES).then_some(bytes)
    }

    pub fn pins_for_provider_map(
        &self,
        provider: &str,
        map_id: i32,
    ) -> Option<(Vec<RadarPin>, Option<ForeignWebMapMeta>)> {
        let prov = provider.trim().to_ascii_lowercase();
        let pins = self.by_provider.get(&prov)?.get(&map_id)?;
        if pins.is_empty() {
            return None;
        }
        let meta = self
            .meta_by_provider
            .get(&prov)
            .and_then(|m| m.get(&map_id))
            .cloned();
        Some((pins.clone(), meta))
    }

    pub fn meta_for_provider_map(&self, provider: &str, map_id: i32) -> Option<ForeignWebMapMeta> {
        let prov = provider.trim().to_ascii_lowercase();
        self.meta_by_provider
            .get(&prov)
            .and_then(|m| m.get(&map_id))
            .cloned()
    }

    pub fn pins_for_map(
        &self,
        map_id: i32,
        preferred_provider: Option<&str>,
        allow_official: bool,
    ) -> Option<(String, Vec<RadarPin>)> {
        let mut candidates: Vec<&str> = Vec::with_capacity(4);
        if let Some(p) = preferred_provider
            && !p.is_empty()
            && p != "offline"
        {
            candidates.push(p);
        }
        if !self.last_provider.is_empty() && !candidates.contains(&self.last_provider.as_str()) {
            candidates.push(self.last_provider.as_str());
        }
        for fb in ["appsample", "kongying", "hoyolab", "miyoushe"] {
            if !candidates.contains(&fb) {
                candidates.push(fb);
            }
        }
        for prov in candidates {
            if !allow_official && is_official_web_provider(prov) {
                continue;
            }
            if let Some(pins) = self.by_provider.get(prov).and_then(|m| m.get(&map_id))
                && !pins.is_empty()
            {
                return Some((prov.to_owned(), pins.clone()));
            }
        }
        None
    }

    pub fn find_pin_for_provider(
        &self,
        provider: Option<&str>,
        map_id: i32,
        pin_id: &str,
    ) -> Option<RadarPin> {
        if let Some(want) = Self::infer_provider_scope(provider, pin_id) {
            return self
                .by_provider
                .get(want)
                .and_then(|maps| maps.get(&map_id))
                .and_then(|pins| pins.iter().find(|p| p.id == pin_id).cloned());
        }
        if !self.last_provider.is_empty()
            && let Some(p) = self
                .by_provider
                .get(&self.last_provider)
                .and_then(|maps| maps.get(&map_id))
                .and_then(|pins| pins.iter().find(|p| p.id == pin_id).cloned())
        {
            return Some(p);
        }
        for maps in self.by_provider.values() {
            if let Some(pins) = maps.get(&map_id)
                && let Some(p) = pins.iter().find(|p| p.id == pin_id)
            {
                return Some(p.clone());
            }
        }
        None
    }

    pub fn find_pin(&self, map_id: i32, pin_id: &str) -> Option<RadarPin> {
        self.find_pin_for_provider(None, map_id, pin_id)
    }
}

pub const WORLD_MAP_IDS: [i32; 7] = [2, 7, 9, 34, 36, 37, 40];
pub type WmDiskMetaEntry = (Instant, Vec<SavedRouteMeta>, Option<String>, [bool; 7]);
pub type WmPinsCacheKey = (i32, i32, u64, u64, u64, bool, u8, u64);

#[derive(Debug, Clone)]
pub struct WmPinsCacheData {
    pub pins: Arc<Vec<RadarPin>>,
    pub collected_by_label: Arc<std::collections::HashMap<u32, u32>>,
    pub collected_by_area: Arc<std::collections::HashMap<u16, u32>>,
    pub total_by_area: Arc<std::collections::HashMap<u16, u32>>,
    pub foreign_provider: Option<String>,
    pub foreign_meta: Option<ForeignWebMapMeta>,
}

pub type WmPinsCacheEntry = (WmPinsCacheKey, WmPinsCacheData);

struct JournalWriterInner {
    next_seq: u64,
    pending: Option<(u64, Vec<u8>)>,
    sync_req: VecDeque<(u64, Vec<u8>, std::sync::mpsc::SyncSender<CoreResult<()>>)>,
    closed: bool,
}

struct JournalWriterShared {
    state: (Mutex<JournalWriterInner>, std::sync::Condvar),
    path: PathBuf,
    write_backup: bool,
}

impl JournalWriterShared {
    fn write_bytes(&self, encoded: &[u8]) -> CoreResult<()> {
        if self.write_backup {
            SyncJournalStore::write_serialized_atomic(&self.path, encoded, true)
        } else {
            if let Some(parent) = self.path.parent() {
                let _ = create_dir_all_no_reparse(parent);
            }
            gh_core::atomic_io::write_bytes_atomic(&self.path, encoded)
        }
    }

    fn schedule(&self, encoded: Vec<u8>) {
        let (lock, cv) = &self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed {
            drop(st);
            let _ = self.write_bytes(&encoded);
            return;
        }
        st.next_seq = st.next_seq.saturating_add(1);
        let seq = st.next_seq;
        // Overwrite the single pending slot so bursts never block callers or race direct writes.
        st.pending = Some((seq, encoded));
        cv.notify_one();
    }

    fn flush_bytes_sync(&self, encoded: Vec<u8>) -> CoreResult<()> {
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        {
            let (lock, cv) = &self.state;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                drop(st);
                return self.write_bytes(&encoded);
            }
            st.next_seq = st.next_seq.saturating_add(1);
            let seq = st.next_seq;
            // Supersede any earlier debounced payload so `.bak`/rename stays strictly serialized.
            st.pending = None;
            st.sync_req.push_back((seq, encoded, done_tx));
            cv.notify_one();
        }
        match done_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(res) => res,
            Err(_) => Err(CoreError::Sync("sync journal writer timed out".into())),
        }
    }
}

pub struct SyncJournalAsyncWriter {
    shared: Arc<JournalWriterShared>,
}

impl SyncJournalAsyncWriter {
    fn new(path: PathBuf) -> Self {
        Self::new_with_options(path, "gh-journal-writer", true)
    }

    fn new_with_options(path: PathBuf, thread_name: &str, write_backup: bool) -> Self {
        let shared = Arc::new(JournalWriterShared {
            state: (
                Mutex::new(JournalWriterInner {
                    next_seq: 0,
                    pending: None,
                    sync_req: VecDeque::new(),
                    closed: false,
                }),
                std::sync::Condvar::new(),
            ),
            path,
            write_backup,
        });
        let worker_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
                enum Work {
                    Sync(Vec<u8>, std::sync::mpsc::SyncSender<CoreResult<()>>),
                    Debounced(Vec<u8>),
                    Exit,
                }
                let mut debounce_deadline: Option<Instant> = None;
                loop {
                    let work = {
                        let (lock, cv) = &worker_shared.state;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some((sync_seq, bytes, ack)) = st.sync_req.pop_front() {
                                if st
                                    .pending
                                    .as_ref()
                                    .is_some_and(|(pseq, _)| *pseq < sync_seq)
                                {
                                    st.pending = None;
                                }
                                debounce_deadline = None;
                                break Work::Sync(bytes, ack);
                            }
                            if st.closed {
                                if let Some((_, bytes)) = st.pending.take() {
                                    break Work::Debounced(bytes);
                                }
                                break Work::Exit;
                            }
                            if st.pending.is_some() {
                                let deadline = *debounce_deadline
                                    .get_or_insert_with(|| Instant::now() + DEBOUNCE);
                                let now = Instant::now();
                                if now >= deadline {
                                    let (_, bytes) =
                                        st.pending.take().expect("pending checked Some");
                                    debounce_deadline = None;
                                    break Work::Debounced(bytes);
                                }
                                let (next_st, _) = cv
                                    .wait_timeout(st, deadline - now)
                                    .unwrap_or_else(|e| e.into_inner());
                                st = next_st;
                            } else {
                                debounce_deadline = None;
                                st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                            }
                        }
                    };
                    match work {
                        Work::Sync(bytes, ack) => {
                            let res = worker_shared.write_bytes(&bytes);
                            let _ = ack.send(res);
                        }
                        Work::Debounced(bytes) => {
                            let _ = worker_shared.write_bytes(&bytes);
                        }
                        Work::Exit => break,
                    }
                }
            });
        if spawned.is_err() {
            let mut st = shared.state.0.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
        }
        Self { shared }
    }

    pub fn schedule(&self, encoded: Vec<u8>) {
        self.shared.schedule(encoded);
    }

    pub fn flush_bytes_sync(&self, encoded: Vec<u8>) -> CoreResult<()> {
        self.shared.flush_bytes_sync(encoded)
    }

    pub fn flush(&self, encoded: Vec<u8>) {
        let _ = self.flush_bytes_sync(encoded);
    }

    fn handle(&self) -> Arc<JournalWriterShared> {
        Arc::clone(&self.shared)
    }
}

impl Drop for SyncJournalAsyncWriter {
    fn drop(&mut self) {
        let (lock, cv) = &self.shared.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        cv.notify_all();
    }
}

pub struct AppState {
    pub paths: AppPaths,
    pub config_path: PathBuf,
    pub config: Arc<RwLock<AppConfig>>,
    pub config_gen: AtomicU64,
    pub cli_port: Option<u16>,
    pub cli_lan_port: Option<u16>,
    pub disk_ports: Mutex<(u16, u16)>,
    pub config_io_lock: Mutex<()>,
    pub last_self_saved_mtime: Mutex<Option<(SystemTime, u64)>>,
    pub engine_active: AtomicBool,
    pub engine_wake: tokio::sync::Notify,
    pub anchor_seq: AtomicU64,
    pub engine_sync_chimed_seqs: Mutex<VecDeque<u64>>,
    pub game_state: Mutex<GameState>,
    /// Read-only non-PII Genshin display preferences sampled from HKCU `GENERAL_DATA*` at startup.
    pub game_display_prefs: Option<gh_win32::game_settings::GenshinDisplayPrefs>,
    pub nav_diag_state: Mutex<Option<NavDiagSnapshot>>,
    pub cached_hud_labels: Mutex<Option<CachedHudLabels>>,
    pub nav_controller: Mutex<NavigationController>,
    pub route_state: Mutex<RouteState>,
    /// Held while the route is saved or announced, so the last one always shows the newest state.
    pub route_publish: Mutex<()>,
    pub radar_legs_gen: AtomicU64,
    pub nav_mark_confirm: Mutex<NavMarkConfirm>,
    pub floor_cycle: Mutex<Option<FloorCycleState>>,
    pub last_bcast_active_target_sig: Mutex<String>,
    pub community_download_active: std::sync::atomic::AtomicUsize,
    pub tracker: Mutex<Option<(HybridMinimapTracker, f64)>>,
    pub state_machine: Mutex<MapScreenStateMachine>,
    pub capturer: Arc<dyn FrameCapturer>,
    pub server: SyncServer,
    pub lan_companion: Arc<LanCompanionServer>,
    pub nav_hud: Arc<NavMiniHud>,
    pub mmap_overlay: Arc<MMapOverlayController>,
    /// Live M-Map view tracking for route guidance (`None` without a map locator).
    pub mmap_view: Option<Arc<MMapViewEngine>>,
    /// Shared locator registrar backing `mmap_view` for hot-reloading map datasets (`None` in tests).
    pub mmap_registrar: Option<Arc<crate::mmap_view::LocatorRegistrar>>,
    /// Reads the teleport destination selected on the M-Map.
    pub teleport_intent: crate::teleport_intent::TeleportIntent,
    /// Opt-in Native Floating Live Radar Map (`None` when disabled = strict zero-overhead).
    pub radar_map: Mutex<Option<RadarMapController>>,
    pub radar_active: AtomicBool,
    pub radar_pins: Mutex<Option<(i32, Arc<Vec<RadarPin>>)>>,
    pub radar_pins_gen: AtomicU64,
    pub foreign_pins_cache: Mutex<CachedWebPinsSnapshot>,
    pub foreign_pins_cache_gen: AtomicU64,
    pub foreign_pins_writer: Mutex<Option<SyncJournalAsyncWriter>>,
    pub radar_overlay_cache: Mutex<Option<CachedRadarOverlay>>,
    pub radar_nearby_coverage: Mutex<Option<RadarNearbyCoverage>>,
    /// Screen offset passed to `RadarMapController::new_with_offset` (`(0, 0)` live;
    /// `OFFSCREEN_TEST_OFFSET` in tests and offline replay).
    pub radar_screen_offset: (i32, i32),
    pub pin_icon_cache: PinIconCache,
    pub hud_toast: Arc<HudToastOverlay>,
    pub audio: Arc<AudioFeedback>,
    pub tray: Mutex<Option<Arc<SystemTrayApp>>>,
    pub hotkey_mgr: Arc<UnifiedHotkeyManager>,
    pub gamepad_mgr: Arc<GamepadManager>,
    pub suppress_ctx: Arc<HotkeySuppressContext>,
    pub conflict_advisor: Arc<HotkeyConflictAdvisor>,
    pub guide_fetcher: PinGuideFetcher,
    pub guide_video_state: Mutex<GuideVideoRuntimeState>,
    pub video_follow: Mutex<VideoFollowRuntime>,
    pub video_overlay: Mutex<Option<gh_hud::VideoOverlayController>>,
    pub video_overlay_active: AtomicBool,
    pub video_follow_cmd_seq: AtomicU64,
    pub kongying_video_index: Arc<KongyingVideoIndex>,
    pub label_catalog: HoYoLABLabelCatalog,
    pub local_catalog: Arc<LocalCatalogManager>,
    pub local_filters: Mutex<LocalFilterState>,
    pub local_filters_edited_offline: Mutex<std::collections::BTreeSet<i32>>,
    pub live_web_filters: Mutex<Option<LiveWebFilterState>>,
    pub sync_journal: Mutex<SyncJournalStore>,
    pub local_pin_feed: Mutex<LocalPinFeedCache>,
    pub world_map: Arc<gh_hud::world_map::WorldMapHandle>,
    pub wm_selected_map_id: std::sync::atomic::AtomicI32,
    pub wm_selected_area_id: std::sync::atomic::AtomicI32,
    pub wm_show_waypoints: AtomicBool,
    pub wm_selected_pin_id: Mutex<Option<String>>,
    pub wm_disk_meta_cache: Mutex<Option<WmDiskMetaEntry>>,
    pub wm_disk_meta_refreshing: AtomicBool,
    pub wm_pins_cache: Mutex<Option<WmPinsCacheEntry>>,
    pub wm_snapshot_rev: AtomicU64,
    pub wm_refresh_pending: AtomicBool,
    pub wm_comm_skip_marked: AtomicBool,
    pub wm_open_epoch: AtomicU64,
    pub wm_action_tx:
        Mutex<Option<std::sync::mpsc::SyncSender<(u64, gh_hud::world_map::WorldMapAction)>>>,
    pub wm_action_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    pub autostart_cache: Mutex<Option<(Instant, gh_win32::game_settings::AutostartStatus)>>,
    pub wm_last_manual_floor_locked: AtomicBool,
    pub sync_journal_writer: Mutex<Option<SyncJournalAsyncWriter>>,
    pub restored_route_notice_pending: Mutex<Option<(String, usize, usize)>>,
    pub wm_routes: Mutex<WmRoutesRuntimeState>,
    pub live_assets: Arc<RwLock<LiveMapAssets>>,
    pub affine_registry: PerMapAffineRegistry,
    pub minimap_recorder: Mutex<Option<Arc<MinimapRecorder>>>,
    pub session_recorder: Mutex<Option<Arc<SessionRecorder>>>,
    pub minimap_ring: MinimapPreLostRingBuffer,
    pub event_ring: RuntimeEventRing,
    pub diag_perf: TrackingPerfCounters,
    pub previous_session: Option<Value>,
    pub diagnostics: Arc<DiagnosticManager>,
    pub updater: Arc<AppUpdater>,
    pub stop_tx: watch::Sender<bool>,
    pub start_instant: Instant,
}

#[inline]
fn is_official_web_provider(provider: &str) -> bool {
    matches!(provider, "hoyolab" | "miyoushe")
}

#[inline]
fn is_official_sync_provider(provider: SyncProvider) -> bool {
    matches!(provider, SyncProvider::Hoyolab | SyncProvider::Miyoushe)
}

impl AppState {
    pub fn record_diag_event(&self, kind: &str, detail: &str) {
        let up = self.start_instant.elapsed().as_secs_f64();
        self.event_ring.record(up, kind, detail);
    }

    pub fn record_session_event_with<F>(&self, kind: &str, build_fields: F)
    where
        F: FnOnce() -> Value,
    {
        if let Some(srec) = self
            .session_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            && srec.active()
        {
            srec.record_event(
                self.start_instant.elapsed().as_secs_f64(),
                kind,
                build_fields(),
            );
        }
    }

    pub fn record_web_input(&self, callback: &str, payload: &Value) {
        if let Some(srec) = self
            .session_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            && srec.active()
        {
            srec.record_web_input(
                self.start_instant.elapsed().as_secs_f64(),
                callback,
                payload,
            );
        }
    }

    pub fn record_engine_sync_chime(&self, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut guard = self
            .engine_sync_chimed_seqs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.contains(&seq) {
            return;
        }
        if guard.len() >= 8 {
            guard.pop_front();
        }
        guard.push_back(seq);
    }

    pub fn take_engine_sync_chime(&self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let mut guard = self
            .engine_sync_chimed_seqs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.iter().position(|&s| s == seq) {
            guard.remove(pos);
            return true;
        }
        false
    }

    pub fn snapshot_nav_state(&self) -> NavFrameSnapshot {
        let nav = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        snapshot_nav_state(&nav)
    }

    pub fn snapshot_ui_state(&self) -> UiFrameSnapshot {
        let (nav_hud_enabled, radar_enabled) = {
            let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
            (cfg.nav_hud_enabled, cfg.radar_enabled)
        };
        let radar_edit_mode = self
            .radar_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|c| c.is_edit_mode());
        UiFrameSnapshot {
            guide_open: self.nav_hud.is_guide_open(),
            guide_zoomed: self.nav_hud.is_guide_zoomed(),
            nav_edit_mode: self.nav_hud.is_edit_mode(),
            nav_hud_enabled,
            radar_enabled,
            radar_active: self.is_radar_active(),
            radar_edit_mode,
        }
    }

    /// Captures all carried-over navigation/HUD/route state at session recording start so offline
    /// replay can rebuild exact pre-frame-1 nav state without waiting for the next web callback.
    pub fn capture_initial_nav_state(&self) -> Value {
        let nav_hud_enabled = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_enabled;
        let nav_state = {
            let nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nav.export_initial_state()
        };
        let (route_legs, last_route) = {
            let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            (rs.legs.clone(), rs.last_route.clone())
        };
        let last_pos = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .clone();
        json!({
            "schema_version": 1,
            "nav_hud_enabled": nav_hud_enabled,
            "nav_controller": nav_state,
            "route_state": {
                "legs": route_legs,
                "last_route": last_route,
            },
            "last_pos": last_pos,
        })
    }

    /// Restores a payload previously produced by [`Self::capture_initial_nav_state`].
    /// Returns `true` if a valid initial nav state payload was applied.
    pub fn apply_initial_nav_state(&self, payload: &Value) -> bool {
        let Some(obj) = payload.as_object() else {
            return false;
        };
        if let Some(enabled) = obj.get("nav_hud_enabled").and_then(Value::as_bool) {
            let mut cfg = self.config.write().unwrap_or_else(|e| e.into_inner());
            cfg.nav_hud_enabled = enabled;
        }
        let mut applied_nav = false;
        if let Some(nav_val) = obj.get("nav_controller")
            && let Ok(nav_st) = serde_json::from_value::<InitialNavControllerState>(nav_val.clone())
        {
            let mut nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nav.restore_initial_state(nav_st);
            applied_nav = true;
        }
        if let Some(rs_obj) = obj.get("route_state").and_then(Value::as_object) {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(legs) = rs_obj.get("legs").and_then(Value::as_array) {
                rs.legs = legs.clone();
                rs.legs_gen = rs.legs_gen.wrapping_add(1);
                self.radar_legs_gen.fetch_add(1, Ordering::Release);
            }
            rs.last_route = rs_obj.get("last_route").filter(|v| !v.is_null()).cloned();
        }
        if let Some(lp) = obj.get("last_pos").filter(|v| !v.is_null()) {
            let mut gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos = Some(lp.clone());
        }
        applied_nav
    }

    /// Installs an active [`SessionRecorder`] and immediately records the carried-over initial
    /// navigation state snapshot into `web_inputs.jsonl` before frame 1.
    pub fn attach_session_recorder(&self, srec: Arc<SessionRecorder>) {
        let ts = self.start_instant.elapsed().as_secs_f64();
        let init_payload = self.capture_initial_nav_state();
        srec.record_initial_state(ts, &init_payload);
        *self
            .session_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(srec);
    }

    pub fn live_assets(&self) -> LiveMapAssets {
        self.live_assets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn locator(&self) -> Option<Arc<MapLocator>> {
        self.live_assets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .locator
            .clone()
    }

    pub fn maps_db(&self) -> Arc<MultimapDb> {
        Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .maps_db,
        )
    }

    pub fn hd_provider(&self) -> Arc<HoyolabHdTileProvider> {
        Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .hd_provider,
        )
    }

    pub fn ug_provider(&self) -> Arc<UndergroundOverlayProvider> {
        Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .ug_provider,
        )
    }

    /// Atomically swaps live map datasets, tracker, state machine, diagnostics locator,
    /// M-Map registrar, and LAN Companion assets without restarting the process.
    pub fn reload_tracking_stack(&self, stack: crate::tracking_stack::TrackingStack) {
        let new_locator = Arc::clone(&stack.locator);
        let new_maps_db = Arc::clone(&stack.maps_db);
        let new_ug = Arc::clone(&stack.ug_provider);
        let new_assets = LiveMapAssets {
            locator: Some(Arc::clone(&new_locator)),
            maps_db: Arc::clone(&new_maps_db),
            hd_provider: Arc::clone(&stack.hd_provider),
            ug_provider: Arc::clone(&new_ug),
        };
        let old_assets = {
            let mut guard = self.live_assets.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, new_assets)
        };
        {
            let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((stack.minimap_tracker, 0.0));
        }
        {
            let mut sm = self.state_machine.lock().unwrap_or_else(|e| e.into_inner());
            *sm = stack.state_machine;
        }
        {
            let mut ov = self
                .radar_overlay_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *ov = None;
        }
        self.diagnostics.set_locator(Some(Arc::clone(&new_locator)));
        if let Some(ref reg) = self.mmap_registrar {
            reg.set_locator(new_locator);
        }
        self.lan_companion
            .set_map_assets(gh_net::lan_companion::LanMapAssets {
                maps_db: new_maps_db,
                tile_cache_dir: self.paths.tiles_dir.clone(),
                ug_provider: new_ug,
                guide_fetcher: self.guide_fetcher.clone(),
                icon_cache: self.pin_icon_cache.clone(),
            });
        old_assets.hd_provider.close();
        old_assets.ug_provider.close();
        self.local_catalog.invalidate_map_cache(None);
        self.local_pin_feed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .filter_gen += 1;
        self.invalidate_wm_disk_meta_cache();
    }

    /// Rebuilds the live tracking stack from `data_dir` and hot-reloads it into `AppState`.
    pub fn reload_tracking_stack_from_dir(
        &self,
        data_dir: PathBuf,
        offline_mode: bool,
    ) -> gh_core::CoreResult<()> {
        let ocr: Option<Arc<dyn gh_core::traits::OcrProvider>> = self
            .game_display_prefs
            .as_ref()
            .and_then(|p| p.bcp47_ocr_tag())
            .and_then(|tag| gh_win32::win_ocr::WindowsOcrService::try_with_language(tag).ok())
            .or_else(|| gh_win32::win_ocr::WindowsOcrService::try_new().ok())
            .map(|s| Arc::new(s) as Arc<dyn gh_core::traits::OcrProvider>);
        let mut opts = crate::tracking_stack::TrackingStackOptions::for_live(
            &self.paths,
            offline_mode,
            ocr,
        );
        opts.explicit_data_dir = Some(data_dir);
        let mut stack = crate::tracking_stack::build_tracking_stack(opts)?;
        if let Some(follow_view) = self
            .game_display_prefs
            .as_ref()
            .and_then(|p| p.minimap_is_follow_view())
        {
            stack
                .minimap_tracker
                .set_initial_minimap_mode(if follow_view {
                    gh_cv::minimap_tracker::MinimapMode::FollowView
                } else {
                    gh_cv::minimap_tracker::MinimapMode::LockDirection
                });
        }
        self.reload_tracking_stack(stack);
        Ok(())
    }

    pub fn floor_resolver(&self) -> AppFloorResolver {
        let assets = self.live_assets();
        AppFloorResolver {
            locator: assets.locator,
            maps_db: assets.maps_db,
            label_catalog: self.label_catalog.clone(),
        }
    }

    pub fn next_tracker_ts(&self) -> f64 {
        let now = self.start_instant.elapsed().as_secs_f64();
        let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, ref mut last_ts)) = *guard {
            let next = if now < *last_ts { *last_ts } else { now };
            *last_ts = next;
            next
        } else {
            now
        }
    }

    pub fn pause_minimap_tracker(&self, reason: &str) {
        let now = self.start_instant.elapsed().as_secs_f64();
        self.pause_minimap_tracker_at(now, reason);
    }

    pub fn pause_minimap_tracker_at(&self, now_s: f64, reason: &str) {
        let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref mut tracker, ref mut last_ts)) = *guard {
            let ts = if now_s < *last_ts { *last_ts } else { now_s };
            *last_ts = ts;
            let _ = tracker.pause(Some(ts), reason, 0.0);
        }
    }

    /// Trims cached underground overlay rasters to at most `keep_max` most-recent entries.
    pub fn trim_minimap_ug_overlay_cache(&self, keep_max: usize) {
        let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref mut tracker, _)) = *guard {
            tracker.trim_ug_overlay_cache(keep_max);
        }
    }

    fn save_config_locked(&self, cfg: &AppConfig) -> CoreResult<()> {
        self.server.update_config(cfg.clone());
        let mut disk_cfg = cfg.clone();
        {
            let mut disk = self.disk_ports.lock().unwrap_or_else(|e| e.into_inner());
            if self.cli_port.is_some() {
                disk_cfg.ws_port = disk.0;
            } else {
                disk.0 = disk_cfg.ws_port;
            }
            if self.cli_lan_port.is_some() {
                disk_cfg.lan_companion_port = disk.1;
            } else {
                disk.1 = disk_cfg.lan_companion_port;
            }
        }
        disk_cfg.save_to_file(&self.config_path)?;
        if let Some(stamp) = read_config_file_stamp(&self.config_path) {
            *self
                .last_self_saved_mtime
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(stamp);
        }
        Ok(())
    }

    pub fn save_config(&self, cfg: &AppConfig) -> CoreResult<()> {
        let _io_guard = self
            .config_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.save_config_locked(cfg)
    }

    pub fn mutate_and_save_config<R>(
        &self,
        mutator: impl FnOnce(&mut AppConfig) -> R,
    ) -> (AppConfig, R, CoreResult<()>) {
        let _io_guard = self
            .config_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (cfg_clone, out) = {
            let mut cfg = self.config.write().unwrap_or_else(|e| e.into_inner());
            let out = mutator(&mut cfg);
            self.config_gen.fetch_add(1, Ordering::Release);
            (cfg.clone(), out)
        };
        self.suppress_ctx
            .set_enabled(cfg_clone.hotkey_suppress_conflicts);
        let save_res = self.save_config_locked(&cfg_clone);
        (cfg_clone, out, save_res)
    }

    pub fn refresh_tray_state(&self) {
        let tray_opt = self
            .tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(tray) = tray_opt else {
            return;
        };
        let active = self.engine_active.load(Ordering::Acquire);
        if !active {
            tray.set_state(TrayState::Paused, "", Some(false));
        } else if self.server.has_active_map_client(10.0) {
            tray.set_state(TrayState::Connected, "", Some(true));
        } else {
            tray.set_state(TrayState::Idle, "", Some(true));
        }
    }

    pub fn autostart_status(&self) -> gh_win32::game_settings::AutostartStatus {
        if gh_win32::virtual_desktop::active().is_some() {
            return gh_win32::game_settings::query_autostart_status(true);
        }
        if self.paths.mode != gh_core::paths::RuntimeMode::Installed {
            return gh_win32::game_settings::AutostartStatus::unsupported("not_installed");
        }
        const TTL: std::time::Duration = std::time::Duration::from_secs(30);
        if let Some((at, ref st)) = *self.autostart_cache.lock().unwrap_or_else(|e| e.into_inner())
            && at.elapsed() < TTL
        {
            return st.clone();
        }
        let fresh = gh_win32::game_settings::query_autostart_status(true);
        *self.autostart_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), fresh.clone()));
        fresh
    }

    pub fn autostart_status_nonblocking(&self) -> gh_win32::game_settings::AutostartStatus {
        if cfg!(test) || gh_win32::virtual_desktop::active().is_some() {
            return self.autostart_status();
        }
        if self.paths.mode != gh_core::paths::RuntimeMode::Installed {
            return gh_win32::game_settings::AutostartStatus::unsupported("not_installed");
        }
        if let Some((_, ref st)) = *self.autostart_cache.lock().unwrap_or_else(|e| e.into_inner()) {
            return st.clone();
        }
        // First open before `gh-wm-disk-meta` completes its async COM query: return optimistic
        // supported-default so Win32 WndProc / World Map snapshots never stall on COM RPC.
        gh_win32::game_settings::AutostartStatus {
            supported: true,
            enabled: false,
            reason: None,
        }
    }

    pub fn set_autostart(
        &self,
        enabled: bool,
    ) -> CoreResult<gh_win32::game_settings::AutostartStatus> {
        let installed = self.paths.mode == gh_core::paths::RuntimeMode::Installed
            || gh_win32::virtual_desktop::active().is_some();
        let st = gh_win32::game_settings::set_autostart_enabled(installed, enabled)
            .map_err(CoreError::Sync)?;
        *self.autostart_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), st.clone()));
        self.server.broadcast(
            json!({
                "type": "AUTOSTART_UPDATED",
                "autostart_enabled": st.enabled,
                "autostart_supported": st.supported,
                "autostart_reason": st.reason,
            }),
            false,
            false,
        );
        Ok(st)
    }

    pub fn build_lan_state_payload(&self) -> Value {
        let last_pos = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .clone();
        let legs = self
            .route_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .legs
            .clone();

        let mut payload = Map::new();
        if let Some(Value::Object(pos_obj)) = last_pos {
            if let (Some(lat), Some(lng)) = (
                json_f64(pos_obj.get("lat")),
                json_f64(pos_obj.get("lng")),
            ) {
                payload.insert("lat".to_owned(), json!(lat));
                payload.insert("lng".to_owned(), json!(lng));
            }
            if let Some(mid) = json_i64(pos_obj.get("map_id")) {
                payload.insert("map_id".to_owned(), json!(mid));
            }
            if let Some(h) = json_f64(pos_obj.get("heading")) {
                payload.insert("heading".to_owned(), json!(h));
            }
            if let Some(ch) = json_f64(pos_obj.get("camera_heading")) {
                payload.insert("camera_heading".to_owned(), json!(ch));
            }
            let is_ug = json_truthy(pos_obj.get("is_underground"), false);
            payload.insert("is_underground".to_owned(), Value::Bool(is_ug));
            let pos_mid = json_i64(pos_obj.get("map_id")).map(|m| m as i32).unwrap_or(2);
            let pos_fid = json_i64(pos_obj.get("floor_id")).map(|f| f as i32);
            if let Some(fid) = pos_obj.get("floor_id")
                && !fid.is_null()
            {
                payload.insert("floor_id".to_owned(), fid.clone());
            }
            let raw_fname = pos_obj
                .get("floor_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let lang = get_language();
            let fname = if is_ug && pos_fid.is_some_and(|f| f > 0) {
                self.localize_floor(pos_mid, pos_fid, raw_fname, None, true, &lang)
                    .short
            } else if !raw_fname.trim().is_empty() {
                raw_fname.trim().to_owned()
            } else if is_ug {
                "B1".to_owned()
            } else {
                "G".to_owned()
            };
            payload.insert("floor_name".to_owned(), Value::String(fname));
        }

        let lang = get_language();
        let (cur_target_pin, target_locked, nearby_pins) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let cur_target_pin = nav.current_target().cloned();
            let target_locked = nav.locked_target_pin().is_some();
            let excluded = nav.excluded_ids();
            let nearby_pins: Vec<NavPin> = nav
                .pins()
                .into_iter()
                .filter(|p| !excluded.contains(&p.id))
                .take(25)
                .cloned()
                .collect();
            (cur_target_pin, target_locked, nearby_pins)
        };
        let cur_target = cur_target_pin
            .as_ref()
            .map(|p| self.localized_pin_for_wire(p, &lang).to_wire_json())
            .unwrap_or(Value::Null);
        payload.insert("target_pin".to_owned(), cur_target);
        payload.insert("target_locked".to_owned(), Value::Bool(target_locked));
        let nearby: Vec<Value> = nearby_pins
            .into_iter()
            .map(|p| {
                let pin_fname = if p.is_underground
                    && let Some(fid) = p
                        .floor_id
                        .as_deref()
                        .and_then(|s| s.trim().parse::<i32>().ok())
                        .filter(|&f| f > 0)
                {
                    self.localize_floor(
                        p.map_id,
                        Some(fid),
                        p.floor_name_str(),
                        None,
                        true,
                        &lang,
                    )
                    .short
                } else {
                    p.floor_name_str().to_owned()
                };
                let loc_pin = self.localized_pin_for_wire(&p, &lang);
                json!({
                    "id": loc_pin.id,
                    "name": loc_pin.name,
                    "category": loc_pin.category,
                    "lat": loc_pin.lat,
                    "lng": loc_pin.lng,
                    "map_id": loc_pin.map_id,
                    "label_id": loc_pin.label_id,
                    "floor_id": loc_pin.floor_id,
                    "floor_name": pin_fname,
                    "is_underground": loc_pin.is_underground,
                })
            })
            .collect();
        payload.insert("nearby_pins".to_owned(), Value::Array(nearby));

        payload.insert(
            "anchor_seq".to_owned(),
            json!(self.anchor_seq.load(Ordering::Acquire)),
        );
        payload.insert("route_legs".to_owned(), Value::Array(legs));
        Value::Object(payload)
    }

    pub fn build_nav_diag_snapshot_json(&self) -> Option<Value> {
        let diag = self
            .nav_diag_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        let nearby_snap = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.nearby_snapshot(diag.player_lat, diag.player_lng, diag.player_map_id, 6)
        };
        let tgt = diag.target_pin.as_ref();
        Some(json!({
            "state": diag.state.as_str(),
            "target_id": tgt.map(|t| t.id.as_str()),
            "target_name": tgt.map(|t| self.resolve_pin_display_name(t, &diag.lang)),
            "target_category": tgt.map(|t| t.category.as_str()),
            "target_lat": tgt.map(|t| t.lat),
            "target_lng": tgt.map(|t| t.lng),
            "distance_m": diag.distance_m,
            "bearing_deg": diag.bearing_deg,
            "delta_deg": diag.delta_deg,
            "route_mode": diag.route_mode.as_str(),
            "floor_mismatch": diag.floor_mismatch,
            "remaining_count": diag.remaining_count,
            "player": {
                "lat": diag.player_lat,
                "lng": diag.player_lng,
                "map_id": diag.player_map_id,
                "floor_id": diag.player_floor_id,
                "floor_name": diag.player_floor_name,
                "is_underground": diag.player_is_underground,
            },
            "heading": {
                "view": diag.view_heading,
                "camera": diag.camera_heading,
                "body": diag.body_heading,
                "used": diag.used_heading,
            },
            "hud_visible": diag.hud_visible,
            "nearby": nearby_snap,
        }))
    }

    pub fn push_lan_snapshot(&self, force: bool) {
        if !self.lan_companion.is_running()
            || (!force && self.lan_companion.connected_client_count() == 0)
        {
            return;
        }
        let payload = self.build_lan_state_payload();
        self.lan_companion.broadcast_state(payload, force);
    }

    pub fn handle_lan_client_message(&self, msg: Value) {
        let Some(obj) = msg.as_object() else {
            return;
        };
        let cap_str = |v: Option<&Value>, max_bytes: usize| -> String {
            let s = json_str_trimmed(v);
            if s.len() <= max_bytes {
                return s;
            }
            let mut end = max_bytes;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            s[..end].to_owned()
        };
        let msg_type = cap_str(obj.get("type"), 64).to_ascii_uppercase();
        match msg_type.as_str() {
            "MARK_PIN" => {
                let pid = cap_str(obj.get("pin_id"), 128);
                if pid.is_empty() {
                    return;
                }
                let action = if cap_str(obj.get("action"), 32).eq_ignore_ascii_case("unmark") {
                    "unmark"
                } else {
                    "mark"
                };
                let map_id = json_i64(obj.get("map_id")).unwrap_or(2) as i32;
                let lat = json_f64(obj.get("lat")).filter(|v| v.is_finite());
                let lng = json_f64(obj.get("lng")).filter(|v| v.is_finite());
                let name = {
                    let s = cap_str(obj.get("name"), 256);
                    if s.is_empty() {
                        cap_str(Some(&Value::String(format!("Pin {pid}"))), 256)
                    } else {
                        s
                    }
                };
                let floor_id = {
                    let s = cap_str(obj.get("floor_id"), 64);
                    if s.is_empty() { None } else { Some(s) }
                };
                let is_ug = json_truthy(obj.get("is_underground"), floor_id.is_some());

                let resolved_pin = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let existing = nav.get_pin(&pid).cloned();
                    let pin = existing.unwrap_or_else(|| NavPin {
                        id: pid.clone(),
                        map_id,
                        lat: lat.unwrap_or(0.0),
                        lng: lng.unwrap_or(0.0),
                        name,
                        floor_id,
                        is_underground: is_ug,
                        ..Default::default()
                    });
                    if nav.get_pin(&pid).is_none() {
                        let _ = nav.upsert_synthetic_pin(pin.clone());
                    }
                    if action == "mark" {
                        nav.mark_collected(Some(&pid));
                    } else {
                        nav.rollback_collected(&pid);
                        nav.protect_pin(&pid, 15.0);
                    }
                    pin
                };

                let sent = self.broadcast_nav_mark(&resolved_pin, action);
                if sent {
                    self.mirror_live_pin_mark(
                        resolved_pin.map_id,
                        &resolved_pin.id,
                        action != "unmark",
                    );
                } else if self.pin_source_mode() == "no_browser_local" {
                    let op_act = if action == "unmark" {
                        PinOpAction::Unmark
                    } else {
                        PinOpAction::Mark
                    };
                    self.record_local_journal_op(resolved_pin.map_id, &resolved_pin.id, op_act);
                }
                if action == "mark" && !sent {
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mark_local_only_collected(&resolved_pin.id);
                }
                self.refresh_world_map_if_open();
                if action == "mark" || action == "unmark" {
                    let section_pushed =
                        action == "mark" && self.maybe_notify_route_section_completion();
                    if !section_pushed {
                        self.persist_active_route_state();
                        if !self.sync_active_route_progress_update() {
                            self.push_lan_snapshot(false);
                            self.broadcast_active_target_state(false);
                        }
                    }
                } else if !self.sync_active_route_progress_update() {
                    self.push_lan_snapshot(false);
                    self.broadcast_active_target_state(false);
                }
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": sent || action == "mark" || action == "unmark",
                    "action": action,
                    "pin_id": pid,
                }));
            }
            "SELECT_TARGET" => {
                let pid = cap_str(obj.get("pin_id"), 128);
                if pid.is_empty() {
                    return;
                }
                let map_id = json_i64(obj.get("map_id")).unwrap_or(2) as i32;
                let lat = json_f64(obj.get("lat")).filter(|v| v.is_finite());
                let lng = json_f64(obj.get("lng")).filter(|v| v.is_finite());
                let name = {
                    let s = cap_str(obj.get("name"), 256);
                    if s.is_empty() {
                        cap_str(Some(&Value::String(format!("Pin {pid}"))), 256)
                    } else {
                        s
                    }
                };
                let floor_id = {
                    let s = cap_str(obj.get("floor_id"), 64);
                    if s.is_empty() { None } else { Some(s) }
                };
                let is_ug = json_truthy(obj.get("is_underground"), floor_id.is_some());

                let selected = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    if nav.get_pin(&pid).is_none()
                        && let (Some(plat), Some(plng)) = (lat, lng)
                    {
                        let _ = nav.upsert_synthetic_pin(NavPin {
                            id: pid.clone(),
                            map_id,
                            lat: plat,
                            lng: plng,
                            name,
                            floor_id,
                            is_underground: is_ug,
                            ..Default::default()
                        });
                    }
                    nav.protect_pin(&pid, 15.0);
                    nav.select_target(&pid).is_some()
                };
                self.push_lan_snapshot(false);
                self.broadcast_active_target_state(false);
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": selected,
                    "action": "select_target",
                    "pin_id": pid,
                }));
            }
            "UNDO_LAST" => {
                self.handle_nav_undo_hotkey();
            }
            "PLAN_TSP" => {
                self.server
                    .broadcast(json!({"type": "GH_CMD_PLAN_TSP"}), false, true);
            }
            "SET_FLOOR_PC" => {
                let floor_id = match obj.get("floor_id") {
                    Some(Value::Number(n)) => Value::Number(n.clone()),
                    Some(Value::String(s)) => {
                        let t = s.trim();
                        if t.is_empty() || t.len() > 64 {
                            Value::Null
                        } else {
                            Value::String(t.to_owned())
                        }
                    }
                    _ => Value::Null,
                };
                self.server.broadcast(
                    json!({
                        "type": "LAN_SET_FLOOR",
                        "floor_id": floor_id,
                        "floor_name": cap_str(obj.get("floor_name"), 64),
                    }),
                    false,
                    true,
                );
            }
            "SELECT_ROUTE_SECTION" => {
                let idx = json_i64(obj.get("section_index")).unwrap_or(0).max(0) as usize;
                let ok = self
                    .handle_route_command(&json!({
                        "action": "section",
                        "section_index": idx,
                    }))
                    .is_ok();
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": ok,
                    "action": "select_route_section",
                    "section_index": idx,
                }));
            }
            "LOCK_TARGET" => {
                let pid = cap_str(obj.get("pin_id"), 128);
                let map_id = json_i64(obj.get("map_id")).unwrap_or(2) as i32;
                let lat = json_f64(obj.get("lat")).filter(|v| v.is_finite());
                let lng = json_f64(obj.get("lng")).filter(|v| v.is_finite());
                if pid.is_empty() || lat.is_none() || lng.is_none() {
                    return;
                }
                let name = {
                    let s = cap_str(obj.get("name"), 256);
                    if s.is_empty() {
                        cap_str(Some(&Value::String(format!("Pin {pid}"))), 256)
                    } else {
                        s
                    }
                };
                let floor_id = {
                    let s = cap_str(obj.get("floor_id"), 64);
                    if s.is_empty() { None } else { Some(s) }
                };
                let is_ug = json_truthy(obj.get("is_underground"), floor_id.is_some());
                let label_id = json_i64(obj.get("label_id")).filter(|&v| v > 0);
                let mut pin = NavPin {
                    id: pid.clone(),
                    map_id,
                    lat: lat.unwrap_or(0.0),
                    lng: lng.unwrap_or(0.0),
                    name: name.clone(),
                    floor_id,
                    is_underground: is_ug,
                    label_id,
                    ..Default::default()
                };
                if let Some(cached) = self.guide_fetcher.get_cached(&pin.id, None) {
                    if !cached.description.is_empty() {
                        pin.description = cached.description;
                    }
                    if !cached.image_url.is_empty() {
                        pin.image_url = cached.image_url;
                    }
                }
                let locked = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.lock_target_pin(pin)
                };
                let disp = self.resolve_pin_display_name(&locked, &get_language());
                self.nav_flash("hud.flash.locked_target", HudPalette::Info, 2.8, &[("name", &disp)]);
                self.broadcast_target_lock_state();
                self.push_lan_snapshot(false);
                self.broadcast_active_target_state(false);
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": true,
                    "action": "lock_target",
                    "pin_id": pid,
                }));
            }
            "UNLOCK_TARGET" => {
                let cleared = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.clear_user_locks()
                };
                if cleared {
                    self.nav_flash("hud.flash.unlocked_target", HudPalette::Info, 2.0, &[]);
                    self.audio.play_cue(AudioCue::Nav, "info", false);
                }
                self.broadcast_target_lock_state();
                self.push_lan_snapshot(false);
                self.broadcast_active_target_state(false);
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": true,
                    "action": "unlock_target",
                    "cleared": cleared,
                }));
            }
            "RESET_ROUTE" => {
                let ok = self
                    .handle_route_command(&json!({ "action": "reset" }))
                    .is_ok();
                self.lan_companion.send_event_to_clients(json!({
                    "type": "ACTION_ACK",
                    "ok": ok,
                    "action": "reset_route",
                }));
            }
            "REQUEST_SYNC" => {
                self.push_lan_snapshot(false);
            }
            "HELLO" => {
                self.push_lan_snapshot(true);
            }
            _ => {}
        }
    }

    pub fn has_active_route_doc(&self) -> bool {
        self.nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_route_doc()
            .is_some()
    }

    /// True when M-Map overlay guidance should track the M-Map view: either an active route
    /// document is loaded, OR a single locked pin is on another map / far away (> 180 m).
    pub fn has_mmap_guide_target(&self) -> bool {
        let locked = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if nav.active_route_doc().is_some() {
                return true;
            }
            nav.locked_target_pin().cloned()
        };
        let Some(pin) = locked else {
            return false;
        };
        let last_pos = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .clone();
        let Some(lp) = last_pos else {
            return true;
        };
        let p_mid = json_i64(lp.get("map_id")).map(|v| v as i32);
        if p_mid.is_some_and(|mid| mid != pin.map_id) {
            return true;
        }
        match (json_f64(lp.get("lat")), json_f64(lp.get("lng"))) {
            (Some(plat), Some(plng)) if plat.is_finite() && plng.is_finite() => {
                (pin.lat - plat).hypot(pin.lng - plng) > SINGLE_PIN_MMAP_DISTANCE_M
            }
            _ => true,
        }
    }

    pub fn mmap_guide_map_id(&self) -> i32 {
        let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pin) = nav.locked_target_pin() {
            return pin.map_id;
        }
        nav.active_route_doc().map_or(2, |(d, _)| d.map_id)
    }

    pub fn sync_tracker_ug_route_hints(&self) {
        let hints: Vec<(i32, f64, f64, Option<i32>)> = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let mut out: Vec<(i32, f64, f64, Option<i32>)> = Vec::new();
            if let Some((doc, active_sec)) = nav.active_route_doc() {
                let mut push_anchor = |lat: f64, lng: f64, is_ug: bool, fid: Option<&str>| {
                    if (!is_ug && fid.is_none()) || !lat.is_finite() || !lng.is_finite() || out.len() >= 16 {
                        return;
                    }
                    let parsed_fid = fid
                        .and_then(|s| s.split(':').next_back())
                        .and_then(|s| s.trim().parse::<i32>().ok())
                        .filter(|&v| v > 0);
                    if is_ug || parsed_fid.is_some() {
                        out.push((doc.map_id, lat, lng, parsed_fid));
                    }
                };
                if let Some(sec) = doc.sections.get(active_sec) {
                    if let Some(ref anc) = sec.anchor_teleport {
                        push_anchor(anc.lat, anc.lng, anc.is_underground, anc.floor_id.as_deref());
                    }
                    for st in &sec.stops {
                        if st.is_underground {
                            push_anchor(st.lat, st.lng, true, st.floor_id.as_deref());
                        }
                    }
                }
                for (idx, sec) in doc.sections.iter().enumerate() {
                    if idx == active_sec || sec.disabled {
                        continue;
                    }
                    if let Some(ref anc) = sec.anchor_teleport {
                        push_anchor(anc.lat, anc.lng, anc.is_underground, anc.floor_id.as_deref());
                    }
                }
            }
            out
        };
        if let Some((ref mut tr, _)) = *self.tracker.lock().unwrap_or_else(|e| e.into_inner()) {
            tr.set_route_ug_anchor_hints(hints);
        }
    }

    /// Announces the route as it is now, not as the calling command left it: commands run on several
    /// threads, and an older status sent last would bring a stopped route back on the web map.
    pub fn push_route_state_update(&self) {
        self.sync_tracker_ug_route_hints();
        {
            let _order = self.route_publish.lock().unwrap_or_else(|e| e.into_inner());
            let status = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .route_status_json();
            self.lan_companion.update_route_snapshot(status.clone());
            let mut bcast = status.as_object().cloned().unwrap_or_default();
            bcast.insert("type".to_owned(), Value::String("ROUTE_UPDATED".to_owned()));
            self.server.broadcast(Value::Object(bcast), false, false);
        }
        self.push_lan_snapshot(true);
        self.broadcast_active_target_state(false);
        self.refresh_world_map_if_open();
    }

    /// Restarts the sections of the active farm route whose spots have respawned; returns how many.
    fn restart_respawned_sections(&self) -> usize {
        let last_progress_ms = {
            let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            rs.active_route_key
                .as_ref()
                .and_then(|key| rs.persisted_state.progress_by_key.get(key))
                .map(|entry| entry.updated_at_ms)
        };
        let Some(last_progress_ms) = last_progress_ms else {
            return 0;
        };
        self.nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .restart_respawned_sections(current_epoch_ms(), last_progress_ms)
    }

    /// For a route that stayed loaded since it was last run (the app lives in the tray): checked
    /// now and then while the player is in the game, and announced on the HUD.
    pub fn restart_respawned_route_in_game(&self) {
        let count = self.restart_respawned_sections();
        if count == 0 {
            return;
        }
        self.persist_active_route_state();
        self.sync_active_route_progress_update();
        self.nav_flash(
            "hud.route.respawned",
            HudPalette::Info,
            4.0,
            &[("count", &count.to_string())],
        );
        self.audio.play_cue(AudioCue::Nav, "info", false);
    }

    pub fn notify_route_loaded_in_game(&self, status_json: &Value, respawned: usize) {
        let title = status_json
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Route");
        let secs = status_json
            .get("section_count")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .to_string();
        let game_rect = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rect;
        let toast_title = t("toast.route.loaded_title", &[("title", title)]);
        let toast_detail = if respawned > 0 {
            t("hud.route.respawned", &[("count", &respawned.to_string())])
        } else {
            t("toast.route.loaded_detail", &[("sections", &secs)])
        };
        self.hud_toast
            .show_toast(&toast_title, &toast_detail, ToastKind::Info, 4200, game_rect);
        self.nav_flash(
            "toast.route.loaded_title",
            HudPalette::Info,
            3.2,
            &[("title", title)],
        );
    }

    pub fn maybe_notify_route_section_completion(&self) -> bool {
        let evt = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.check_and_advance_completed_section()
        };
        let Some(evt) = evt else {
            return false;
        };
        self.persist_active_route_state();
        let st = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .route_status_json();
        self.push_route_state_update();
        if let Some(next_idx) = evt.next_section_index {
            let sec_num = format!("S{}", next_idx + 1);
            let done_num = format!("S{}", evt.finished_section_index + 1);
            self.nav_flash(
                "hud.route.section_done",
                HudPalette::Success,
                3.4,
                &[("done", &done_num), ("next", &sec_num)],
            );
        } else {
            let title = st.get("title").and_then(Value::as_str).unwrap_or("");
            self.nav_flash("hud.route.all_done", HudPalette::Success, 4.0, &[("title", title)]);
        }
        true
    }

    pub fn sync_active_route_progress_update(&self) -> bool {
        let active = self.has_active_route_doc();
        if active {
            self.push_route_state_update();
        }
        active
    }

    pub fn init_route_persistence(&self) {
        if let Some(legacy) = self.paths.legacy_routes_dir() {
            let _ = migrate_legacy_routes_dir(&legacy, &self.paths.routes_dir());
        }
        let (auto_pass, auto_detour) = {
            let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
            (cfg.route_auto_pass_farm, cfg.route_auto_detour_nearby)
        };
        {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.set_auto_pass_farm_collectibles(auto_pass);
            nav.set_auto_detour_nearby(auto_detour);
        }

        let loaded = load_persisted_route_state(&self.paths.route_state_path());
        let maps_db = self.maps_db();
        let restored: Option<(Option<String>, String, RouteDocument)> = loaded
            .active_filename
            .as_ref()
            .and_then(|fname| {
                load_saved_route(&self.paths.routes_dir(), fname, Some(&maps_db))
                    .ok()
                    .map(|doc| (Some(fname.clone()), fname.clone(), doc))
            })
            .or_else(|| {
                loaded
                    .active_inline_doc
                    .as_ref()
                    .map(|doc| (None, doc.suggested_filename(), doc.clone()))
            });

        let saved_entry = restored
            .as_ref()
            .and_then(|(_, key, _)| loaded.progress_by_key.get(key).cloned());

        {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            rs.persisted_state = loaded;
            if let Some((lib_fname, key, _)) = restored.as_ref() {
                rs.active_library_filename = lib_fname.clone();
                rs.active_route_key = Some(key.clone());
            }
        }

        if let Some((_, _, mut doc)) = restored {
            let notice_title = doc.title.clone();
            let notice_total = doc.sections.len().max(1);
            let notice_sec = saved_entry
                .as_ref()
                .map_or(0, |e| e.active_section_idx)
                .min(notice_total.saturating_sub(1))
                + 1;
            doc.normalize_and_enrich(Some(&maps_db));
            if route_doc_needs_guide_enrichment(&doc) {
                let _ = enrich_route_doc_guide_pins_cached_only(
                    &self.paths.cache_dir,
                    &mut doc,
                    None,
                    None,
                    None,
                );
            }
            {
                let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                let sec = saved_entry.as_ref().map(|e| e.active_section_idx);
                let marked = saved_entry
                    .as_ref()
                    .map(|e| e.collected_ids.clone())
                    .unwrap_or_default();
                nav.load_route_document(doc, sec, &marked);
                if let Some(ref entry) = saved_entry {
                    nav.restore_route_progress(
                        entry.active_section_idx,
                        &entry.collected_ids,
                        &entry.passed_waypoints,
                    );
                    nav.restore_section_completed_at(&entry.section_completed_at_ms);
                }
            }
            *self
                .restored_route_notice_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                Some((notice_title, notice_sec, notice_total));
            self.push_route_state_update();
        } else {
            self.sync_tracker_ug_route_hints();
        }
    }

    pub fn maybe_show_restored_route_notice(&self, game_rect: Option<RectI32>) {
        let pending = self
            .restored_route_notice_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some((title, sec, total)) = pending else {
            return;
        };
        let wm_hk = self.hotkey_mgr.get_display_name("world_map_toggle");
        self.hud_toast.show_toast(
            &t("toast.route.resumed_title", &[("title", &title)]),
            &t(
                "toast.route.resumed_detail",
                &[
                    ("sec", &sec.to_string()),
                    ("total", &total.to_string()),
                    ("wm_hk", &wm_hk),
                ],
            ),
            ToastKind::Info,
            4500,
            game_rect,
        );
    }

    pub fn persist_active_route_state(&self) {
        let _order = self.route_publish.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = current_epoch_ms();
        let (doc_opt, prog_opt, section_completed_at_ms) = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            (
                nav.active_route_doc().map(|(d, _)| d.clone()),
                nav.export_route_progress(),
                nav.export_section_completed_at(),
            )
        };
        let persisted_snapshot = {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(doc), Some((sec_idx, collected_ids, passed_waypoints, total_collectibles))) =
                (doc_opt, prog_opt)
            {
                let key = rs
                    .active_route_key
                    .clone()
                    .unwrap_or_else(|| doc.suggested_filename());
                rs.active_route_key = Some(key.clone());
                rs.persisted_state.active_filename = rs.active_library_filename.clone();
                rs.persisted_state.active_inline_doc = if rs.active_library_filename.is_none() {
                    Some(doc)
                } else {
                    None
                };
                let entry = rs
                    .persisted_state
                    .progress_by_key
                    .entry(key)
                    .or_default();
                entry.active_section_idx = sec_idx;
                entry.collected_ids = collected_ids;
                entry.passed_waypoints = passed_waypoints;
                entry.updated_at_ms = now_ms;
                entry.total_collectibles = total_collectibles;
                entry.section_completed_at_ms = section_completed_at_ms;
            } else {
                rs.active_library_filename = None;
                rs.active_route_key = None;
                rs.persisted_state.active_filename = None;
                rs.persisted_state.active_inline_doc = None;
            }
            rs.persisted_state.clone()
        };
        let _ = save_persisted_route_state(&self.paths.route_state_path(), &persisted_snapshot);
    }

    fn activate_route_doc(&self, doc: RouteDocument, silent: bool) -> Value {
        let st = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let marked: Vec<String> = nav.collected_ids.iter().cloned().collect();
            nav.load_route_document(doc, None, &marked);
            nav.route_status_json()
        };
        self.persist_active_route_state();
        self.push_route_state_update();
        if !silent {
            self.notify_route_loaded_in_game(&st, 0);
        }
        st
    }

    pub fn maybe_spawn_route_guide_enrichment(self: &Arc<Self>) {
        if self.guide_fetcher.is_offline() {
            return;
        }
        let doc_opt = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.active_route_doc().map(|(d, _)| d.clone())
        };
        let Some(mut doc) = doc_opt else {
            return;
        };
        if !route_doc_needs_guide_enrichment(&doc) {
            return;
        }
        let map_id = doc.map_id;
        {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            if !rs.guide_enrich_inflight_maps.insert(map_id) {
                return;
            }
        }
        let weak = Arc::downgrade(self);
        let cache_dir = self.paths.cache_dir.clone();
        let spawn_res = std::thread::Builder::new()
            .name("gh-route-guide-enrich".to_owned())
            .spawn(move || {
                struct InflightGuard {
                    weak: std::sync::Weak<AppState>,
                    map_id: i32,
                }
                impl Drop for InflightGuard {
                    fn drop(&mut self) {
                        if let Some(st) = self.weak.upgrade() {
                            let mut rs = st.route_state.lock().unwrap_or_else(|e| e.into_inner());
                            rs.guide_enrich_inflight_maps.remove(&self.map_id);
                        }
                    }
                }
                let _guard = InflightGuard {
                    weak: weak.clone(),
                    map_id,
                };
                let collect_updates = |d: &RouteDocument| -> std::collections::HashMap<String, String> {
                    let mut updates = std::collections::HashMap::new();
                    for sec in &d.sections {
                        for s in &sec.stops {
                            if let Some(ref gid) = s.guide_pin_id {
                                updates.insert(s.id.clone(), gid.clone());
                            }
                        }
                    }
                    updates
                };
                let _matched =
                    enrich_route_doc_guide_pins(&cache_dir, &mut doc, None, None, None);
                let updates = collect_updates(&doc);
                let Some(st) = weak.upgrade() else {
                    return;
                };
                let (mut total_updated, active_to_refresh, mut cur_target) = {
                    let mut nav = st.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let upd = nav.update_route_guide_pins(&updates);
                    let refresh = nav
                        .active_route_doc()
                        .map(|(d, _)| d)
                        .filter(|d| d.map_id == map_id && route_doc_needs_guide_enrichment(d))
                        .cloned();
                    let cur = nav.current_target().cloned();
                    (upd, refresh, cur)
                };
                if let Some(mut active_doc) = active_to_refresh
                    && enrich_route_doc_guide_pins_cached_only(
                        &cache_dir,
                        &mut active_doc,
                        None,
                        None,
                        None,
                    ) > 0
                {
                    let active_updates = collect_updates(&active_doc);
                    let mut nav = st.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    total_updated += nav.update_route_guide_pins(&active_updates);
                    cur_target = nav.current_target().cloned();
                }
                if total_updated > 0 {
                    st.persist_active_route_state();
                    if let Some(ref cur) = cur_target
                        && cur.guide_pin_id.is_some()
                    {
                        st.ensure_guide(Some(cur));
                    }
                }
            });
        if spawn_res.is_err() {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            rs.guide_enrich_inflight_maps.remove(&map_id);
        }
    }

    pub fn handle_route_command(&self, payload: &Value) -> CoreResult<Value> {
        let req = payload.as_object().cloned().unwrap_or_default();
        let action = json_str_trimmed(req.get("action")).to_ascii_lowercase();
        let action = if action.is_empty() {
            if req.contains_key("sections")
                || req.contains_key("data")
                || req.contains_key("format")
                || req.contains_key("raw")
                || req.contains_key("document")
            {
                "load".to_owned()
            } else {
                "status".to_owned()
            }
        } else {
            action
        };

        match action.as_str() {
            "status" => {
                let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                Ok(nav.route_status_json())
            }
            "load" | "import" => {
                let caller_is_map_tab = json_truthy(req.get("_caller_is_map_tab"), false);
                let user_initiated = json_truthy(req.get("user_initiated"), false);
                if caller_is_map_tab && action == "load" && !user_initiated {
                    let has_saved_library_route = {
                        let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename.is_some()
                    };
                    if has_saved_library_route {
                        return Err(CoreError::InvalidArgument(
                            "Cannot overwrite active saved library route from background map tab"
                                .to_owned(),
                        ));
                    }
                }
                let maps_db = self.maps_db();
                let mut doc = parse_route_auto(payload, Some(&maps_db))?;
                localize_bettergi_stop_texts(&mut doc, &get_language());
                if !doc.source.provider.eq_ignore_ascii_case("hoyolab") {
                    let lang_tag = hoyolab_lang_tag(Some(&get_language()));
                    for sec in &mut doc.sections {
                        for stop in &mut sec.stops {
                            if !stop.note.is_empty() {
                                stop.note =
                                    text_for_hud_lang(&clean_guide_text(&stop.note), lang_tag);
                            }
                        }
                    }
                }
                let preserve_section = json_truthy(req.get("preserve_section"), false);
                let silent = json_truthy(req.get("silent"), false);
                let mut sec_idx = json_i64(req.get("section_index"))
                    .filter(|&v| v >= 0)
                    .map(|v| v as usize);
                let mut marked: Vec<String> = req
                    .get("marked_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();

                if let Some(sources) = req.get("community_sources").and_then(Value::as_array) {
                    for src_val in sources {
                        let pin_id = json_str_trimmed(src_val.get("pin_id"));
                        let doc_id = pin_id
                            .strip_prefix("appsample:")
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let type_code = json_str_trimmed(src_val.get("type_code"));
                        if let Some(doc_id) = doc_id
                            && let Some(source) = CommunitySource::appsample(&type_code, doc_id)
                        {
                            self.guide_fetcher.register_community_source(&pin_id, source);
                        }
                    }
                }

                let next_key = doc.suggested_filename();
                let saved_section_ts = {
                    let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    rs.legs.clear();
                    rs.legs_gen = rs.legs_gen.wrapping_add(1);
                    self.radar_legs_gen.fetch_add(1, Ordering::Release);
                    rs.last_route = Some(payload.clone());
                    rs.active_library_filename = None;
                    rs.active_route_key = Some(next_key.clone());
                    rs.persisted_state
                        .progress_by_key
                        .get(&next_key)
                        .map(|e| e.section_completed_at_ms.clone())
                        .unwrap_or_default()
                };
                if route_doc_needs_guide_enrichment(&doc) {
                    let _ = enrich_route_doc_guide_pins_cached_only(
                        &self.paths.cache_dir,
                        &mut doc,
                        None,
                        None,
                        None,
                    );
                }
                let st = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let mut same_route_ts = BTreeMap::new();
                    if let Some((cur_doc, cur_sec)) = nav.active_route_doc()
                        && cur_doc.source.provider == doc.source.provider
                        && cur_doc.source.path_id == doc.source.path_id
                        && !doc.sections.is_empty()
                    {
                        same_route_ts = nav.export_section_completed_at();
                        if sec_idx.is_none() && preserve_section {
                            sec_idx = Some(cur_sec.min(doc.sections.len().saturating_sub(1)));
                        }
                    }
                    marked.extend(nav.collected_ids.iter().cloned());
                    nav.load_route_document(doc, sec_idx, &marked);
                    let to_restore = if !same_route_ts.is_empty() {
                        &same_route_ts
                    } else {
                        &saved_section_ts
                    };
                    if !to_restore.is_empty() {
                        nav.restore_section_completed_at(to_restore);
                    }
                    nav.route_status_json()
                };
                *self
                    .restored_route_notice_pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                self.persist_active_route_state();
                self.push_route_state_update();
                self.record_diag_event(
                    "route_load",
                    &format!(
                        "provider={} map={} secs={}",
                        st.get("provider").and_then(Value::as_str).unwrap_or(""),
                        st.get("map_id").and_then(Value::as_i64).unwrap_or(0),
                        st.get("section_count").and_then(Value::as_u64).unwrap_or(0)
                    ),
                );
                if !silent {
                    self.notify_route_loaded_in_game(&st, 0);
                }
                Ok(st)
            }
            "sync_marked" => {
                let marked: Vec<String> = req
                    .get("marked_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let changed = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.sync_route_marked_ids(&marked)
                };
                let section_pushed = if changed {
                    self.maybe_notify_route_section_completion()
                } else {
                    false
                };
                let st = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .route_status_json();
                if changed && !section_pushed {
                    self.persist_active_route_state();
                    self.push_route_state_update();
                }
                Ok(st)
            }
            "section" => {
                let idx = json_i64(req.get("section_index")).unwrap_or(0).max(0) as usize;
                let (ok_sel, lock_cleared, st) = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let had_lock = nav.locked_target_pin().is_some();
                    let ok_sel = nav.select_route_section(idx);
                    let has_lock = nav.locked_target_pin().is_some();
                    (ok_sel, had_lock && !has_lock, nav.route_status_json())
                };
                if !ok_sel {
                    return Err(CoreError::InvalidArgument(format!(
                        "Invalid section_index: {idx}"
                    )));
                }
                if lock_cleared {
                    self.broadcast_target_lock_state();
                }
                self.persist_active_route_state();
                self.push_route_state_update();
                Ok(st)
            }
            "set_sections_enabled" => {
                let mut disabled_set: std::collections::HashSet<usize> =
                    std::collections::HashSet::new();
                if let Some(arr) = req.get("disabled_indices").and_then(Value::as_array) {
                    for v in arr {
                        if let Some(i) = json_i64(Some(v)).filter(|&i| i >= 0) {
                            disabled_set.insert(i as usize);
                        }
                    }
                } else if let Some(arr) = req.get("enabled_indices").and_then(Value::as_array) {
                    let enabled_set: std::collections::HashSet<usize> = arr
                        .iter()
                        .filter_map(|v| json_i64(Some(v)).filter(|&i| i >= 0).map(|i| i as usize))
                        .collect();
                    let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let sec_len = nav.active_route_doc().map_or(0, |(d, _)| d.sections.len());
                    for i in 0..sec_len {
                        if !enabled_set.contains(&i) {
                            disabled_set.insert(i);
                        }
                    }
                } else {
                    return Err(CoreError::InvalidArgument(
                        "Missing disabled_indices or enabled_indices".to_owned(),
                    ));
                }
                let (changed, lock_cleared, st) = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let had_lock = nav.locked_target_pin().is_some();
                    let chg = nav
                        .set_route_sections_enabled(&disabled_set)
                        .map_err(CoreError::InvalidArgument)?;
                    let has_lock = nav.locked_target_pin().is_some();
                    (chg, had_lock && !has_lock, nav.route_status_json())
                };
                if lock_cleared {
                    self.broadcast_target_lock_state();
                }
                if changed {
                    self.persist_active_route_state();
                    self.push_route_state_update();
                }
                Ok(st)
            }
            "reset" => {
                let (was_reset, st) = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let ok = nav.reset_route_progress();
                    (ok, nav.route_status_json())
                };
                if !was_reset {
                    return Err(CoreError::InvalidArgument("No active route".to_owned()));
                }
                {
                    let now_ms = current_epoch_ms();
                    let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(key) = rs.active_route_key.clone()
                        && let Some(entry) = rs.persisted_state.progress_by_key.get_mut(&key)
                    {
                        entry.last_reset_ms = now_ms;
                    }
                }
                self.persist_active_route_state();
                self.push_route_state_update();
                self.nav_flash("hud.flash.route_reset", HudPalette::Info, 2.8, &[]);
                Ok(st)
            }
            "reset_section" => {
                let sec_idx_opt = req
                    .get("section_index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                if req.get("section_index").is_some_and(|v| !v.is_null()) && sec_idx_opt.is_none() {
                    return Err(CoreError::InvalidArgument(
                        "Invalid section_index".to_owned(),
                    ));
                }
                let (reset_idx, st) = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(idx) = nav.reset_route_section_progress(sec_idx_opt) else {
                        return Err(CoreError::InvalidArgument(
                            "No active route or invalid section index".to_owned(),
                        ));
                    };
                    (idx, nav.route_status_json())
                };
                self.persist_active_route_state();
                self.push_route_state_update();
                let sec_label = format!("S{}", reset_idx + 1);
                self.nav_flash(
                    "hud.flash.route_section_reset",
                    HudPalette::Info,
                    2.4,
                    &[("sec", &sec_label)],
                );
                Ok(st)
            }
            "clear" => {
                self.mmap_overlay.hide();
                {
                    let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    rs.legs.clear();
                    rs.legs_gen = rs.legs_gen.wrapping_add(1);
                    self.radar_legs_gen.fetch_add(1, Ordering::Release);
                    rs.last_route = None;
                    rs.active_library_filename = None;
                    rs.active_route_key = None;
                }
                let st = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.clear_route_document();
                    nav.route_status_json()
                };
                *self
                    .restored_route_notice_pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                self.persist_active_route_state();
                self.push_route_state_update();
                self.record_diag_event("route_clear", "cleared");
                Ok(st)
            }
            "export" => {
                let only_enabled = json_truthy(req.get("only_enabled"), false);
                let filter_enabled = |d: &RouteDocument| -> RouteDocument {
                    let mut out = d.clone();
                    if only_enabled && out.sections.iter().any(|s| !s.disabled) {
                        out.sections.retain(|s| !s.disabled);
                        for (i, sec) in out.sections.iter_mut().enumerate() {
                            sec.index = i;
                        }
                    }
                    out
                };
                let fname = json_str_trimmed(req.get("filename"));
                if !fname.is_empty() {
                    let maps_db = self.maps_db();
                    let doc = load_saved_route(&self.paths.routes_dir(), &fname, Some(&maps_db))?;
                    let out = filter_enabled(&doc);
                    return Ok(json!({
                        "filename": out.suggested_filename(),
                        "doc": out.to_value()?,
                    }));
                }
                let doc = {
                    let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.active_route_doc()
                        .map(|(d, _)| d.clone())
                        .ok_or_else(|| CoreError::InvalidArgument("No active route".to_owned()))?
                };
                let out = filter_enabled(&doc);
                Ok(json!({
                    "filename": out.suggested_filename(),
                    "doc": out.to_value()?,
                }))
            }
            "save" => {
                let is_explicit = req.contains_key("doc")
                    || req.contains_key("document")
                    || req.contains_key("raw");
                let only_enabled = json_truthy(req.get("only_enabled"), false);
                let maps_db = self.maps_db();
                let mut doc = if is_explicit {
                    let candidate = req
                        .get("doc")
                        .or_else(|| req.get("document"))
                        .or_else(|| req.get("raw"))
                        .unwrap_or(payload);
                    parse_route_auto(candidate, Some(&maps_db))?
                } else {
                    let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.active_route_doc().map(|(d, _)| d.clone()).ok_or_else(|| {
                        CoreError::InvalidArgument("No active route".to_owned())
                    })?
                };
                if only_enabled && doc.sections.iter().any(|s| !s.disabled) {
                    doc.sections.retain(|s| !s.disabled);
                    for (i, sec) in doc.sections.iter_mut().enumerate() {
                        sec.index = i;
                    }
                }
                let custom_title = json_str_trimmed(req.get("title"));
                if !custom_title.is_empty() {
                    doc.title = custom_title;
                    doc.normalize_and_enrich(Some(&maps_db));
                }
                let _ = save_route_to_library(&self.paths.routes_dir(), &doc)?;
                self.invalidate_wm_disk_meta_cache();
                let fname = doc.suggested_filename();
                if !is_explicit && !only_enabled {
                    {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename = Some(fname.clone());
                        rs.active_route_key = Some(fname.clone());
                    }
                    self.persist_active_route_state();
                }
                Ok(json!({
                    "saved": true,
                    "filename": fname,
                    "title": doc.title,
                }))
            }
            "list_saved" => {
                let mut routes = list_saved_routes(&self.paths.routes_dir())?;
                let (active_fname, active_key, progress_map) = {
                    let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        rs.active_library_filename.clone(),
                        rs.active_route_key.clone(),
                        rs.persisted_state.progress_by_key.clone(),
                    )
                };
                for r in &mut routes {
                    r.is_active = active_fname.as_deref() == Some(r.filename.as_str())
                        || active_key.as_deref() == Some(r.filename.as_str());
                    if let Some(entry) = progress_map.get(&r.filename) {
                        r.done_count = entry.collected_ids.len().min(r.collectible_count);
                        r.active_section_idx = entry.active_section_idx;
                        r.last_used_ms = entry.updated_at_ms;
                        r.section_completed_at_ms = entry.section_completed_at_ms.clone();
                        r.last_completed_at_ms = entry
                            .section_completed_at_ms
                            .values()
                            .copied()
                            .max()
                            .unwrap_or(0);
                    }
                }
                // Routes the player runs come first; the rest keep newest-file order.
                routes.sort_by_key(|r| std::cmp::Reverse((r.is_active, r.last_used_ms)));
                Ok(json!({ "routes": routes }))
            }
            "load_saved" => {
                let fname = json_str_trimmed(req.get("filename"));
                if fname.is_empty() {
                    return Err(CoreError::InvalidArgument("Missing filename".to_owned()));
                }
                let maps_db = self.maps_db();
                let mut doc = load_saved_route(&self.paths.routes_dir(), &fname, Some(&maps_db))?;
                if route_doc_needs_guide_enrichment(&doc) {
                    let _ = enrich_route_doc_guide_pins_cached_only(
                        &self.paths.cache_dir,
                        &mut doc,
                        None,
                        None,
                        None,
                    );
                }
                let reset_flag = json_truthy(req.get("reset"), false);
                let silent = json_truthy(req.get("silent"), false);
                let saved_entry = if reset_flag {
                    None
                } else {
                    self.route_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .persisted_state
                        .progress_by_key
                        .get(&fname)
                        .cloned()
                };
                {
                    let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    rs.active_library_filename = Some(fname.clone());
                    rs.active_route_key = Some(fname.clone());
                    if reset_flag {
                        rs.persisted_state.progress_by_key.remove(&fname);
                    }
                }
                let doc_stop_ids: Vec<String> = doc
                    .sections
                    .iter()
                    .flat_map(|s| s.stops.iter().map(|st| st.id.clone()))
                    .collect();
                {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.clear_exclusions_for_ids(&doc_stop_ids);
                    let sec = saved_entry.as_ref().map(|e| e.active_section_idx);
                    let marked = saved_entry
                        .as_ref()
                        .map(|e| e.collected_ids.clone())
                        .unwrap_or_default();
                    nav.load_route_document(doc, sec, &marked);
                    if let Some(ref entry) = saved_entry {
                        nav.restore_route_progress(
                            entry.active_section_idx,
                            &entry.collected_ids,
                            &entry.passed_waypoints,
                        );
                        nav.restore_section_completed_at(&entry.section_completed_at_ms);
                    }
                }
                let respawned = self.restart_respawned_sections();
                let st = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .route_status_json();
                self.persist_active_route_state();
                self.push_route_state_update();
                if !silent {
                    self.notify_route_loaded_in_game(&st, respawned);
                }
                Ok(st)
            }
            "reset_saved" => {
                let fname = json_str_trimmed(req.get("filename"));
                if fname.is_empty() {
                    return Err(CoreError::InvalidArgument("Missing filename".to_owned()));
                }
                let maps_db = self.maps_db();
                let doc = load_saved_route(&self.paths.routes_dir(), &fname, Some(&maps_db))?;
                let doc_stop_ids: Vec<String> = doc
                    .sections
                    .iter()
                    .flat_map(|s| s.stops.iter().map(|st| st.id.clone()))
                    .collect();
                let now_ms = current_epoch_ms();
                let is_cur_active = {
                    let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = rs
                        .persisted_state
                        .progress_by_key
                        .entry(fname.clone())
                        .or_default();
                    entry.active_section_idx = 0;
                    entry.collected_ids.clear();
                    entry.passed_waypoints.clear();
                    entry.last_reset_ms = now_ms;
                    entry.updated_at_ms = now_ms;
                    entry.total_collectibles = doc.total_collectibles();
                    rs.active_library_filename.as_deref() == Some(fname.as_str())
                        || rs.active_route_key.as_deref() == Some(fname.as_str())
                };
                if is_cur_active {
                    let _ = self
                        .nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reset_route_progress();
                    self.push_route_state_update();
                } else {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.clear_exclusions_for_ids(&doc_stop_ids);
                }
                self.persist_active_route_state();
                Ok(json!({ "reset": true, "filename": fname }))
            }
            "set_auto_pass" => {
                let enabled = json_truthy(req.get("enabled"), true);
                let (_, _, save_res) = self.mutate_and_save_config(|cfg| {
                    cfg.route_auto_pass_farm = enabled;
                });
                save_res?;
                let st_opt = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.set_auto_pass_farm_collectibles(enabled);
                    nav.active_route_doc().map(|_| nav.route_status_json())
                };
                if st_opt.is_some() {
                    self.push_route_state_update();
                }
                Ok(json!({
                    "auto_pass_farm": enabled,
                    "route": st_opt.unwrap_or(Value::Null),
                }))
            }
            "set_auto_detour" => {
                let enabled = json_truthy(req.get("enabled"), false);
                let (_, _, save_res) = self.mutate_and_save_config(|cfg| {
                    cfg.route_auto_detour_nearby = enabled;
                });
                save_res?;
                let st_opt = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.set_auto_detour_nearby(enabled);
                    nav.active_route_doc().map(|_| nav.route_status_json())
                };
                if st_opt.is_some() {
                    self.push_route_state_update();
                }
                Ok(json!({
                    "auto_detour_nearby": enabled,
                    "route": st_opt.unwrap_or(Value::Null),
                }))
            }
            "open_routes_dir" => {
                let dir = self.paths.routes_dir();
                create_dir_all_no_reparse(&dir)?;
                ensure_no_reparse_in_path(&dir)?;
                #[cfg(windows)]
                {
                    let _ = gh_win32::sys_info::reveal_path_in_explorer(&dir);
                }
                #[cfg(not(windows))]
                {
                    let _ = gh_linux::sys_info::reveal_path_in_explorer(&dir);
                }
                Ok(json!({ "opened": true }))
            }
            "import_multi" => {
                let items = req
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(|| CoreError::InvalidArgument("Missing items array".to_owned()))?;
                if items.is_empty() {
                    return Err(CoreError::InvalidArgument("Empty items array".to_owned()));
                }
                if items.len() > 200 {
                    return Err(CoreError::InvalidArgument(
                        "Too many route files to merge (max 200)".to_owned(),
                    ));
                }
                let maps_db = self.maps_db();
                let mut docs = Vec::with_capacity(items.len());
                for item in items {
                    let mut doc = parse_route_auto(item, Some(&maps_db))?;
                    localize_bettergi_stop_texts(&mut doc, &get_language());
                    docs.push(doc);
                }
                let title = json_str_trimmed(req.get("title"));
                let filter_map = json_i64(req.get("map_id"))
                    .filter(|&m| m > 0)
                    .map(|m| m as i32);
                let mut merged = merge_route_documents(&title, docs, filter_map, Some(&maps_db))?;
                if route_doc_needs_guide_enrichment(&merged) {
                    let _ = enrich_route_doc_guide_pins_cached_only(
                        &self.paths.cache_dir,
                        &mut merged,
                        None,
                        None,
                        None,
                    );
                }
                let saved_filename = if json_truthy(req.get("save"), false) {
                    let _ = save_route_to_library(&self.paths.routes_dir(), &merged)?;
                    self.invalidate_wm_disk_meta_cache();
                    Some(merged.suggested_filename())
                } else {
                    None
                };
                let route = if json_truthy(req.get("activate"), true) {
                    let silent = json_truthy(req.get("silent"), false);
                    {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename = saved_filename.clone();
                        rs.active_route_key =
                            Some(saved_filename.clone().unwrap_or_else(|| merged.suggested_filename()));
                    }
                    self.activate_route_doc(merged.clone(), silent)
                } else {
                    Value::Null
                };
                Ok(json!({
                    "imported": true,
                    "document": merged.to_value()?,
                    "route": route,
                    "saved_filename": saved_filename,
                }))
            }
            "build_from_pins" => {
                let pins_val = req
                    .get("pins")
                    .ok_or_else(|| CoreError::InvalidArgument("Missing pins array".to_owned()))?;
                let pins: Vec<RoutePinInput> = serde_json::from_value(pins_val.clone())?;
                if pins.is_empty() {
                    return Err(CoreError::InvalidArgument("No pins supplied".to_owned()));
                }
                let title = json_str_trimmed(req.get("title"));
                let map_id = json_i64(req.get("map_id"))
                    .filter(|&m| m > 0)
                    .map(|m| m as i32)
                    .unwrap_or(2);
                let provider = json_str_trimmed(req.get("provider"));
                let optimize = json_truthy(req.get("optimize"), true);
                let cluster_by_teleport = json_truthy(req.get("cluster_by_teleport"), true);
                let max_stops_per_section = req
                    .get("max_stops_per_section")
                    .and_then(Value::as_u64)
                    .unwrap_or(18) as usize;
                let maps_db = self.maps_db();
                let doc = build_route_doc_from_pins(
                    &title,
                    map_id,
                    &provider,
                    &pins,
                    BuildRouteFromPinsOptions {
                        optimize,
                        cluster_by_teleport,
                        max_stops_per_section,
                    },
                    Some(&maps_db),
                )?;
                let saved_filename = if json_truthy(req.get("save"), false) {
                    let _ = save_route_to_library(&self.paths.routes_dir(), &doc)?;
                    self.invalidate_wm_disk_meta_cache();
                    Some(doc.suggested_filename())
                } else {
                    None
                };
                let route = if json_truthy(req.get("activate"), true) {
                    let silent = json_truthy(req.get("silent"), false);
                    {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename = saved_filename.clone();
                        rs.active_route_key =
                            Some(saved_filename.clone().unwrap_or_else(|| doc.suggested_filename()));
                    }
                    self.activate_route_doc(doc.clone(), silent)
                } else {
                    Value::Null
                };
                Ok(json!({
                    "built": true,
                    "document": doc.to_value()?,
                    "route": route,
                    "saved_filename": saved_filename,
                }))
            }
            "community_catalog" => {
                let lang = {
                    let raw_lang = json_str_trimmed(req.get("lang"));
                    if raw_lang.is_empty() {
                        get_language()
                    } else {
                        raw_lang
                    }
                };
                let cat = fetch_community_catalog(
                    &self.paths.cache_dir,
                    &CommunityCatalogRequest {
                        source: json_str_trimmed(req.get("source")),
                        category: json_str_trimmed(req.get("category")),
                        map_id: json_i64(req.get("map_id"))
                            .filter(|&m| m > 0)
                            .map(|m| m as i32),
                        lang,
                        query: json_str_trimmed(req.get("query")),
                        refresh: json_truthy(req.get("refresh"), false),
                        offset: req.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize,
                        limit: req.get("limit").and_then(Value::as_u64).unwrap_or(0) as usize,
                    },
                )?;
                Ok(serde_json::to_value(cat)?)
            }
            "community_preview" => {
                let source = json_str_trimmed(req.get("source"));
                let pack_id = json_str_trimmed(req.get("pack_id"));
                if source.is_empty() || pack_id.is_empty() {
                    return Err(CoreError::InvalidArgument(
                        "Missing source or pack_id".to_owned(),
                    ));
                }
                let lang = {
                    let raw_lang = json_str_trimmed(req.get("lang"));
                    if raw_lang.is_empty() {
                        get_language()
                    } else {
                        raw_lang
                    }
                };
                let maps_db = self.maps_db();
                let prev = preview_community_pack_with_db(
                    &self.paths.cache_dir,
                    &CommunityPreviewRequest {
                        source,
                        pack_id,
                        map_id: json_i64(req.get("map_id"))
                            .filter(|&m| m > 0)
                            .map(|m| m as i32),
                        lang,
                        refresh: json_truthy(req.get("refresh"), false),
                    },
                    Some(&maps_db),
                )?;
                Ok(serde_json::to_value(prev)?)
            }
            "community_progress" => {
                let job_id = json_str_trimmed(req.get("job_id"));
                if job_id.is_empty() {
                    return Err(CoreError::InvalidArgument("Missing job_id".to_owned()));
                }
                let prog = {
                    let reg = {
                        let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        Arc::clone(&rs.download_progress)
                    };
                    let guard = reg.lock().unwrap_or_else(|e| e.into_inner());
                    guard.get(&job_id).cloned()
                };
                Ok(serde_json::to_value(prog.unwrap_or(
                    CommunityDownloadProgress {
                        job_id,
                        ..Default::default()
                    },
                ))?)
            }
            "community_download" => {
                const MAX_CONCURRENT_COMMUNITY_DOWNLOADS: usize = 2;
                struct DownloadSlotGuard<'a>(&'a std::sync::atomic::AtomicUsize);
                impl Drop for DownloadSlotGuard<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let mut prev = self.community_download_active.load(Ordering::Acquire);
                loop {
                    if prev >= MAX_CONCURRENT_COMMUNITY_DOWNLOADS {
                        return Err(CoreError::Sync(
                            "Too many concurrent community downloads in progress (max 2)".to_owned(),
                        ));
                    }
                    match self.community_download_active.compare_exchange_weak(
                        prev,
                        prev + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break,
                        Err(actual) => prev = actual,
                    }
                }
                let _download_slot_guard = DownloadSlotGuard(&self.community_download_active);

                let source = json_str_trimmed(req.get("source"));
                let pack_id = json_str_trimmed(req.get("pack_id"));
                if source.is_empty() || pack_id.is_empty() {
                    return Err(CoreError::InvalidArgument(
                        "Missing source or pack_id".to_owned(),
                    ));
                }
                let lang = {
                    let raw_lang = json_str_trimmed(req.get("lang"));
                    if raw_lang.is_empty() {
                        get_language()
                    } else {
                        raw_lang
                    }
                };
                let title_raw = json_str_trimmed(req.get("title"));
                let share_raw = json_str_trimmed(req.get("share_url"));
                let selected_paths: Vec<String> = req
                    .get("selected_paths")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(250)
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let exclude_pin_ids: Vec<i64> = req
                    .get("exclude_pin_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(100_000)
                            .filter_map(|v| {
                                v.as_i64()
                                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                            })
                            .filter(|&id| id > 0)
                            .collect()
                    })
                    .unwrap_or_default();
                let job_id = {
                    let raw_j = json_str_trimmed(req.get("job_id"));
                    (!raw_j.is_empty()).then_some(raw_j)
                };
                let progress_reg = {
                    let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    Arc::clone(&rs.download_progress)
                };
                let out = download_community_route_detailed(
                    &self.paths.cache_dir,
                    &CommunityDownloadRequest {
                        source,
                        pack_id,
                        map_id: json_i64(req.get("map_id"))
                            .filter(|&m| m > 0)
                            .map(|m| m as i32),
                        lang,
                        title_override: (!title_raw.is_empty()).then_some(title_raw),
                        share_url: (!share_raw.is_empty()).then_some(share_raw),
                        max_files: req
                            .get("max_files")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize,
                        refresh: json_truthy(req.get("refresh"), false),
                        selected_paths,
                        job_id,
                        exclude_pin_ids,
                    },
                    Some(&self.maps_db()),
                    Some(&progress_reg),
                )?;
                let doc = out.doc;
                let saved_filename = if json_truthy(req.get("save"), false) {
                    let _ = save_route_to_library(&self.paths.routes_dir(), &doc)?;
                    self.invalidate_wm_disk_meta_cache();
                    Some(doc.suggested_filename())
                } else {
                    None
                };
                let route = if json_truthy(req.get("activate"), true) {
                    let silent = json_truthy(req.get("silent"), false);
                    let doc_stop_ids: Vec<String> = doc
                        .sections
                        .iter()
                        .flat_map(|s| s.stops.iter().map(|st| st.id.clone()))
                        .collect();
                    {
                        let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                        nav.clear_exclusions_for_ids(&doc_stop_ids);
                    }
                    {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename = saved_filename.clone();
                        rs.active_route_key =
                            Some(saved_filename.clone().unwrap_or_else(|| doc.suggested_filename()));
                    }
                    self.activate_route_doc(doc.clone(), silent)
                } else {
                    Value::Null
                };
                Ok(json!({
                    "downloaded": true,
                    "document": doc.to_value()?,
                    "route": route,
                    "saved_filename": saved_filename,
                    "downloaded_files": out.downloaded_files,
                    "total_selected_files": out.total_selected_files,
                    "truncated_files": out.truncated_files,
                    "total_pins_before_exclude": out.total_pins_before_exclude,
                    "excluded_pin_count": out.excluded_pin_count,
                }))
            }
            "delete_saved" => {
                let fname = json_str_trimmed(req.get("filename"));
                if fname.is_empty() {
                    return Err(CoreError::InvalidArgument("Missing filename".to_owned()));
                }
                let deleted = delete_saved_route(&self.paths.routes_dir(), &fname)?;
                if deleted {
                    self.invalidate_wm_disk_meta_cache();
                    let snapshot = {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.persisted_state.progress_by_key.remove(&fname);
                        if rs.active_library_filename.as_deref() == Some(fname.as_str()) {
                            rs.active_library_filename = None;
                            rs.persisted_state.active_filename = None;
                        }
                        rs.persisted_state.clone()
                    };
                    let _ = save_persisted_route_state(&self.paths.route_state_path(), &snapshot);
                }
                Ok(json!({ "deleted": deleted, "filename": fname }))
            }
            "parse_share_url" => {
                let url = json_str_trimmed(req.get("url"));
                if let Some((map_id, share_id)) = parse_hoyolab_route_share_url(&url) {
                    Ok(json!({
                        "map_id": map_id,
                        "share_id": share_id,
                        "url": url,
                    }))
                } else {
                    Err(CoreError::InvalidArgument(
                        "Invalid HoYoLAB interactive-map share URL".to_owned(),
                    ))
                }
            }
            other => Err(CoreError::InvalidArgument(format!(
                "Unsupported route action: {other}"
            ))),
        }
    }

    /// Route-guidance (or locked single-pin) scene for the registered M-Map `view`.
    pub fn build_mmap_guide_scene(
        &self,
        game_rect: RectI32,
        view: ViewTransform,
        mode: MMapOverlayMode,
        lang: &str,
    ) -> Option<MMapGuideScene> {
        if mode == MMapOverlayMode::Off {
            return None;
        }
        let (doc, active, done) = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut pin) = nav.locked_target_pin().cloned() {
                drop(nav);
                pin.name = self.resolve_pin_display_name(&pin, lang);
                let mname = self.localized_map_name(pin.map_id, "", lang);
                let maps_db = self.maps_db();
                let sdoc = build_single_pin_route_doc(&maps_db, &pin, &mname);
                let sdone = vec![vec![false; sdoc.sections.first().map_or(0, |s| s.stops.len())]];
                (sdoc, 0usize, sdone)
            } else {
                let (doc, active) = nav.active_route_doc()?;
                let done: Vec<Vec<bool>> = doc
                    .sections
                    .iter()
                    .enumerate()
                    .map(|(si, sec)| {
                        sec.stops
                            .iter()
                            .map(|st| nav.is_route_stop_done_in_section(si, &st.id))
                            .collect()
                    })
                    .collect();
                (doc.clone(), active, done)
            }
        };
        let route_map_name = self.localized_map_name(doc.map_id, &doc.map_name, lang);
        let view_map_name = self.localized_map_name(view.map_id, "", lang);
        compute_guide_scene(&GuideInput {
            doc: &doc,
            active,
            done: &done,
            view,
            game_rect,
            mode,
            lang,
            route_map_name: &route_map_name,
            view_map_name: &view_map_name,
        })
    }

    /// Text-only M-Map banner (route/locked pin, section, area / map to go to) for when no view is
    /// registered or the map drawer is open.
    pub fn build_mmap_fallback_scene(
        &self,
        game_rect: RectI32,
        mode: MMapOverlayMode,
        lang: &str,
        drawer_open: bool,
    ) -> Option<MMapGuideScene> {
        if mode == MMapOverlayMode::Off {
            return None;
        }
        let (doc, active) = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut pin) = nav.locked_target_pin().cloned() {
                drop(nav);
                pin.name = self.resolve_pin_display_name(&pin, lang);
                let mname = self.localized_map_name(pin.map_id, "", lang);
                let maps_db = self.maps_db();
                (build_single_pin_route_doc(&maps_db, &pin, &mname), 0usize)
            } else {
                let (doc, active) = nav.active_route_doc()?;
                (doc.clone(), active)
            }
        };
        let route_map_name = self.localized_map_name(doc.map_id, &doc.map_name, lang);
        let maps_db = self.maps_db();
        let region = section_area_name(&maps_db, &doc, active, lang);
        compute_fallback_scene(&FallbackInput {
            doc: &doc,
            active,
            game_rect,
            mode,
            lang,
            route_map_name: &route_map_name,
            region_name: region.as_deref(),
            drawer_open,
        })
    }

    fn localized_map_name(&self, map_id: i32, raw: &str, lang: &str) -> String {
        let maps_db = self.maps_db();
        let raw = if raw.trim().is_empty() {
            maps_db.map_name(map_id).unwrap_or("")
        } else {
            raw
        };
        HoYoLABLabelCatalog::get_map_name(map_id, Some(lang), raw)
    }

    pub fn resolve_pin_display_name(&self, pin: &NavPin, lang: &str) -> String {
        let localized = pin
            .label_id
            .and_then(|v| i32::try_from(v).ok())
            .and_then(|lid| self.label_catalog.get_label(pin.map_id, Some(lid), Some(lang)));
        resolve_localized_pin_name(pin, localized.as_deref(), lang)
    }

    pub fn localized_pin_for_wire(&self, pin: &NavPin, lang: &str) -> NavPin {
        let localized = pin
            .label_id
            .and_then(|v| i32::try_from(v).ok())
            .and_then(|lid| self.label_catalog.get_label(pin.map_id, Some(lid), Some(lang)));
        let effective = effective_localized_label_for_pin(pin, localized.as_deref(), lang);
        let mut out = pin.clone();
        out.name = resolve_localized_pin_name(pin, localized.as_deref(), lang);
        if let Some(cat) = effective
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            out.category = cat;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn localize_floor(
        &self,
        map_id: i32,
        floor_id: Option<i32>,
        raw_short: &str,
        raw_full: Option<&str>,
        is_underground: bool,
        lang: &str,
    ) -> LocalizedFloor {
        let maps_db = self.maps_db();
        localize_floor_names(
            &maps_db,
            &self.label_catalog,
            map_id,
            floor_id,
            raw_short,
            raw_full,
            is_underground,
            lang,
        )
    }

    pub fn localize_area(
        &self,
        map_id: i32,
        area_id: Option<i32>,
        raw_area_name: Option<&str>,
        lang: &str,
    ) -> Option<String> {
        let maps_db = self.maps_db();
        localize_area_name(
            &maps_db,
            &self.label_catalog,
            map_id,
            area_id,
            raw_area_name,
            lang,
        )
    }

    pub fn prefetch_map_locales_for_lang(&self, lang: &str) {
        if lang.trim().to_ascii_lowercase().starts_with("vi") {
            return;
        }
        let maps_db = self.maps_db();
        let mut map_ids: Vec<i32> = maps_db
            .maps
            .iter()
            .filter(|&(&mid, meta)| mid == 2 || !meta.point_groups.is_empty())
            .map(|(&mid, _)| mid)
            .collect();
        if map_ids.is_empty() {
            map_ids.push(2);
        }
        for mid in map_ids {
            self.label_catalog.prefetch_map_locale(mid, Some(lang));
        }
    }

    pub fn refresh_last_sync_localization(&self, lang: &str) {
        if let Some(last_sync) = self.server.last_sync_info()
            && let Some(mid) = json_i64(last_sync.get("map_id")).map(|m| m as i32)
        {
            let loc_map = HoYoLABLabelCatalog::get_map_name(mid, Some(lang), "");
            let area_id = json_i64(last_sync.get("area_id")).map(|a| a as i32);
            let prev_area = last_sync.get("area_name").and_then(Value::as_str);
            let loc_area = area_id
                .filter(|&a| a > 0)
                .and_then(|aid| self.localize_area(mid, Some(aid), prev_area, lang));
            let is_ug = json_truthy(last_sync.get("is_underground"), false);
            let floor_id = json_i64(last_sync.get("floor_id")).map(|f| f as i32);
            let prev_floor = last_sync.get("floor").and_then(Value::as_str);
            let loc_floor = if is_ug && floor_id.is_some_and(|f| f > 0) {
                let lf = self.localize_floor(
                    mid,
                    floor_id,
                    prev_floor.unwrap_or(""),
                    prev_floor,
                    true,
                    lang,
                );
                lf.full.or(Some(lf.short))
            } else {
                None
            };
            self.server.update_last_sync_localized(
                mid,
                &loc_map,
                loc_area.as_deref(),
                loc_floor.as_deref(),
            );
        }

        let pos_snap = {
            self.game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_pos
                .clone()
        };
        if let Some(Value::Object(ref pos_obj)) = pos_snap {
            let mid = json_i64(pos_obj.get("map_id")).map(|m| m as i32).unwrap_or(2);
            let area_id = json_i64(pos_obj.get("area_id")).map(|a| a as i32);
            let prev_area = pos_obj.get("area_name").and_then(Value::as_str);
            let new_area = area_id
                .filter(|&a| a > 0)
                .and_then(|aid| self.localize_area(mid, Some(aid), prev_area, lang));
            let is_ug = json_truthy(pos_obj.get("is_underground"), false);
            let floor_id = json_i64(pos_obj.get("floor_id")).map(|f| f as i32);
            let prev_floor = pos_obj.get("floor_name").and_then(Value::as_str);
            let new_floor = if is_ug && floor_id.is_some_and(|f| f > 0) {
                Some(
                    self.localize_floor(
                        mid,
                        floor_id,
                        prev_floor.unwrap_or(""),
                        None,
                        true,
                        lang,
                    )
                    .short,
                )
            } else {
                None
            };
            if new_area.is_some() || new_floor.is_some() {
                let mut gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(Value::Object(ref mut obj)) = gs.last_pos {
                    if let Some(area) = new_area {
                        obj.insert("area_name".to_owned(), Value::String(area));
                    }
                    if let Some(floor) = new_floor {
                        obj.insert("floor_name".to_owned(), Value::String(floor));
                    }
                }
            }
        }
    }

    pub fn apply_map_m_anchor(&self, res: &LocateResult) {
        self.apply_map_m_anchor_at(res, self.start_instant.elapsed().as_secs_f64());
    }

    pub fn apply_map_m_anchor_at(&self, res: &LocateResult, now_s: f64) {
        if !res.has_world_coords {
            return;
        }
        let Some(world_x) = res.world_x else {
            return;
        };
        let Some(world_y) = res.world_y else {
            return;
        };
        let map_id = res.map_id.unwrap_or(2);
        let is_ug = res.is_underground;
        let floor_id = res.floor_id;
        let lang = get_language();
        let floor_name = self
            .localize_floor(
                map_id,
                floor_id,
                &res.floor_short,
                res.hoyolab_floor_name.as_deref(),
                is_ug,
                &lang,
            )
            .short;
        let area_name = self.localize_area(map_id, res.area_id, res.area_name.as_deref(), &lang);

        let pos_info = json!({
            "map_id": map_id,
            "area_id": res.area_id,
            "area_name": area_name,
            "lat": world_y,
            "lng": world_x,
            "world_x": world_x,
            "world_y": world_y,
            "heading": res.heading,
            "camera_heading": res.heading,
            "view_heading": res.heading,
            "is_underground": is_ug,
            "group_id": res.group_id,
            "floor_id": floor_id,
            "floor_name": floor_name,
        });
        {
            let mut gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos = Some(pos_info);
        }

        {
            let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ref mut tracker, ref mut last_ts)) = *guard {
                let ts = if now_s < *last_ts { *last_ts } else { now_s };
                *last_ts = ts;
                let _ = tracker.set_map_m_anchor(
                    map_id,
                    world_x,
                    world_y,
                    is_ug,
                    floor_id,
                    &floor_name,
                    Some(ts),
                );
            }
        }

        self.anchor_seq.fetch_add(1, Ordering::AcqRel);
        if self.pin_source_mode() == "no_browser_local"
            && !self.refresh_local_pins_from_loaded_index(map_id, world_y, world_x)
        {
            self.local_catalog.ensure_map_loading_async(map_id, None);
        }
        let fid_str = floor_id.map(|f| f.to_string());
        {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let _ = nav.compute_guidance(
                world_y,
                world_x,
                Some(res.heading),
                map_id,
                fid_str.as_deref(),
                is_ug,
                "TRACKING",
                &floor_name,
            );
        }
        self.prefetch_underground_overlays_around(map_id, world_x, world_y);
        if self.radar_active.load(Ordering::Acquire) {
            self.prefetch_radar_tiles_around(map_id, world_x, world_y);
        }
        let wm_refreshed = if self.world_map.is_open() {
            self.push_world_map_player_ex(
                map_id,
                world_x,
                world_y,
                Some(res.heading),
                Some(res.heading),
                is_ug,
                floor_id,
                floor_name.clone(),
                true,
            )
        } else {
            false
        };
        self.broadcast_active_target_state(false);
        if !wm_refreshed {
            self.refresh_world_map_if_open();
        }
        self.push_lan_snapshot(true);
    }

    /// Manually anchors player position & floor from the web map (and optionally locks floor).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_manual_anchor(
        &self,
        map_id: i32,
        world_x: f64,
        world_y: f64,
        is_underground: bool,
        group_id: Option<i32>,
        floor_id: Option<i32>,
        floor_name: Option<&str>,
        lock_floor: bool,
    ) -> CoreResult<Value> {
        if !world_x.is_finite() || !world_y.is_finite() {
            return Err(CoreError::InvalidArgument(
                "Manual location requires finite coordinates".to_owned(),
            ));
        }
        let maps_db = self.maps_db();
        let eff_map_id = if map_id > 0 { map_id } else { 2 };
        let has_map_meta = maps_db.map(eff_map_id).is_some();
        let eff_fid = if is_underground {
            floor_id
                .filter(|&f| {
                    f > 0 && (!has_map_meta || maps_db.get_floor_overlay(eff_map_id, f, None).is_some())
                })
                .or_else(|| {
                    maps_db
                        .infer_unique_underground_floor(eff_map_id, world_y, world_x, 20.0)
                        .map(|(fid, _)| fid)
                })
                .or_else(|| {
                    let mut cands = maps_db
                        .find_overlapping_floors(eff_map_id, world_x, world_y, 20.0);
                    cands.sort_by(|a, b| {
                        let ia = a.lx <= world_x && world_x <= a.rx && a.ly <= world_y && world_y <= a.ry;
                        let ib = b.lx <= world_x && world_x <= b.rx && b.ly <= world_y && world_y <= b.ry;
                        ib.cmp(&ia).then_with(|| {
                            let aa = (a.rx - a.lx) * (a.ry - a.ly);
                            let ab = (b.rx - b.lx) * (b.ry - b.ly);
                            aa.total_cmp(&ab)
                        })
                    });
                    cands.first().map(|r| r.floor_id)
                })
        } else {
            None
        };
        let eff_gid = if is_underground {
            group_id
                .filter(|&g| g > 0)
                .or_else(|| eff_fid.and_then(|f| maps_db.resolve_floor_group_id(eff_map_id, f)))
        } else {
            None
        };
        let lang = get_language();
        let supplied_name = floor_name.map(str::trim).filter(|s| !s.is_empty());
        let eff_fname = if is_underground {
            if let Some(s) = supplied_name {
                s.to_owned()
            } else if eff_fid.is_some() {
                self.localize_floor(eff_map_id, eff_fid, "", None, true, &lang)
                    .short
            } else {
                "B1".to_owned()
            }
        } else {
            "G".to_owned()
        };
        let (eff_area_id, raw_area_name) = maps_db
            .nearest_area_for_pos(eff_map_id, world_x, world_y)
            .map(|(aid, aname)| (Some(aid), aname))
            .unwrap_or((None, None));
        let eff_area_name =
            self.localize_area(eff_map_id, eff_area_id, raw_area_name.as_deref(), &lang);
        let eff_map_name = HoYoLABLabelCatalog::get_map_name(
            eff_map_id,
            Some(&lang),
            maps_db.map_name(eff_map_id).unwrap_or(""),
        );

        self.prefetch_underground_overlays_around(eff_map_id, world_x, world_y);
        self.prefetch_radar_tiles_around(eff_map_id, world_x, world_y);

        let now_s = self.start_instant.elapsed().as_secs_f64();
        let heading_opt = {
            let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos
                .as_ref()
                .and_then(|lp| lp.get("heading").and_then(Value::as_f64))
                .filter(|v| v.is_finite())
        };
        let pos_info = json!({
            "map_id": eff_map_id,
            "area_id": eff_area_id,
            "area_name": eff_area_name,
            "lat": world_y,
            "lng": world_x,
            "world_x": world_x,
            "world_y": world_y,
            "heading": heading_opt,
            "camera_heading": heading_opt,
            "view_heading": heading_opt,
            "is_underground": is_underground,
            "group_id": eff_gid,
            "floor_id": eff_fid,
            "floor_name": eff_fname,
        });
        {
            let mut gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos = Some(pos_info);
        }
        {
            let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ref mut tracker, ref mut last_ts)) = *guard {
                let ts = if now_s < *last_ts { *last_ts } else { now_s };
                *last_ts = ts;
                tracker
                    .set_manual_anchor(
                        eff_map_id,
                        world_x,
                        world_y,
                        is_underground,
                        eff_fid,
                        &eff_fname,
                        lock_floor,
                        Some(ts),
                    )
                    .map_err(|e| CoreError::InvalidArgument(e.to_string()))?;
            }
        }
        self.anchor_seq.fetch_add(1, Ordering::AcqRel);
        if self.pin_source_mode() == "no_browser_local"
            && !self.refresh_local_pins_from_loaded_index(eff_map_id, world_y, world_x)
        {
            self.local_catalog.ensure_map_loading_async(eff_map_id, None);
        }
        let eff_fid_str = eff_fid.map(|f| f.to_string());
        {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let _ = nav.compute_guidance(
                world_y,
                world_x,
                heading_opt,
                eff_map_id,
                eff_fid_str.as_deref(),
                is_underground,
                "TRACKING",
                &eff_fname,
            );
        }
        let wm_refreshed = if self.world_map.is_open() {
            self.push_world_map_player_ex(
                eff_map_id,
                world_x,
                world_y,
                heading_opt,
                heading_opt,
                is_underground,
                eff_fid,
                eff_fname.clone(),
                true,
            )
        } else {
            false
        };
        let payload = json!({
            "type": "SYNC_POSITION_ONLY",
            "source": "manual",
            "detected": true,
            "has_world_coords": true,
            "map_id": eff_map_id,
            "map_name": eff_map_name,
            "area_id": eff_area_id,
            "area_name": eff_area_name,
            "world_x": world_x,
            "world_y": world_y,
            "lat": world_y,
            "lng": world_x,
            "heading": heading_opt,
            "is_underground": is_underground,
            "group_id": eff_gid,
            "floor_id": eff_fid,
            "floor_short": eff_fname,
            "floor_name": eff_fname,
            "manual_floor_locked": lock_floor,
        });
        self.server.broadcast(payload, false, false);
        self.broadcast_active_target_state(false);
        if !wm_refreshed {
            self.refresh_world_map_if_open();
        }
        self.push_lan_snapshot(true);
        let _ = self.audio.play_cue(AudioCue::MapSync, "info", false);
        self.nav_flash(
            "hud.flash.manual_location_set",
            HudPalette::Info,
            2.4,
            &[("floor", &eff_fname)],
        );
        Ok(json!({
            "ok": true,
            "action": "set_manual_location",
            "map_id": eff_map_id,
            "lat": world_y,
            "lng": world_x,
            "world_x": world_x,
            "world_y": world_y,
            "is_underground": is_underground,
            "group_id": eff_gid,
            "floor_id": eff_fid,
            "floor_name": eff_fname,
            "manual_floor_locked": lock_floor,
        }))
    }

    pub fn clear_floor_cycle(&self) -> bool {
        self.floor_cycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some()
    }

    /// Clears any active manual floor lock on the minimap tracker.
    pub fn clear_manual_floor_lock(&self) -> bool {
        let cycle_cleared = self.clear_floor_cycle();
        let (has_tracker, tracker_cleared) = {
            let mut guard = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some((tr, _)) => (true, tr.clear_manual_floor_lock()),
                None => (false, false),
            }
        };
        let cleared = tracker_cleared || (!has_tracker && cycle_cleared);
        if cleared {
            self.server.broadcast(
                json!({
                    "type": "MANUAL_FLOOR_LOCK_UPDATED",
                    "locked": false,
                }),
                false,
                false,
            );
            self.nav_flash(
                "hud.flash.manual_floor_unlocked",
                HudPalette::Info,
                2.0,
                &[],
            );
            self.refresh_world_map_if_open();
        }
        cleared
    }

    /// Labels for the Mini-HUD hints: controller buttons while the game shows its controller
    /// HUD, keys otherwise. A controller can stay plugged in while the player uses the keyboard.
    pub fn resolve_nav_hud_labels(&self) -> (String, String, String, String) {
        let use_gamepad = self.nav_hud.is_gamepad_mode();
        let gp_cfg = self.config.read().unwrap_or_else(|e| e.into_inner()).gamepad.clone();
        let snap = self.gamepad_mgr.telemetry_snapshot();
        let style = GamepadGlyphStyle::from_str_lossy(&snap.detected_glyph_style);

        let resolve = |act: &str| -> String {
            if use_gamepad
                && gp_cfg.enabled
                && let Some(raw) = gp_cfg.bindings.get(act)
                && !raw.trim().is_empty()
            {
                let disp = format_gamepad_combo_display(raw, style);
                if !disp.is_empty() {
                    return disp;
                }
            }
            self.hotkey_mgr.get_display_name(act)
        };

        (
            resolve("nav_mark"),
            resolve("nav_guide"),
            resolve("nav_layout"),
            resolve("nav_guide_next"),
        )
    }

    /// Follows the game when it switches between its keyboard and controller HUD.
    pub fn set_game_gamepad_hud(&self, gamepad: bool) {
        self.nav_hud.set_gamepad_mode(gamepad);
        self.refresh_nav_hud_labels();
    }

    pub fn refresh_nav_hud_labels(&self) -> CachedHudLabels {
        let lang = get_language();
        let (mark, guide, layout, guide_next) = self.resolve_nav_hud_labels();
        let layout_hk = self.hotkey_mgr.get_display_name("nav_layout");
        let radar_edit_hint = t_lang("radar.edit.hint", Some(&lang), &[("hotkey", &layout_hk)]);
        let cached = CachedHudLabels {
            lang,
            mark,
            guide,
            layout,
            guide_next,
            radar_edit_hint,
        };
        self.nav_hud.set_hotkey_labels(
            Some(&cached.mark),
            Some(&cached.guide),
            Some(&cached.layout),
        );
        self.nav_hud
            .set_guide_next_hotkey_label(&cached.guide_next);
        self.refresh_radar_edit_texts(&cached.radar_edit_hint);
        *self
            .cached_hud_labels
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cached.clone());
        cached
    }

    pub fn refresh_radar_edit_texts(&self, edit_hint: &str) {
        if let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.refresh_edit_texts(edit_hint.to_owned(), t("radar.edit.no_position", &[]));
        }
    }

    fn current_cached_hud_labels(&self) -> CachedHudLabels {
        let lang = get_language();
        if let Some(hit) = self
            .cached_hud_labels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|c| c.lang == lang)
            .cloned()
        {
            return hit;
        }
        self.refresh_nav_hud_labels()
    }

    pub fn cached_nav_hud_labels(&self) -> (String, String, String, String) {
        let c = self.current_cached_hud_labels();
        (c.mark, c.guide, c.layout, c.guide_next)
    }

    pub fn cached_radar_edit_hint(&self) -> String {
        self.current_cached_hud_labels().radar_edit_hint
    }

    pub fn nav_flash(&self, key: &str, kind: HudPalette, duration_s: f64, args: &[(&str, &str)]) {
        self.nav_hud.flash(&t(key, args), kind, duration_s);
    }

    fn apply_guide_inner(&self, target_pin_id: &str, guide: &PinGuide, replace_fields: bool) {
        let cur_id = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pin) = nav.get_pin_mut(target_pin_id) {
                if replace_fields {
                    pin.description = guide.description.clone();
                    pin.image_url = guide.image_url.clone();
                } else {
                    merge_guide_into_pin(pin, guide);
                }
            }
            nav.current_target().map(|p| p.id.clone())
        };
        let img_decoded = if let Some(ref bytes) = guide.image_bytes
            && !guide.image_url.is_empty()
        {
            self.nav_hud.put_guide_image(&guide.image_url, bytes)
        } else {
            false
        };
        if cur_id.as_deref() == Some(target_pin_id) {
            let status = if guide.ok && (!guide.description.is_empty() || img_decoded) {
                "ready"
            } else if !guide.ok || (!guide.image_url.is_empty() && !img_decoded) {
                "error"
            } else {
                "empty"
            };
            self.nav_hud.set_guide_status(status);
            self.nav_hud.set_guide_suggestion(
                guide.suggestion.map(|(i, n)| (target_pin_id, i, n)),
            );
        }
    }

    pub fn apply_guide_for(&self, target_pin_id: &str, guide: &PinGuide) {
        self.apply_guide_inner(target_pin_id, guide, false);
    }

    pub fn apply_guide_preview_for(&self, target_pin_id: &str, guide: &PinGuide) {
        self.apply_guide_inner(target_pin_id, guide, true);
    }

    pub fn apply_guide(&self, guide: &PinGuide) {
        self.apply_guide_for(&guide.pin_id, guide);
    }

    fn deliver_guide_to_targets(
        self: &Arc<Self>,
        display_pin_id: &str,
        source_pin_id: &str,
        preview_lead: Option<&str>,
        hid_opt: Option<&str>,
        guide: &PinGuide,
    ) {
        let replace_fields = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_guide_source
            != "auto"
            && (!guide.description.is_empty() || !guide.image_url.is_empty());
        self.apply_guide_inner(source_pin_id, guide, replace_fields);
        if let Some(lead) = preview_lead
            && display_pin_id != source_pin_id
        {
            let mut preview = guide.clone();
            if !preview.description.is_empty() || !preview.image_url.is_empty() {
                preview = Self::with_fallback_lead_text(preview, lead);
            }
            self.apply_guide_preview_for(display_pin_id, &preview);
            let cur_nav_preview_id = {
                let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                nav.current_target()
                    .map(|p| p.id.clone())
                    .filter(|cid| cid != display_pin_id && cid != source_pin_id)
                    .filter(|cid| {
                        nav.upcoming_collectible_for_nav_only_stop(cid)
                            .is_some_and(|u| u.id == source_pin_id)
                    })
            };
            if let Some(cur_id) = cur_nav_preview_id {
                self.apply_guide_preview_for(&cur_id, &preview);
            }
        }
        if let Some(hid) = hid_opt {
            let shared_cur_id = {
                let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                nav.current_target()
                    .filter(|p| {
                        p.id != source_pin_id
                            && p.guide_pin_id.as_deref() == Some(hid)
                    })
                    .map(|p| p.id.clone())
            };
            if let Some(cur_id) = shared_cur_id {
                self.apply_guide_inner(&cur_id, guide, replace_fields);
            }
        }
        if guide.video_url.is_some()
            && self.is_guide_video_enabled()
            && self.nav_hud.is_guide_open()
        {
            self.sync_guide_video_for_current_target();
        }
    }

    pub fn is_guide_video_enabled(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_guide_video_enabled
    }

    fn resolve_guide_source_pin(&self, pin: &NavPin) -> NavPin {
        self.nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upcoming_collectible_for_nav_only_stop(&pin.id)
            .unwrap_or_else(|| pin.clone())
    }

    /// Returns whether a fetch was started.
    fn maybe_spawn_kongying_video_hydration(self: &Arc<Self>, map_id: i32) -> bool {
        if self
            .kongying_video_index
            .is_up_to_date(&self.paths.cache_dir, &self.maps_db(), map_id)
        {
            return false;
        }
        let runtime = {
            let st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.runtime.clone()
        };
        let Some(runtime) = runtime else {
            return false;
        };
        let online_allowed = {
            let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
            cfg.nav_hud_guide_video_enabled
                && cfg.hoyolab_sync.auto_check_on_startup
                && !cfg
                    .hoyolab_sync
                    .auto_update_mode
                    .eq_ignore_ascii_case("off")
        };
        if !online_allowed || !self.server.has_active_client(30.0) {
            return false;
        }
        {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let failed_recently = st
                .kongying_failed_at
                .get(&map_id)
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(300));
            if failed_recently || !st.kongying_fetching_maps.insert(map_id) {
                return false;
            }
        }
        let state_weak = Arc::downgrade(self);
        let cache_dir = self.paths.cache_dir.clone();
        runtime.spawn(async move {
            let res = gh_net::cross_map_service::ensure_kongying_video_catalog_cached(
                &cache_dir,
                i64::from(map_id),
            )
            .await;
            if let Some(st) = state_weak.upgrade() {
                {
                    let mut gv = st
                        .guide_video_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    gv.kongying_fetching_maps.remove(&map_id);
                    if res.is_err() {
                        gv.kongying_failed_at.insert(map_id, Instant::now());
                    }
                }
                if let Ok(count) = res
                    && count > 0
                {
                    st.kongying_video_index.invalidate_map(map_id);
                    if st.is_guide_video_enabled() && st.nav_hud.is_guide_open() {
                        st.sync_guide_video_for_current_target();
                    }
                }
            }
        });
        true
    }

    /// The user has just switched the feature on (or allowed the video sites): forget earlier
    /// failures, and fetch the current map's video list so the first `Alt+H` does not wait for it.
    pub fn on_guide_video_switched_on(self: &Arc<Self>) {
        {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.image_only_pin_id = None;
            st.kongying_failed_at.clear();
        }
        let target_map = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_target()
            .map(|p| p.map_id);
        let map_id = target_map.unwrap_or_else(|| {
            self.game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_pos
                .as_ref()
                .and_then(|v| json_i64(v.get("map_id")))
                .map_or(2, |id| id as i32)
        });
        self.maybe_spawn_kongying_video_hydration(map_id);
    }

    /// Strict verified video lookup across all 3 map providers (Route/Kongying direct URL ->
    /// AppSample vote>=5 comment -> nearby AppSample -> calibrated Kongying spatial+semantic).
    pub fn resolve_verified_video_for_pin(
        self: &Arc<Self>,
        source_pin: &NavPin,
    ) -> Option<VerifiedVideoUrl> {
        if !source_pin.video_url.trim().is_empty()
            && let Some(v) = parse_verified_video_url(&source_pin.video_url)
        {
            let tag = if source_pin.id.starts_with("kongying:") {
                "kongying"
            } else {
                "route"
            };
            self.maybe_spawn_kongying_video_hydration(source_pin.map_id);
            return Some(self.kongying_video_index.with_part(
                &self.paths.cache_dir,
                &self.maps_db(),
                source_pin.map_id,
                v.with_source(tag),
            ));
        }

        if let Some(raw) = self.guide_fetcher.community_video_url(&source_pin.id, None)
            && let Some(v) = parse_verified_video_url(&raw)
        {
            return Some(v.with_source("appsample"));
        }

        if let Some((as_id, _, _)) = self.find_nearby_appsample_guide_pin(source_pin)
            && let Some(raw) = self.guide_fetcher.community_video_url(&as_id, None)
            && let Some(v) = parse_verified_video_url(&raw)
        {
            return Some(v.with_source("appsample"));
        }

        self.maybe_spawn_kongying_video_hydration(source_pin.map_id);
        self.kongying_video_index.lookup(
            &self.paths.cache_dir,
            &self.maps_db(),
            source_pin.map_id,
            source_pin.lng,
            source_pin.lat,
            source_pin.is_underground,
            source_pin.label_id,
            source_pin.parent_label_id,
        )
    }

    fn keep_video_playback_stats(
        &self,
        finished: Option<VideoPlaybackStats>,
        runtime: Option<&tokio::runtime::Handle>,
    ) {
        if let (Some(stats), Some(runtime)) = (finished, runtime) {
            let session = stats.to_json(self.nav_hud.guide_video_gaps_ms().1);
            let path = self.paths.cache_dir.join("guide_video_stats.json");
            runtime.spawn_blocking(move || save_video_playback_stats(&path, session));
        }
    }

    pub fn stop_guide_video(&self, broadcast_close: bool, clear_image_only: bool) {
        let had_active = {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let was = st.active_session_id != 0 || st.active_video.is_some();
            if was {
                let finished = st.playback.take();
                self.keep_video_playback_stats(finished, st.runtime.as_ref());
                st.last_watched_at = Some(Instant::now());
                st.preloaded_url = None;
            }
            st.active_session_id = 0;
            st.active_pin_id = None;
            st.active_video = None;
            st.last_frame_at = None;
            if clear_image_only {
                st.image_only_pin_id = None;
            }
            was
        };
        self.nav_hud.clear_guide_video();
        if broadcast_close && had_active {
            self.server.broadcast(
                json!({
                    "type": "GUIDE_VIDEO_CMD",
                    "action": "close",
                }),
                false,
                false,
            );
        }
    }

    fn start_guide_video_for_pin(self: &Arc<Self>, source_pin: &NavPin, video: VerifiedVideoUrl) {
        let session_id = {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.next_session_id = st.next_session_id.saturating_add(1).max(1);
            let sid = st.next_session_id;
            let finished = st.playback.replace(VideoPlaybackStats::new(video.provider.as_str()));
            self.keep_video_playback_stats(finished, st.runtime.as_ref());
            st.active_session_id = sid;
            st.active_pin_id = Some(source_pin.id.clone());
            st.active_video = Some(video.clone());
            st.image_only_pin_id = None;
            st.last_frame_at = None;
            st.no_permission = false;
            sid
        };
        self.nav_hud.set_guide_video_state(GuideVideoHudState {
            active: true,
            available_on_pin: true,
            session_id,
            provider_label: video.provider.display_name().to_owned(),
            loading: true,
            ad_playing: false,
            paused: false,
            muted: true,
            playback_rate_x100: 100,
            current_time_s: f64::from(video.play_from_secs()),
            duration_s: 0.0,
            frame: None,
            frame_seq: 0,
            control_override_until: None,
            seek_hold: None,
            segment_s: video.from_secs.map(|from| {
                let end = video.end_secs.map_or(f64::INFINITY, f64::from);
                (f64::from(from), end)
            }),
        });
        self.server.broadcast(
            json!({
                "type": "GUIDE_VIDEO_CMD",
                "action": "open",
                "session_id": session_id,
                "url": video.canonical_url,
                "provider": video.provider.as_str(),
                "start_secs": video.play_from_secs(),
                "pin_secs": video.start_secs,
                "end_secs": video.end_secs,
                "muted": true,
            }),
            false,
            false,
        );
        self.watch_guide_video_start(session_id);
    }

    /// A video that never shows a picture must not say "loading" forever: go back to the image
    /// guide and say why.
    fn watch_guide_video_start(self: &Arc<Self>, session_id: u64) {
        let runtime = {
            let st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.runtime.clone()
        };
        let Some(runtime) = runtime else {
            return;
        };
        let weak = Arc::downgrade(self);
        runtime.spawn(async move {
            let tick = std::time::Duration::from_millis(if cfg!(test) { 50 } else { 250 });
            let mut waited = std::time::Duration::ZERO;
            while waited < GUIDE_VIDEO_PERMISSION_WAIT {
                let step = tick.min(GUIDE_VIDEO_PERMISSION_WAIT - waited);
                tokio::time::sleep(step).await;
                waited += step;
                let Some(state) = weak.upgrade() else {
                    return;
                };
                let active_sid = state
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if active_sid != session_id {
                    return;
                }
                if !state.server.has_active_client(10.0) {
                    state.fail_guide_video(session_id, "hud.flash.guide_video_to_image");
                    return;
                }
            }
            let Some(state) = weak.upgrade() else {
                return;
            };
            let refused = {
                let st = state
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                st.no_permission && st.last_frame_at.is_none()
            };
            if refused {
                state.fail_guide_video(session_id, "hud.flash.guide_video_no_permission");
                // The HUD line is too short to say where to allow it.
                let rect = state
                    .game_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rect;
                state.hud_toast.show_toast(
                    &t("toast.guide_video_permission.title", &[]),
                    &t("toast.guide_video_permission.detail", &[]),
                    ToastKind::Warning,
                    6000,
                    rect,
                );
                return;
            }
            drop(state);
            loop {
                let mut waited_start = std::time::Duration::ZERO;
                while waited_start < GUIDE_VIDEO_START_WAIT {
                    let step = tick.min(GUIDE_VIDEO_START_WAIT - waited_start);
                    tokio::time::sleep(step).await;
                    waited_start += step;
                    let Some(state) = weak.upgrade() else {
                        return;
                    };
                    let active_sid = state
                        .guide_video_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .active_session_id;
                    if active_sid != session_id {
                        return;
                    }
                    if !state.server.has_active_client(10.0) {
                        state.fail_guide_video(session_id, "hud.flash.guide_video_to_image");
                        return;
                    }
                }
                let Some(state) = weak.upgrade() else {
                    return;
                };
                match state.nav_hud.guide_video_waiting(session_id) {
                    Some(true) => {} // an ad is running
                    Some(false) => {
                        state.fail_guide_video(session_id, "hud.flash.guide_video_unavailable");
                        return;
                    }
                    None => return,
                }
            }
        });
    }

    fn fail_guide_video(self: &Arc<Self>, session_id: u64, flash_key: &str) {
        let active = self
            .guide_video_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_session_id;
        if active != session_id {
            return;
        }
        let cur = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_target()
            .cloned();
        match cur {
            Some(pin) => self.switch_active_guide_video_to_official_image(
                &pin,
                flash_key,
                HudPalette::Warning,
            ),
            None => self.stop_guide_video(true, false),
        }
    }

    /// The player of the last video is still open in the browser: load this pin's video there,
    /// paused, so `Alt+H` shows it at once.
    fn preload_guide_video_for_pin(self: &Arc<Self>, pin: &NavPin) {
        let player_kept = self
            .guide_video_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_watched_at
            .is_some_and(|t| t.elapsed() < GUIDE_VIDEO_PLAYER_KEPT);
        if !player_kept {
            return;
        }
        let source_pin = self.resolve_guide_source_pin(pin);
        let Some(video) = self.resolve_verified_video_for_pin(&source_pin) else {
            return;
        };
        {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.preloaded_url.as_ref() == Some(&video.canonical_url) {
                return;
            }
            st.preloaded_url = Some(video.canonical_url.clone());
        }
        self.server.broadcast(
            json!({
                "type": "GUIDE_VIDEO_CMD",
                "action": "preload",
                "url": video.canonical_url,
                "start_secs": video.play_from_secs(),
            }),
            false,
            false,
        );
    }

    pub fn sync_guide_video_for_current_target(self: &Arc<Self>) {
        let cur = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_target()
            .cloned();
        self.sync_guide_video_for_pin(cur.as_ref());
    }

    pub fn sync_guide_video_for_pin(self: &Arc<Self>, pin: Option<&NavPin>) {
        let guide_open = self.nav_hud.is_guide_open();
        // Pure-Rust No-Browser rule: never start embedded browser video when no client is live.
        if !self.server.has_active_client(10.0) {
            self.stop_guide_video(true, !guide_open);
            return;
        }
        if !self.is_guide_video_enabled() || !guide_open {
            self.stop_guide_video(true, !guide_open);
            if self.is_guide_video_enabled()
                && let Some(pin) = pin
            {
                self.preload_guide_video_for_pin(pin);
            }
            return;
        }
        let Some(pin) = pin else {
            self.stop_guide_video(true, true);
            return;
        };
        let source_pin = self.resolve_guide_source_pin(pin);
        let (already_playing_same, image_only) = {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st
                .image_only_pin_id
                .as_deref()
                .is_some_and(|pid| pid != source_pin.id)
            {
                st.image_only_pin_id = None;
            }
            let same = st.active_session_id != 0
                && st.active_pin_id.as_deref() == Some(source_pin.id.as_str());
            let img_only = st.image_only_pin_id.as_deref() == Some(source_pin.id.as_str());
            (same, img_only)
        };
        if already_playing_same {
            return;
        }
        let video_opt = self.resolve_verified_video_for_pin(&source_pin);
        match (video_opt, image_only) {
            (Some(video), false) => {
                self.start_guide_video_for_pin(&source_pin, video);
            }
            (Some(video), true) => {
                self.stop_guide_video(true, false);
                self.nav_hud.set_guide_video_state(GuideVideoHudState {
                    active: false,
                    available_on_pin: true,
                    session_id: 0,
                    provider_label: video.provider.display_name().to_owned(),
                    ..Default::default()
                });
            }
            (None, _) => {
                self.stop_guide_video(true, false);
                let loading_catalog = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .kongying_fetching_maps
                    .contains(&source_pin.map_id);
                if loading_catalog {
                    self.nav_flash("hud.flash.guide_video_catalog", HudPalette::Info, 3.0, &[]);
                }
            }
        }
    }

    fn switch_active_guide_video_to_official_image(
        self: &Arc<Self>,
        pin: &NavPin,
        flash_key: &str,
        flash_kind: HudPalette,
    ) {
        let source_pin = self.resolve_guide_source_pin(pin);
        let provider_label = {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let label = st
                .active_video
                .as_ref()
                .map(|v| v.provider.display_name().to_owned())
                .unwrap_or_else(|| "Video".to_owned());
            st.image_only_pin_id = Some(source_pin.id.clone());
            st.active_session_id = 0;
            st.active_pin_id = None;
            st.active_video = None;
            st.last_frame_at = None;
            label
        };
        // Immediate <1 ms HUD transition: show official image & `[▶ Video]` pill before network.
        self.nav_hud.set_guide_video_state(GuideVideoHudState {
            active: false,
            available_on_pin: true,
            session_id: 0,
            provider_label,
            ..Default::default()
        });
        self.server.broadcast(
            json!({
                "type": "GUIDE_VIDEO_CMD",
                "action": "close",
            }),
            false,
            false,
        );
        self.guide_fetcher
            .reset_community_index(&source_pin.id, None);
        if let Some((as_id, _, _)) = self.find_nearby_appsample_guide_pin(&source_pin) {
            self.guide_fetcher.reset_community_index(&as_id, None);
        }
        self.ensure_guide(Some(pin));
        let secs = if flash_kind == HudPalette::Info { 1.8 } else { 4.5 };
        self.nav_flash(flash_key, flash_kind, secs, &[]);
    }

    pub fn handle_guide_video_control_action(
        self: &Arc<Self>,
        action: GuideVideoControlAction,
    ) {
        match action {
            GuideVideoControlAction::SwitchToImage => {
                let cur = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .current_target()
                    .cloned();
                if let Some(pin) = cur {
                    self.switch_active_guide_video_to_official_image(
                        &pin,
                        "hud.flash.guide_video_to_image",
                        HudPalette::Info,
                    );
                } else {
                    self.stop_guide_video(true, false);
                }
            }
            GuideVideoControlAction::SwitchToVideo => {
                if !self.is_guide_video_enabled() {
                    return;
                }
                {
                    let mut st = self
                        .guide_video_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    st.image_only_pin_id = None;
                }
                self.sync_guide_video_for_current_target();
            }
            GuideVideoControlAction::PlayPause => {
                let sid = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if sid == 0 {
                    return;
                }
                self.nav_hud.mutate_guide_video_state(|v| {
                    if v.active && v.session_id == sid {
                        v.paused = !v.paused;
                        v.control_override_until =
                            Some(Instant::now() + std::time::Duration::from_millis(450));
                        true
                    } else {
                        false
                    }
                });
                self.server.broadcast(
                    json!({
                        "type": "GUIDE_VIDEO_CMD",
                        "action": "play_pause",
                        "session_id": sid,
                    }),
                    false,
                    false,
                );
            }
            GuideVideoControlAction::ToggleMute => {
                let sid = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if sid == 0 {
                    return;
                }
                self.nav_hud.mutate_guide_video_state(|v| {
                    if v.active && v.session_id == sid {
                        v.muted = !v.muted;
                        v.control_override_until =
                            Some(Instant::now() + std::time::Duration::from_millis(450));
                        true
                    } else {
                        false
                    }
                });
                self.server.broadcast(
                    json!({
                        "type": "GUIDE_VIDEO_CMD",
                        "action": "toggle_mute",
                        "session_id": sid,
                    }),
                    false,
                    false,
                );
            }
            GuideVideoControlAction::SeekTo { ms, done } => {
                // The HUD has already moved the thumb.
                let sid = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if sid == 0 {
                    return;
                }
                self.server.broadcast(
                    json!({
                        "type": "GUIDE_VIDEO_CMD",
                        "action": "seek_abs",
                        "session_id": sid,
                        "time_secs": f64::from(ms) / 1000.0,
                        "final": done,
                    }),
                    false,
                    false,
                );
            }
            GuideVideoControlAction::FollowPlayTogglePause => {
                self.dispatch_video_follow_control(
                    gh_core::follow_play::FollowPlayControlAction::PlayPause,
                );
            }
            GuideVideoControlAction::FollowPlaySeekDelta { delta_secs } => {
                let act = if delta_secs < 0 {
                    gh_core::follow_play::FollowPlayControlAction::SeekBack5
                } else {
                    gh_core::follow_play::FollowPlayControlAction::SeekForward5
                };
                self.dispatch_video_follow_control(act);
            }
            GuideVideoControlAction::SeekDelta { delta_secs } => {
                let sid = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if sid == 0 {
                    return;
                }
                let mut target_opt = None;
                self.nav_hud.mutate_guide_video_state(|v| {
                    if v.active && v.session_id == sid && !v.ad_playing {
                        let target = v.clamped_seek_delta_target_s(delta_secs);
                        v.jump_to(target);
                        target_opt = Some(target);
                        true
                    } else {
                        false
                    }
                });
                if let Some(target_s) = target_opt {
                    self.server.broadcast(
                        json!({
                            "type": "GUIDE_VIDEO_CMD",
                            "action": "seek_abs",
                            "session_id": sid,
                            "time_secs": target_s,
                            "final": true,
                        }),
                        false,
                        false,
                    );
                }
            }
            GuideVideoControlAction::CyclePlaybackRate => {
                let sid = self
                    .guide_video_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .active_session_id;
                if sid == 0 {
                    return;
                }
                let mut next_rate_opt = None;
                self.nav_hud.mutate_guide_video_state(|v| {
                    if v.active && v.session_id == sid {
                        let next_rate = gh_hud::nav_hud::next_guide_video_rate_x100(
                            v.effective_rate_x100(),
                        );
                        v.playback_rate_x100 = next_rate;
                        v.control_override_until =
                            Some(Instant::now() + std::time::Duration::from_millis(650));
                        next_rate_opt = Some(next_rate);
                        true
                    } else {
                        false
                    }
                });
                if let Some(rate_x100) = next_rate_opt {
                    self.server.broadcast(
                        json!({
                            "type": "GUIDE_VIDEO_CMD",
                            "action": "set_rate",
                            "session_id": sid,
                            "rate": f64::from(rate_x100) / 100.0,
                        }),
                        false,
                        false,
                    );
                }
            }
            GuideVideoControlAction::RestartTimestamp => {
                let (sid, start_t) = {
                    let st = self
                        .guide_video_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    (
                        st.active_session_id,
                        st.active_video
                            .as_ref()
                            .map(|v| f64::from(v.play_from_secs()))
                            .unwrap_or(0.0),
                    )
                };
                if sid == 0 {
                    return;
                }
                self.nav_hud.mutate_guide_video_state(|v| {
                    if v.active && v.session_id == sid {
                        v.jump_to(start_t);
                        true
                    } else {
                        false
                    }
                });
                self.server.broadcast(
                    json!({
                        "type": "GUIDE_VIDEO_CMD",
                        "action": "seek_abs",
                        "session_id": sid,
                        "time_secs": start_t,
                    }),
                    false,
                    false,
                );
            }
            GuideVideoControlAction::OpenExternal => {
                let at_secs = self.nav_hud.guide_video_time_s().max(0.0) as u32;
                let (sid, url) = {
                    let mut st = self
                        .guide_video_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let sid = st.active_session_id;
                    let url = st.active_video.as_ref().map(|v| v.url_at(at_secs));
                    st.active_session_id = 0;
                    st.active_pin_id = None;
                    st.active_video = None;
                    st.last_frame_at = None;
                    (sid, url)
                };
                if sid == 0 {
                    return;
                }
                self.nav_hud.clear_guide_video();
                self.server.broadcast(
                    json!({
                        "type": "GUIDE_VIDEO_CMD",
                        "action": "open_external",
                        "session_id": sid,
                        "url": url,
                    }),
                    false,
                    false,
                );
            }
        }
    }

    pub fn ingest_guide_video_frame(
        self: &Arc<Self>,
        meta_val: &Value,
        jpeg_bytes: &[u8],
    ) -> CoreResult<Value> {
        let meta = GuideVideoFrameMeta::from_json(meta_val);
        if meta.session_id == 0 {
            return Ok(json!({ "ok": false, "dropped": "missing_session_id" }));
        }
        let now = Instant::now();
        {
            let mut st = self
                .guide_video_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.active_session_id != meta.session_id {
                return Ok(json!({ "ok": false, "dropped": "stale_session" }));
            }
            if meta.state == "no_permission" {
                st.no_permission = true;
                return Ok(json!({ "ok": true }));
            }
            // Loopback burst guard: drop excess pixels arriving <12 ms apart while playing.
            if !jpeg_bytes.is_empty()
                && meta.state == "playing"
                && !meta.paused
                && st
                    .last_frame_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < std::time::Duration::from_millis(12))
            {
                return Ok(json!({ "ok": true, "dropped": "rate_limited" }));
            }
            st.last_frame_at = Some(now);
            if let Some(stats) = st.playback.as_mut() {
                stats.on_frame(&meta, !jpeg_bytes.is_empty(), now);
            }
        }
        if meta.state == "unavailable" {
            self.fail_guide_video(meta.session_id, "hud.flash.guide_video_unavailable");
            return Ok(json!({ "ok": true }));
        }

        let (w, h, rgba) = if jpeg_bytes.is_empty() {
            (0u32, 0u32, Vec::new())
        } else {
            let Some(decoded) = decode_guide_video_jpeg(jpeg_bytes) else {
                return Err(CoreError::InvalidArgument(
                    "invalid or oversized guide video JPEG frame".to_owned(),
                ));
            };
            decoded
        };
        if meta.end_s > 0.0 {
            self.nav_hud.set_guide_video_end(meta.session_id, meta.end_s);
        }
        let ad_playing = meta.state.eq_ignore_ascii_case("ad");
        let accepted = self.nav_hud.put_guide_video_frame_rgba(
            meta.session_id,
            w,
            h,
            &rgba,
            meta.current_time_s,
            meta.duration_s,
            meta.paused,
            meta.muted,
            ad_playing,
            meta.playback_rate_x100,
        );
        Ok(json!({ "ok": accepted }))
    }

    pub fn is_video_follow_enabled(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .video_follow_enabled
    }

    /// Drops the lazy video minimap tracker and resets the Follow-Play FSM (zero overhead when off).
    pub fn reset_video_follow(&self) {
        let was_active = {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev = vf.last_broadcast_active;
            vf.engine.reset();
            vf.tracker = None;
            vf.active_tab_id = 0;
            vf.owner_browser_id = None;
            vf.owner_last_seen_s = 0.0;
            vf.owner_verified = false;
            vf.lost_streak = 0;
            vf.last_cooldown_s = 0;
            vf.last_span_world = 315.0;
            vf.last_tp_hint = None;
            vf.last_web_broadcast_s = -10.0;
            vf.last_broadcast_active = false;
            vf.last_video_telemetry = None;
            prev
        };
        self.nav_hud
            .set_video_follow_state(gh_hud::VideoFollowHudState::default());
        if self.video_overlay_active.load(Ordering::Acquire)
            && let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.update_follow_state(gh_hud::VideoFollowHudState::default());
        }
        if was_active {
            self.server.broadcast(
                json!({
                    "type": "VIDEO_FOLLOW_STREAMER",
                    "active": false,
                }),
                false,
                false,
            );
            self.refresh_world_map_if_open();
        }
    }

    /// Dispatches a hands-free Video Follow-Play control (`play_pause` / `seek_rel ±5s`) to the
    /// active followed YouTube/Bilibili browser tab over `/poll` (`VIDEO_FOLLOW_CMD`).
    pub fn dispatch_video_follow_control(
        &self,
        action: gh_core::follow_play::FollowPlayControlAction,
    ) -> Value {
        if !self.is_video_follow_enabled() {
            return json!({ "ok": false, "error": "video_follow_disabled" });
        }
        let now_s = self.start_instant.elapsed().as_secs_f64();
        let (tab_id, owner_browser_id) = {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if action == gh_core::follow_play::FollowPlayControlAction::PlayPause
                && vf.engine.state() == gh_core::follow_play::FollowPlayState::Paused
            {
                vf.engine.on_manual_resume(now_s);
                vf.last_cooldown_s = vf
                    .engine
                    .config()
                    .manual_cooldown_s
                    .ceil()
                    .clamp(0.0, 255.0) as u8;
            }
            (vf.active_tab_id, vf.owner_browser_id.clone())
        };
        let cmd_seq = self.video_follow_cmd_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut ev = json!({
            "type": "VIDEO_FOLLOW_CMD",
            "cmd_seq": cmd_seq,
            "action": action.as_command_action(),
            "tab_id": tab_id,
        });
        if let Some(ref bid) = owner_browser_id {
            ev["browser_id"] = json!(bid);
        }
        if let Some(delta_s) = action.seek_delta_s() {
            ev["delta_s"] = json!(delta_s);
        }
        let ws_sent = self.server.push_video_follow_ws_cmd(&ev);
        if ws_sent == 0 {
            self.server.broadcast(ev, false, false);
        }
        json!({
            "ok": true,
            "action": action.as_command_action(),
            "delta_s": action.seek_delta_s(),
            "tab_id": tab_id,
        })
    }

    pub fn is_video_overlay_enabled(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .video_overlay_enabled
    }

    pub fn is_video_overlay_active(&self) -> bool {
        self.video_overlay_active.load(Ordering::Acquire)
    }

    pub fn is_video_overlay_dwm_attached(&self) -> bool {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return false;
        }
        self.video_overlay
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().map(|c| c.is_dwm_attached()))
            .unwrap_or(false)
    }

    pub fn video_overlay_raw_hwnd(&self) -> Option<isize> {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return None;
        }
        self.video_overlay
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|c| c.raw_hwnd()))
    }

    /// Lazily spawns or completely tears down the 60 FPS Zero-Copy DWM floating video overlay.
    pub fn apply_video_overlay_enabled(self: &Arc<Self>, enabled: bool) {
        if !enabled {
            self.shutdown_video_overlay();
            return;
        }
        let cfg = self.config.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut slot = self.video_overlay.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            self.video_overlay_active.store(true, Ordering::Release);
            return;
        }
        let st_cmd = Arc::downgrade(self);
        let on_command: gh_hud::VideoOverlayCommandCallback = Arc::new(move |cmd| {
            if let Some(st) = st_cmd.upgrade() {
                st.handle_video_overlay_command(cmd);
            }
        });
        let st_lay = Arc::downgrade(self);
        let on_layout: gh_hud::VideoOverlayLayoutCallback = Arc::new(move |rel_rect| {
            if let Some(st) = st_lay.upgrade() {
                let _ = st.mutate_and_save_config(|c| {
                    c.video_overlay_rect = Some(rel_rect);
                    c.normalize();
                });
            }
        });
        let ctrl = gh_hud::VideoOverlayController::start_with_offset(
            cfg.video_overlay_rect,
            cfg.video_overlay_opacity,
            cfg.nav_hud_capture_visible,
            self.radar_screen_offset,
            Some(on_command),
            Some(on_layout),
        );
        if self.nav_hud.is_edit_mode() {
            ctrl.set_edit_mode(true);
        }
        if let Some(cached_tel) = self
            .video_follow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_video_telemetry
            .clone()
        {
            ctrl.update_telemetry(cached_tel);
        }
        if let Some(rect) = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rect
        {
            ctrl.update_game_window(rect, true, gh_hud::VIDEO_OVERLAY_LEASE_MS);
        }
        *slot = Some(ctrl);
        drop(slot);
        self.video_overlay_active.store(true, Ordering::Release);
    }

    pub fn shutdown_video_overlay(&self) {
        self.video_overlay_active.store(false, Ordering::Release);
        self.video_follow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_video_telemetry = None;
        let ctrl_opt = self
            .video_overlay
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(ctrl) = ctrl_opt {
            ctrl.stop();
        }
    }

    pub fn set_video_overlay_edit_mode(&self, enabled: bool) {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.set_edit_mode(enabled);
        }
    }

    pub fn sync_video_overlay_game_window(&self, game_rect: gh_core::frame::RectI32, visible: bool) {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.update_game_window(game_rect, visible, gh_hud::VIDEO_OVERLAY_LEASE_MS);
        }
    }

    pub fn hide_video_overlay(&self) {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            let rect = self
                .game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rect
                .unwrap_or(gh_core::frame::RectI32 {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                });
            ctrl.update_game_window(rect, false, 0);
        }
    }

    pub fn handle_video_follow_ws_message(self: &Arc<Self>, browser_id: &str, msg: &Value) {
        let kind = msg.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "telemetry" {
            return;
        }
        let telemetry = gh_core::follow_play::FollowPlayVideoTelemetry::from_json_value(
            msg,
            browser_id,
        );
        {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if vf.owner_browser_id.is_none() || vf.owner_browser_id.as_deref() == Some(browser_id) {
                if telemetry.tab_id > 0 {
                    vf.owner_browser_id = Some(browser_id.to_owned());
                    vf.owner_last_seen_s = self.start_instant.elapsed().as_secs_f64();
                    vf.active_tab_id = telemetry.tab_id as u64;
                }
                vf.last_video_telemetry = Some(telemetry.clone());
            }
        }
        if !self.video_overlay_active.load(Ordering::Acquire) {
            // Saved as on but not running: the app was restarted. Come back only while a browser
            // really mirrors a video, so no empty window covers the game.
            if telemetry.mirror_active && self.is_video_overlay_enabled() {
                self.apply_video_overlay_enabled(true);
            }
            return;
        }
        if let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.update_telemetry(telemetry);
        }
    }

    pub fn handle_video_follow_ws_disconnect(&self, browser_id: &str) {
        if !self.video_overlay_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            let cur = ctrl.current_telemetry();
            if cur.browser_id == browser_id {
                // Keep `title_token` attached across transient MV3 SW WS reconnects so the live
                // 60 FPS DWM thumbnail never flashes black; if the browser popup actually closed,
                // `IsWindow(src_hwnd)` automatically detaches the thumbnail cleanly.
                let mut next = cur;
                next.mirror_active = false;
                ctrl.update_telemetry(next);
            }
        }
    }

    pub fn handle_video_overlay_command(
        self: &Arc<Self>,
        cmd: gh_core::follow_play::FollowPlayOverlayCommand,
    ) {
        let now_s = self.start_instant.elapsed().as_secs_f64();
        let (tab_id, owner_browser_id) = {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if matches!(
                cmd,
                gh_core::follow_play::FollowPlayOverlayCommand::PlayPause
                    | gh_core::follow_play::FollowPlayOverlayCommand::SeekTo(_)
            ) && vf.engine.state() == gh_core::follow_play::FollowPlayState::Paused
            {
                vf.engine.on_manual_resume(now_s);
                vf.last_cooldown_s = vf
                    .engine
                    .config()
                    .manual_cooldown_s
                    .ceil()
                    .clamp(0.0, 255.0) as u8;
            }
            (vf.active_tab_id as i64, vf.owner_browser_id.clone())
        };
        let cmd_seq = self.video_follow_cmd_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut ev = cmd.to_json(tab_id, owner_browser_id.as_deref());
        ev["cmd_seq"] = json!(cmd_seq);
        let ws_sent = self.server.push_video_follow_ws_cmd(&ev);
        if ws_sent == 0 {
            self.server.broadcast(ev, false, false);
        }
        if cmd == gh_core::follow_play::FollowPlayOverlayCommand::CloseOverlay {
            let _ = self.mutate_and_save_config(|c| {
                c.video_overlay_enabled = false;
            });
            self.shutdown_video_overlay();
        }
    }

    fn nearest_teleport_area_hint(&self, map_id: i32, wx: f64, wy: f64) -> Option<String> {
        let db = self.maps_db();
        let wps = db.waypoints_for_map(map_id);
        let nearest = wps.iter().min_by(|a, b| {
            let da = (a.x_pos - wx).hypot(a.y_pos - wy);
            let db_ = (b.x_pos - wx).hypot(b.y_pos - wy);
            da.total_cmp(&db_)
        });
        if let Some(wp) = nearest {
            let areas = db.area_names_map();
            if let Some(name) = areas.get(&wp.area_id).filter(|s| !s.trim().is_empty()) {
                return Some(name.trim().to_owned());
            }
        }
        db.map_name(map_id).map(str::to_owned)
    }

    /// Returns the fresh Streamer Beacon marker for Live Radar & Native World Map when enabled.
    pub fn active_video_follow_streamer(&self) -> Option<RadarStreamerMarker> {
        if !self.is_video_follow_enabled() {
            return None;
        }
        let now_s = self.start_instant.elapsed().as_secs_f64();
        let (marker, should_clear_stale) = {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(s) = vf.engine.active_streamer(now_s) {
                (
                    Some(RadarStreamerMarker {
                        map_id: s.map_id,
                        world_x: s.world_x,
                        world_y: s.world_y,
                        heading_deg: s.heading_deg,
                        paused: vf.engine.state()
                            == gh_core::follow_play::FollowPlayState::Paused,
                        cooldown_s: if vf.engine.state()
                            == gh_core::follow_play::FollowPlayState::Cooldown
                        {
                            vf.last_cooldown_s
                        } else {
                            0
                        },
                        distance_m: vf.engine.last_distance_m(),
                        is_underground: s.is_underground,
                        nearest_tp_label: vf.last_tp_hint.clone(),
                        trail: vf.engine.active_streamer_trail(now_s),
                    }),
                    false,
                )
            } else {
                let clear = vf.last_broadcast_active;
                if clear {
                    vf.last_broadcast_active = false;
                    vf.last_tp_hint = None;
                }
                (None, clear)
            }
        };
        if should_clear_stale {
            self.nav_hud
                .set_video_follow_state(gh_hud::VideoFollowHudState::default());
            self.server.broadcast(
                json!({
                    "type": "VIDEO_FOLLOW_STREAMER",
                    "active": false,
                }),
                false,
                false,
            );
        }
        marker
    }

    /// Processes a single YouTube/Bilibili minimap crop from `POST /video_follow_frame`, runs
    /// `HybridMinimapTracker::step_array3` (reusing shared global relocator, multimap DB,
    /// `ug_provider` cave overlays, and `hd_provider` city tiles — 0 MB extra cache), falls back
    /// to strictly verified player-vicinity city/cave relocation on cold-start miss, and evaluates
    /// the 4-state `FollowPlayEngine` against the live player position.
    pub fn ingest_video_follow_frame(
        &self,
        meta: &Value,
        jpeg_bytes: &[u8],
    ) -> CoreResult<Value> {
        if !self.is_video_follow_enabled() {
            return Ok(json!({
                "ok": true,
                "enabled": false,
                "action": "none",
                "state": "idle",
                "locked": false,
                "span_world": Value::Null,
                "span_adjust": Value::Null,
                "distance_m": Value::Null,
                "map_mismatch": false,
                "cooldown_remaining_s": 0.0,
                "reason": "disabled",
                "tp_hint": Value::Null,
                "streamer": Value::Null,
            }));
        }

        let now_s = self.start_instant.elapsed().as_secs_f64();
        let tab_id = meta.get("tab_id").and_then(Value::as_u64).unwrap_or(0);
        let browser_id: Option<String> = meta
            .get("browser_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect());
        let video_paused = meta
            .get("paused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let manual_resume = meta
            .get("manual_resume")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cut = meta.get("cut").and_then(Value::as_bool).unwrap_or(false);

        // Multi-browser single-owner lock: prevent two open browsers (e.g. Chrome + Edge)
        // from interleaving frames and resetting each other's Follow-Play tracker.
        if let Some(ref bid) = browser_id {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref cur_owner) = vf.owner_browser_id
                && cur_owner != bid
            {
                let age_s = (now_s - vf.owner_last_seen_s).max(0.0);
                let ttl_s = if vf.owner_verified
                    || vf.engine.state() == gh_core::follow_play::FollowPlayState::Paused
                {
                    5.0
                } else {
                    2.0
                };
                if age_s < ttl_s {
                    return Ok(json!({
                        "ok": true,
                        "enabled": true,
                        "action": "none",
                        "state": vf.engine.state().as_str(),
                        "locked": false,
                        "ignored_non_owner": true,
                        "span_world": Value::Null,
                        "span_adjust": Value::Null,
                        "distance_m": Value::Null,
                        "map_mismatch": false,
                        "cooldown_remaining_s": 0.0,
                        "reason": "other_browser_owner",
                        "tp_hint": Value::Null,
                        "streamer": Value::Null,
                    }));
                }
                // Previous owner went silent past TTL -> clean takeover.
                vf.owner_browser_id = Some(bid.clone());
                vf.owner_verified = false;
                vf.active_tab_id = 0;
                vf.lost_streak = 0;
                if let Some(tr) = vf.tracker.as_mut() {
                    tr.reset_for_video_cut(None);
                }
            } else if vf.owner_browser_id.is_none() {
                vf.owner_browser_id = Some(bid.clone());
                vf.owner_verified = false;
            }
            vf.owner_last_seen_s = now_s;
        }

        let player_sample = {
            let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos.as_ref().and_then(|lp| {
                let wx = lp.get("world_x").and_then(Value::as_f64)?;
                let wy = lp.get("world_y").and_then(Value::as_f64)?;
                let map_id = lp.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32;
                let is_underground = lp
                    .get("is_underground")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let floor_id = lp
                    .get("floor_id")
                    .and_then(Value::as_i64)
                    .map(|v| v as i32);
                let age_s = gs
                    .last_pos_at
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                Some(gh_core::follow_play::WorldPoseSample {
                    map_id,
                    world_x: wx,
                    world_y: wy,
                    heading_deg: lp.get("heading").and_then(Value::as_f64),
                    is_underground,
                    floor_id,
                    confidence: 1.0,
                    timestamp_s: (now_s - age_s).max(0.0),
                })
            })
        };
        let target_map_id = player_sample.map(|p| p.map_id).unwrap_or(2);

        let decoded_bgr = if jpeg_bytes.is_empty() {
            None
        } else {
            let Some(dec) = decode_video_follow_jpeg_bgr(jpeg_bytes) else {
                return Err(CoreError::InvalidArgument(
                    "invalid or oversized video follow JPEG frame".to_owned(),
                ));
            };
            Some(dec)
        };

        let mut frame_locked = false;
        let mut frame_span_world: Option<f64> = None;
        let mut frame_span_adjust: Option<f64> = None;

        let (outcome, active_streamer, tp_hint, should_broadcast_web, hud_strip) = {
            let mut vf = self
                .video_follow
                .lock()
                .unwrap_or_else(|e| e.into_inner());

            let streamer_sample = if let Some((w, h, bgr)) = decoded_bgr {
                // Lazily instantiate video tracker reusing shared read-only maps_db, ug_provider,
                // hd_provider, terrain_data, and global_relocator (0 MB extra cache).
                if vf.tracker.is_none() {
                    let assets = self.live_assets.read().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref loc) = assets.locator {
                        let cache = Arc::new(
                            gh_cv::tile_cache::LruTerrainTileCache::from_config(
                                gh_cv::tile_cache::TileCacheConfig {
                                    max_tiles: 48,
                                    tile_size: 256,
                                    npz_path: None,
                                    use_default_npz: false,
                                    disk_cache_dir: Some(self.paths.tiles_dir.clone()),
                                    terrain_data: loc.terrain_data().clone(),
                                    tile_provider: Some(
                                        Arc::clone(&assets.hd_provider)
                                            as Arc<dyn gh_core::traits::TileProvider>,
                                    ),
                                    async_fetch: true,
                                },
                            )
                            .map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))?,
                        );
                        let mut tcfg =
                            gh_cv::minimap_tracker::MinimapTrackerConfig::production_defaults();
                        tcfg.hold_on_phase_exhausted = false;
                        tcfg.max_phase_fallback_frames = 2;
                        tcfg.lost_timeout_seconds = 1.5;
                        // Runs beside the game: `try_video_vicinity_lock` covers cities and caves.
                        tcfg.enable_waypoint_search = false;
                        let mut tr = HybridMinimapTracker::new(cache, tcfg)
                            .map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))?
                            .with_multimap_db(Arc::clone(&assets.maps_db))
                            .with_ug_provider(
                                Arc::clone(&assets.ug_provider)
                                    as Arc<dyn gh_core::traits::UndergroundOverlaySource>,
                            );
                        if let Some(reloc) = loc.global_relocator() {
                            if target_map_id != 2 && reloc.has_map(target_map_id) {
                                reloc.warmup_map_async(target_map_id);
                            }
                            tr = tr.with_global_relocator(reloc);
                        }
                        tr.reset_for_video_cut(Some(target_map_id));
                        vf.active_map_id = target_map_id;
                        vf.tracker = Some(tr);
                    }
                }

                let switched_tab =
                    tab_id != 0 && vf.active_tab_id != 0 && vf.active_tab_id != tab_id;
                if tab_id != 0 {
                    vf.active_tab_id = tab_id;
                }
                let switched_map = vf.active_map_id != target_map_id;
                if cut || switched_tab || switched_map {
                    vf.active_map_id = target_map_id;
                    vf.lost_streak = 0;
                    if switched_map
                        && target_map_id != 2
                        && let Some(ref loc) =
                            self.live_assets.read().unwrap_or_else(|e| e.into_inner()).locator
                        && let Some(reloc) = loc.global_relocator()
                        && reloc.has_map(target_map_id)
                    {
                        reloc.warmup_map_async(target_map_id);
                    }
                    if let Some(tr) = vf.tracker.as_mut() {
                        tr.reset_for_video_cut(Some(target_map_id));
                    }
                }

                let vf_ref = &mut *vf;
                if let Some(tr) = vf_ref.tracker.as_mut()
                    && let Ok(view) =
                        ndarray::ArrayView3::from_shape((h as usize, w as usize, 3), &bgr)
                {
                    use gh_cv::minimap_tracker::TrackerState;
                    // A look around one place takes a few milliseconds and works in cities and on every
                    // floor, where the search of the whole map is slow and finds nothing.
                    let near = |tr: &mut HybridMinimapTracker, p: Option<gh_core::follow_play::WorldPoseSample>| {
                        let p = p.filter(|p| p.map_id == target_map_id)?;
                        let floor = p.floor_id.filter(|_| p.is_underground);
                        tr.try_video_vicinity_lock(target_map_id, p.world_x, p.world_y, floor, view, now_s)
                    };
                    let was_tracking = tr.state() == TrackerState::Tracking;
                    let guide = vf_ref.engine.active_streamer(now_s);
                    // Following by movement alone slowly drifts off among streets and floors: there every
                    // picture is matched with the map again.
                    let detailed = guide.is_some_and(|g| g.is_underground)
                        || tr.zoom_regime() == gh_cv::minimap_tracker::ZoomRegime::City;
                    let minimap = HybridMinimapTracker::video_shows_minimap(view);
                    let mut locked_pose = if !minimap || (was_tracking && !detailed) {
                        None
                    } else {
                        near(tr, guide.filter(|_| !cut)).or_else(|| near(tr, player_sample))
                    };
                    if minimap && locked_pose.is_none() {
                        locked_pose = tr.step_array3(Some(view), Some(now_s), None).ok().filter(|p| {
                            p.state == TrackerState::Tracking && p.world_x.is_some() && p.world_y.is_some()
                        });
                        if locked_pose.is_none() && was_tracking && !detailed {
                            locked_pose = near(tr, player_sample);
                        }
                    }
                    if let Some(pose) = locked_pose.take() {
                        vf_ref.lost_streak = 0;
                        vf_ref.owner_verified = true;
                        let span_w = tr.confirmed_span_world();
                        vf_ref.last_span_world = span_w;
                        frame_locked = true;
                        frame_span_world = Some(span_w);
                        if !pose.is_underground
                            && pose.zoom_regime
                                == gh_cv::minimap_tracker::ZoomRegime::OpenWorld
                            && (245.0..=395.0).contains(&span_w)
                        {
                            let ratio = (315.0 / span_w).clamp(0.84, 1.18);
                            if (ratio - 1.0).abs() >= 0.05 {
                                frame_span_adjust = Some((ratio * 1000.0).round() / 1000.0);
                            }
                        }
                        Some(gh_core::follow_play::WorldPoseSample {
                            map_id: pose.map_id.unwrap_or(target_map_id),
                            world_x: pose.world_x.unwrap(),
                            world_y: pose.world_y.unwrap(),
                            heading_deg: pose.body_heading.or(pose.camera_heading),
                            is_underground: pose.is_underground,
                            floor_id: pose.floor_id,
                            confidence: pose.confidence,
                            timestamp_s: now_s,
                        })
                    } else {
                        vf_ref.lost_streak = vf_ref.lost_streak.saturating_add(1);
                        // Keep multi-frame vote bins & cave/city continuity alive for ~3.2s
                        // before hard-resetting after prolonged cutscenes/Map M.
                        if vf_ref.lost_streak >= 8 {
                            tr.reset_for_video_cut(Some(target_map_id));
                            vf_ref.lost_streak = 0;
                            vf_ref.owner_verified = false;
                        }
                        None
                    }
                } else {
                    None
                }
            } else if manual_resume {
                vf.engine.active_streamer(now_s)
            } else {
                None
            };

            let prev_state = vf.engine.state();
            let outcome = vf.engine.step(gh_core::follow_play::FollowPlayStepInput {
                now_s,
                player: player_sample,
                streamer: streamer_sample,
                video_paused,
                manual_resume,
            });
            vf.last_cooldown_s = outcome.cooldown_remaining_s.ceil().clamp(0.0, 255.0) as u8;
            let active = vf.engine.active_streamer(now_s);

            let tp_hint = if let Some(s) = active
                && (outcome.map_mismatch
                    || outcome
                        .distance_m
                        .is_some_and(|d| d >= gh_core::follow_play::TELEPORT_HINT_MIN_DIST_M))
            {
                self.nearest_teleport_area_hint(s.map_id, s.world_x, s.world_y)
            } else {
                None
            };
            vf.last_tp_hint = tp_hint.clone();

            let state_changed = vf.engine.state() != prev_state;
            let active_now = active.is_some();
            let should_bcast = state_changed
                || active_now != vf.last_broadcast_active
                || (active_now && (now_s - vf.last_web_broadcast_s) >= 0.35);
            if should_bcast {
                vf.last_web_broadcast_s = now_s;
                vf.last_broadcast_active = active_now;
            }

            let hud_strip = if let Some(s) = active {
                gh_hud::VideoFollowHudState {
                    active: true,
                    paused: vf.engine.state() == gh_core::follow_play::FollowPlayState::Paused,
                    cooldown_s: if vf.engine.state()
                        == gh_core::follow_play::FollowPlayState::Cooldown
                    {
                        vf.last_cooldown_s
                    } else {
                        0
                    },
                    distance_m: vf.engine.last_distance_m(),
                    is_underground: s.is_underground,
                    tp_hint: tp_hint.clone().unwrap_or_default(),
                }
            } else {
                gh_hud::VideoFollowHudState::default()
            };

            (outcome, active, tp_hint, should_bcast, hud_strip)
        };

        self.nav_hud.set_video_follow_state(hud_strip.clone());
        if self.video_overlay_active.load(Ordering::Acquire)
            && let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.update_follow_state(hud_strip);
        }
        if should_broadcast_web {
            if let Some(s) = active_streamer {
                self.server.broadcast(
                    json!({
                        "type": "VIDEO_FOLLOW_STREAMER",
                        "active": true,
                        "map_id": s.map_id,
                        "lat": s.world_y,
                        "lng": s.world_x,
                        "world_x": s.world_x,
                        "world_y": s.world_y,
                        "heading_deg": s.heading_deg,
                        "is_underground": s.is_underground,
                        "floor_id": s.floor_id,
                        "state": outcome.state.as_str(),
                        "paused": outcome.state == gh_core::follow_play::FollowPlayState::Paused,
                        "cooldown_s": outcome.cooldown_remaining_s.ceil().clamp(0.0, 255.0) as u8,
                        "distance_m": outcome.distance_m,
                        "tp_hint": tp_hint,
                    }),
                    false,
                    false,
                );
            } else {
                self.server.broadcast(
                    json!({
                        "type": "VIDEO_FOLLOW_STREAMER",
                        "active": false,
                    }),
                    false,
                    false,
                );
            }
            self.refresh_world_map_if_open();
        }

        let streamer_json = active_streamer.map(|s| {
            json!({
                "map_id": s.map_id,
                "world_x": s.world_x,
                "world_y": s.world_y,
                "heading_deg": s.heading_deg,
                "is_underground": s.is_underground,
                "floor_id": s.floor_id,
                "confidence": s.confidence,
            })
        });

        Ok(json!({
            "ok": true,
            "enabled": true,
            "action": outcome.decision.as_str(),
            "state": outcome.state.as_str(),
            "locked": frame_locked,
            "span_world": frame_span_world,
            "span_adjust": frame_span_adjust,
            "distance_m": outcome.distance_m,
            "map_mismatch": outcome.map_mismatch,
            "cooldown_remaining_s": outcome.cooldown_remaining_s,
            "reason": outcome.reason,
            "tp_hint": tp_hint,
            "streamer": streamer_json,
        }))
    }

    fn find_nearby_appsample_guide_pin(&self, pin: &NavPin) -> Option<(String, String, String)> {
        if pin.stop_kind.as_deref() != Some("collectible")
            || self.guide_fetcher.has_community_source(&pin.id)
        {
            return None;
        }
        let cands = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.nearby_appsample_candidates(pin, 18.0)
        };
        cands
            .into_iter()
            .find(|(id, _, _)| self.guide_fetcher.has_community_source(id))
    }

    fn with_fallback_lead_text(mut guide: PinGuide, official_text: &str) -> PinGuide {
        let lead = official_text.trim();
        if !lead.is_empty() {
            let desc_trimmed = guide.description.trim();
            if desc_trimmed.is_empty() {
                guide.description = lead.to_owned();
            } else if !desc_trimmed.to_lowercase().contains(&lead.to_lowercase()) {
                guide.description = format!("{lead}\n{desc_trimmed}");
            }
        }
        guide
    }

    #[allow(clippy::too_many_arguments)]
    fn request_appsample_fallback_guide(
        self: &Arc<Self>,
        display_pin_id: &str,
        source_pin_id: &str,
        preview_lead: Option<&str>,
        as_pin_id: &str,
        official_text: &str,
        official_image: &str,
    ) -> bool {
        if let Some(cached) = self.guide_fetcher.get_cached(as_pin_id, None) {
            let clean = Self::with_fallback_lead_text(cached, official_text);
            self.deliver_guide_to_targets(
                display_pin_id,
                source_pin_id,
                preview_lead,
                None,
                &clean,
            );
            return true;
        }
        let display_owned = display_pin_id.to_owned();
        let source_owned = source_pin_id.to_owned();
        let preview_owned = preview_lead.map(str::to_owned);
        let lead_owned = official_text.trim().to_owned();
        let state_weak = Arc::downgrade(self);
        let queued = self.guide_fetcher.request_community_guide(
            as_pin_id,
            official_text,
            official_image,
            move |guide| {
                if let Some(st) = state_weak.upgrade() {
                    let clean = Self::with_fallback_lead_text(guide, &lead_owned);
                    st.deliver_guide_to_targets(
                        &display_owned,
                        &source_owned,
                        preview_owned.as_deref(),
                        None,
                        &clean,
                    );
                }
            },
            None,
        );
        if queued || self.guide_fetcher.is_loading(as_pin_id, None) {
            self.nav_hud.set_guide_status("loading");
            return true;
        }
        false
    }

    pub fn ensure_guide(self: &Arc<Self>, pin: Option<&NavPin>) {
        let Some(pin) = pin else {
            self.nav_hud.set_guide_status("");
            self.nav_hud.set_guide_suggestion(None);
            self.stop_guide_video(true, true);
            return;
        };
        let upcoming_src = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upcoming_collectible_for_nav_only_stop(&pin.id);
        if let Some(src_pin) = upcoming_src {
            let src_name = self.resolve_pin_display_name(&src_pin, &get_language());
            let lead = t("hud.guide.upcoming_stop", &[("name", &src_name)]);
            self.ensure_guide_for_display(pin, &src_pin, Some(lead));
        } else {
            self.ensure_guide_for_display(pin, pin, None);
        }
        self.sync_guide_video_for_pin(Some(pin));
        self.prefetch_upcoming_guides(&pin.id);
    }

    fn prefetch_upcoming_guides(&self, anchor_pin_id: &str) {
        if self.guide_fetcher.is_offline() {
            return;
        }
        let lang = get_language();
        let mut to_prefetch: Vec<(i32, String)> = Vec::with_capacity(2);
        {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((doc, sec_idx)) = nav.active_route_doc()
                && let Some(sec) = doc.sections.get(sec_idx)
            {
                let start = sec
                    .stops
                    .iter()
                    .position(|s| s.id == anchor_pin_id)
                    .map_or(0, |i| i + 1);
                for st in sec.stops.iter().skip(start) {
                    if st.id == anchor_pin_id || nav.collected_ids.contains(&st.id) {
                        continue;
                    }
                    let fetch_id = if PinGuideFetcher::is_fetchable_id(&st.id) {
                        Some(st.id.clone())
                    } else {
                        st.guide_pin_id
                            .as_deref()
                            .filter(|id| PinGuideFetcher::is_fetchable_id(id))
                            .map(str::to_owned)
                    };
                    if let Some(pid) = fetch_id
                        && !to_prefetch.iter().any(|(_, existing)| existing == &pid)
                    {
                        to_prefetch.push((doc.map_id, pid));
                        if to_prefetch.len() >= 2 {
                            break;
                        }
                    }
                }
            }
        }
        if to_prefetch.is_empty()
            && let Some((_, pins_arc)) = self
                .wm_pins_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(k, p)| (k.0, Arc::clone(&p.pins)))
                .or_else(|| {
                    self.radar_pins
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|(mid, p)| (*mid, Arc::clone(p)))
                })
        {
            let map_id = self.wm_selected_map_id.load(Ordering::Acquire).max(2);
            if let Some(anchor) = pins_arc.iter().find(|p| p.id == anchor_pin_id) {
                let mut cands: Vec<(f64, String)> = pins_arc
                    .iter()
                    .filter(|p| {
                        p.id != anchor_pin_id
                            && !p.marked
                            && PinGuideFetcher::is_fetchable_id(&p.id)
                    })
                    .filter_map(|p| {
                        let d = (p.lng - anchor.lng).hypot(p.lat - anchor.lat);
                        (d <= 400.0).then_some((d, p.id.clone()))
                    })
                    .collect();
                cands.sort_by(|a, b| a.0.total_cmp(&b.0));
                for (_, pid) in cands.into_iter().take(2) {
                    to_prefetch.push((map_id, pid));
                }
            }
        }
        for (mid, pid) in to_prefetch {
            let _ = self.guide_fetcher.prefetch(&pid, mid, Some(&lang));
        }
    }

    fn ensure_guide_for_display(
        self: &Arc<Self>,
        display_pin: &NavPin,
        source_pin: &NavPin,
        preview_lead: Option<String>,
    ) {
        let hoyolab_id = PinGuideFetcher::is_fetchable_id(&source_pin.id)
            .then_some(source_pin.id.as_str())
            .or_else(|| {
                source_pin
                    .guide_pin_id
                    .as_deref()
                    .filter(|id| PinGuideFetcher::is_fetchable_id(id))
            });
        let guide_source = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_guide_source
            .clone();
        let appsample_fb = if guide_source == "hoyolab" && hoyolab_id.is_some() {
            None
        } else {
            self.find_nearby_appsample_guide_pin(source_pin)
        };
        if guide_source == "community" {
            if self.guide_fetcher.has_community_source(&source_pin.id) {
                if let Some(cached) = self.guide_fetcher.get_cached(&source_pin.id, None) {
                    self.deliver_guide_to_targets(
                        &display_pin.id,
                        &source_pin.id,
                        preview_lead.as_deref(),
                        None,
                        &cached,
                    );
                    return;
                }
                let disp = display_pin.id.clone();
                let src = source_pin.id.clone();
                let prev = preview_lead.clone();
                let state_weak = Arc::downgrade(self);
                let queued = self.guide_fetcher.request_community_guide(
                    &source_pin.id,
                    &source_pin.description,
                    &source_pin.image_url,
                    move |guide| {
                        if let Some(st) = state_weak.upgrade() {
                            st.deliver_guide_to_targets(&disp, &src, prev.as_deref(), None, &guide);
                        }
                    },
                    None,
                );
                if queued || self.guide_fetcher.is_loading(&source_pin.id, None) {
                    self.nav_hud.set_guide_status("loading");
                    return;
                }
            } else if let Some((as_id, as_desc, as_img)) = appsample_fb.as_ref() {
                let lead = if !source_pin.description.is_empty() {
                    source_pin.description.as_str()
                } else {
                    as_desc.as_str()
                };
                if self.request_appsample_fallback_guide(
                    &display_pin.id,
                    &source_pin.id,
                    preview_lead.as_deref(),
                    as_id,
                    lead,
                    as_img,
                ) {
                    return;
                }
            }
        }

        // Tier 1: HoYoLAB official point/info (either direct numeric pin or matched `guide_pin_id`).
        if let Some(hid) = hoyolab_id {
            if let Some(cached) = self.guide_fetcher.get_cached(hid, None) {
                if !cached.image_url.is_empty() || appsample_fb.is_none() {
                    self.deliver_guide_to_targets(
                        &display_pin.id,
                        &source_pin.id,
                        preview_lead.as_deref(),
                        Some(hid),
                        &cached,
                    );
                    return;
                }
                if let Some((as_id, as_desc, as_img)) = appsample_fb {
                    let lead_text = if !cached.description.is_empty() {
                        cached.description.as_str()
                    } else if !source_pin.description.is_empty() {
                        source_pin.description.as_str()
                    } else {
                        as_desc.as_str()
                    };
                    if self.request_appsample_fallback_guide(
                        &display_pin.id,
                        &source_pin.id,
                        preview_lead.as_deref(),
                        &as_id,
                        lead_text,
                        &as_img,
                    ) {
                        return;
                    }
                    self.deliver_guide_to_targets(
                        &display_pin.id,
                        &source_pin.id,
                        preview_lead.as_deref(),
                        Some(hid),
                        &cached,
                    );
                    return;
                }
            }

            let display_pin_id = display_pin.id.clone();
            let source_pin_id = source_pin.id.clone();
            let source_pin_desc = source_pin.description.clone();
            let preview_cb = preview_lead.clone();
            let hid_owned = hid.to_owned();
            let appsample_cb = appsample_fb.clone();
            let state_weak = Arc::downgrade(self);
            let queued = self.guide_fetcher.request(
                hid,
                source_pin.map_id,
                move |guide| {
                    let Some(st) = state_weak.upgrade() else {
                        return;
                    };
                    if guide.image_url.is_empty()
                        && let Some((as_id, as_desc, as_img)) = appsample_cb
                    {
                        let still_relevant = {
                            let mut nav = st.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                            let cur_pid = nav.current_target().map(|p| p.id.clone());
                            cur_pid.as_deref().is_some_and(|cid| {
                                cid == source_pin_id
                                    || cid == display_pin_id
                                    || nav
                                        .upcoming_collectible_for_nav_only_stop(cid)
                                        .is_some_and(|u| u.id == source_pin_id)
                            })
                        };
                        if still_relevant {
                            let lead_text = if !guide.description.is_empty() {
                                guide.description.as_str()
                            } else if !source_pin_desc.is_empty() {
                                source_pin_desc.as_str()
                            } else {
                                as_desc.as_str()
                            };
                            if st.request_appsample_fallback_guide(
                                &display_pin_id,
                                &source_pin_id,
                                preview_cb.as_deref(),
                                &as_id,
                                lead_text,
                                &as_img,
                            ) {
                                return;
                            }
                        }
                    }
                    st.deliver_guide_to_targets(
                        &display_pin_id,
                        &source_pin_id,
                        preview_cb.as_deref(),
                        Some(&hid_owned),
                        &guide,
                    );
                },
                None,
            );
            if queued || self.guide_fetcher.is_loading(hid, None) {
                self.nav_hud.set_guide_status("loading");
                return;
            }
        }

        // Tier 2/3: direct community guide, nearby AppSample route fallback, or inline image_url.
        if let Some(cached) = self.guide_fetcher.get_cached(&source_pin.id, None) {
            self.deliver_guide_to_targets(
                &display_pin.id,
                &source_pin.id,
                preview_lead.as_deref(),
                None,
                &cached,
            );
            return;
        }
        let display_pin_id = display_pin.id.clone();
        let source_pin_id = source_pin.id.clone();
        let preview_cb = preview_lead.clone();
        let queued = self.guide_fetcher.request_community_guide(
            &source_pin.id,
            &source_pin.description,
            &source_pin.image_url,
            {
                let disp = display_pin_id.clone();
                let src = source_pin_id.clone();
                let prev = preview_cb.clone();
                let state_weak = Arc::downgrade(self);
                move |guide| {
                    if let Some(st) = state_weak.upgrade() {
                        st.deliver_guide_to_targets(&disp, &src, prev.as_deref(), None, &guide);
                    }
                }
            },
            None,
        ) || appsample_fb
            .as_ref()
            .is_some_and(|(as_id, as_desc, as_img)| {
                let lead = if !source_pin.description.is_empty() {
                    source_pin.description.as_str()
                } else {
                    as_desc.as_str()
                };
                self.request_appsample_fallback_guide(
                    &display_pin.id,
                    &source_pin.id,
                    preview_lead.as_deref(),
                    as_id,
                    lead,
                    as_img,
                )
            })
            || (!source_pin.image_url.is_empty()
                && self.guide_fetcher.request_inline_guide(
                    &source_pin.id,
                    &source_pin.description,
                    &source_pin.image_url,
                    {
                        let disp = display_pin_id;
                        let src = source_pin_id;
                        let prev = preview_cb;
                        let state_weak = Arc::downgrade(self);
                        move |guide| {
                            if let Some(st) = state_weak.upgrade() {
                                st.deliver_guide_to_targets(
                                    &disp,
                                    &src,
                                    prev.as_deref(),
                                    None,
                                    &guide,
                                );
                            }
                        }
                    },
                    None,
                ));

        let loading_any = self.guide_fetcher.is_loading(&source_pin.id, None)
            || hoyolab_id.is_some_and(|hid| self.guide_fetcher.is_loading(hid, None))
            || appsample_fb
                .as_ref()
                .is_some_and(|(as_id, _, _)| self.guide_fetcher.is_loading(as_id, None));
        if queued {
            self.nav_hud.set_guide_status("loading");
        } else if !loading_any {
            let cur_has_content = display_pin.id == source_pin.id
                && display_pin.has_spot_content();
            self.nav_hud.set_guide_status(if cur_has_content {
                ""
            } else {
                "empty"
            });
        }
    }

    pub fn broadcast_nav_mark(&self, pin: &NavPin, action: &str) -> bool {
        if !self.server.has_active_map_client(10.0) {
            return false;
        }
        // Guard cross-provider pin-ID namespace: never send a HoYoLAB numeric ID to an active
        // AppSample/Kongying tab (or vice versa), where the web page would silently ignore it
        // and lose the player's mark.
        let active_prov = self.server.active_provider();
        if (active_prov == "appsample" && !pin.id.starts_with("appsample:"))
            || (active_prov == "kongying" && !pin.id.starts_with("kongying:"))
            || (is_official_web_provider(&active_prov)
                && (pin.id.starts_with("appsample:") || pin.id.starts_with("kongying:")))
        {
            return false;
        }
        self.server.broadcast(
            json!({
                "type": "NAV_MARK_PIN",
                "action": action,
                "pin_id": pin.id,
                "lat": pin.lat,
                "lng": pin.lng,
                "map_id": pin.map_id,
                "floor_id": pin.floor_id,
                "is_underground": pin.is_underground,
                "is_route_stop": pin.stop_kind.is_some(),
                "name": self.resolve_pin_display_name(pin, &get_language()),
            }),
            false,
            false,
        );
        true
    }

    pub fn broadcast_target_lock_state(&self) {
        let locked_pin = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked_target_pin()
            .cloned();
        let lang = get_language();
        let locked_val = locked_pin
            .as_ref()
            .map(|p| self.localized_pin_for_wire(p, &lang).to_wire_json());
        self.server.broadcast(
            json!({
                "type": "TARGET_LOCK_UPDATED",
                "locked_target": locked_val,
            }),
            false,
            false,
        );
    }

    pub fn active_target_wire_json(&self) -> Value {
        let (pin, is_locked, is_route_stop, accent) = {
            let nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(pin) = nav.current_target_peek().cloned() else {
                return Value::Null;
            };
            let is_locked = nav
                .locked_target_pin()
                .is_some_and(|locked| locked.id == pin.id);
            let is_route_stop = pin.stop_kind.is_some();
            let accent: Option<String> = if is_route_stop {
                nav.active_route_doc()
                    .filter(|(doc, _)| doc.map_id == pin.map_id)
                    .and_then(|(doc, sec_idx)| doc.sections.get(sec_idx))
                    .map(|sec| sec.color.clone())
            } else {
                None
            };
            (pin, is_locked, is_route_stop, accent)
        };
        let mode = if is_locked {
            "locked"
        } else if is_route_stop {
            "route"
        } else {
            "auto"
        };
        let lang = get_language();
        let mut val = self.localized_pin_for_wire(&pin, &lang).to_wire_json();
        if let Value::Object(ref mut m) = val {
            m.insert("is_locked".to_owned(), Value::Bool(is_locked));
            m.insert("is_route_stop".to_owned(), Value::Bool(is_route_stop));
            m.insert("mode".to_owned(), Value::String(mode.to_owned()));
            m.insert(
                "accent".to_owned(),
                accent.map(Value::String).unwrap_or(Value::Null),
            );
        }
        val
    }

    pub fn broadcast_active_target_state(&self, force: bool) {
        let target_val = self.active_target_wire_json();
        let sig = match target_val.as_object() {
            Some(obj) => {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
                let mode = obj.get("mode").and_then(Value::as_str).unwrap_or("auto");
                let map_id = obj.get("map_id").and_then(Value::as_i64).unwrap_or(2);
                let lat = obj.get("lat").and_then(Value::as_f64).unwrap_or(0.0);
                let lng = obj.get("lng").and_then(Value::as_f64).unwrap_or(0.0);
                let accent = obj.get("accent").and_then(Value::as_str).unwrap_or("");
                format!("{id}|{name}|{mode}|{map_id}|{lat:.2}|{lng:.2}|{accent}")
            }
            None => String::new(),
        };
        {
            let mut guard = self
                .last_bcast_active_target_sig
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !force && *guard == sig {
                return;
            }
            *guard = sig;
        }
        self.server.broadcast_ephemeral(json!({
            "type": "NAV_TARGET_UPDATED",
            "target": target_val,
        }));
    }

    pub fn set_engine_active(&self, active: bool) -> bool {
        self.engine_active.store(active, Ordering::Release);
        self.server.set_engine_active(active);
        if active {
            self.engine_wake.notify_waiters();
        }

        for act in HOTKEY_ACTIONS {
            self.hotkey_mgr.set_enabled(act, active);
        }

        if !active {
            self.stop_guide_video(true, true);
            self.nav_hud.set_edit_mode(false);
            self.nav_hud.set_guide_open(false, None);
            self.set_radar_edit_mode(false);
            self.set_video_overlay_edit_mode(false);
            self.hide_radar();
            self.hide_video_overlay();
            self.state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset();
            self.pause_minimap_tracker("standby");
        }
        self.sync_nav_hud_user_enabled();
        self.sync_edit_mode_escape_hotkey();
        self.refresh_tray_state();
        active
    }

    pub fn set_hotkeys(&self, payload: &Value) -> CoreResult<Value> {
        let req_map = payload.as_object().cloned().unwrap_or_default();
        let has_batch = HOTKEY_ACTIONS
            .iter()
            .any(|act| req_map.contains_key(&format!("hotkey_{act}")));

        let mut results = Map::new();
        let mut all_ok = true;
        let mut nav_changed = false;
        let mut applied: Vec<(String, String)> = Vec::new();

        // Keep `config_io_lock` outermost and NEVER hold `self.config.write()` across
        // `hotkey_mgr.update_binding` -> `join_hook_thread`, because `gh-kb-hook` invokes
        // `should_suppress` -> `config.read()`, which would AB-BA deadlock.
        let _io_guard = self
            .config_io_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        {
            let mut apply_one = |act: &str, raw_key: &str| {
                let norm = raw_key.trim().to_ascii_lowercase();
                if norm.is_empty() || !HOTKEY_ACTIONS.contains(&act) {
                    all_ok = false;
                    results.insert(
                        act.to_owned(),
                        json!({"ok": false, "hotkey": norm, "display_name": ""}),
                    );
                    return;
                }
                let ok = self.hotkey_mgr.update_binding(act, &norm);
                let dname = if ok {
                    applied.push((act.to_owned(), norm.clone()));
                    if act.starts_with("nav_") {
                        nav_changed = true;
                    }
                    self.hotkey_mgr.get_display_name(act)
                } else {
                    all_ok = false;
                    format_hotkey_display_name(&norm)
                };
                results.insert(
                    act.to_owned(),
                    json!({"ok": ok, "hotkey": norm, "display_name": dname}),
                );
            };

            if has_batch {
                for act in HOTKEY_ACTIONS {
                    let kname = format!("hotkey_{act}");
                    let val_str = json_str_trimmed(req_map.get(&kname));
                    if !val_str.is_empty() {
                        apply_one(act, &val_str);
                    }
                }
            } else if req_map.contains_key("action") && req_map.contains_key("hotkey") {
                let act = json_str_trimmed(req_map.get("action")).to_ascii_lowercase();
                let new_k = json_str_trimmed(req_map.get("hotkey"));
                apply_one(&act, &new_k);
            }
        }

        if nav_changed {
            self.refresh_nav_hud_labels();
        }

        if !applied.is_empty() {
            let cfg_clone = {
                let mut cfg = self.config.write().unwrap_or_else(|e| e.into_inner());
                for (act, norm) in &applied {
                    set_hotkey_field(&mut cfg, act, norm);
                }
                self.config_gen.fetch_add(1, Ordering::Release);
                cfg.clone()
            };
            if let Err(err) = self.save_config_locked(&cfg_clone) {
                tracing::warn!(
                    "Failed to save config after set_hotkeys ({}): {err}",
                    self.config_path.display()
                );
            }
        }

        Ok(json!({
            "ok": all_ok,
            "results": results,
        }))
    }

    pub fn is_foreground_for_gamepad(&self) -> bool {
        if !self.engine_active.load(Ordering::Acquire) {
            return false;
        }
        let mut own_hwnds = Vec::new();
        if let Some(h) = self.nav_hud.hwnd() {
            own_hwnds.push(h);
        }
        own_hwnds.extend(self.mmap_overlay.hwnds());
        if let Ok(guard) = self.radar_map.try_lock()
            && let Some(ref ctrl) = *guard
            && let Some(h) = ctrl.hwnd()
        {
            own_hwnds.push(h);
        }
        if WindowFinder::is_foreground_game_or_own(&WINDOW_TITLES, &own_hwnds) {
            return true;
        }
        let active_prov = self.server.active_provider();
        WindowFinder::is_foreground_map_browser(Some(active_prov.as_str()))
    }

    pub fn gamepad_status_json(&self) -> Value {
        let gp_cfg = self.config.read().unwrap_or_else(|e| e.into_inner()).gamepad.clone();
        let snap = self.gamepad_mgr.telemetry_snapshot();
        let style = GamepadGlyphStyle::from_str_lossy(&snap.detected_glyph_style);
        let bindings = gp_cfg.resolved_bindings_map();
        let mut display_bindings = Map::new();
        for act in GAMEPAD_ACTION_NAMES {
            let combo = bindings.get(act).map(String::as_str).unwrap_or("");
            let disp = if combo.is_empty() {
                String::new()
            } else {
                format_gamepad_combo_display(combo, style)
            };
            display_bindings.insert(act.to_owned(), Value::String(disp));
        }

        json!({
            "enabled": gp_cfg.enabled,
            "hud_safe_area": gp_cfg.hud_safe_area,
            "glyph_style": gp_cfg.glyph_style,
            "detected_glyph_style": snap.detected_glyph_style,
            "trigger_threshold": gp_cfg.trigger_threshold,
            "stick_deadzone": gp_cfg.stick_deadzone,
            "bindings": bindings,
            "display_bindings": Value::Object(display_bindings),
            "connected_controllers": snap.connected_controllers,
            "poll_hz": snap.poll_hz,
            "foreground_active": snap.foreground_active,
        })
    }

    fn apply_gamepad_runtime_update(&self, next_gp: &gh_core::gamepad::GamepadConfig, safe_changed: bool) -> Value {
        self.gamepad_mgr.update_config(next_gp.clone());
        if safe_changed {
            self.nav_hud.set_gamepad_mode(next_gp.hud_safe_area);
        }
        self.refresh_nav_hud_labels();
        let status_json = self.gamepad_status_json();
        self.server.broadcast(
            json!({
                "type": "GAMEPAD_UPDATED",
                "gamepad": status_json,
            }),
            false,
            false,
        );
        status_json
    }

    /// Runs when a controller connects or leaves. The Mini-HUD button names depend on the
    /// controller family, which is unknown until the controller is detected after startup.
    pub fn handle_controllers_changed(self: &Arc<Self>) {
        let count = self.gamepad_mgr.telemetry_snapshot().connected_controllers.len();
        if !self.maybe_auto_enable_gamepad_with_count(count) {
            self.refresh_nav_hud_labels();
        }
    }

    pub fn maybe_auto_enable_gamepad_with_count(
        self: &Arc<Self>,
        connected_count: usize,
    ) -> bool {
        if connected_count == 0 {
            return false;
        }
        {
            let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
            if !cfg.gamepad.should_auto_enable_on_connect() {
                return false;
            }
        }
        let (_cfg_clone, (activated, next_gp, safe_changed), _) = self.mutate_and_save_config(|cfg| {
            let prev_safe = cfg.gamepad.hud_safe_area;
            if !cfg.gamepad.should_auto_enable_on_connect() {
                return (false, cfg.gamepad.clone(), false);
            }
            cfg.gamepad.activate_safe_defaults();
            let safe_changed = cfg.gamepad.hud_safe_area != prev_safe;
            (true, cfg.gamepad.clone(), safe_changed)
        });
        if !activated {
            return false;
        }
        tracing::info!("[Gamepad] Auto-enabled safe default bindings on first controller connect");
        self.apply_gamepad_runtime_update(&next_gp, safe_changed);
        true
    }

    pub fn set_gamepad(self: &Arc<Self>, payload: &Value) -> CoreResult<Value> {
        let req = payload.as_object().cloned().unwrap_or_default();
        let (_cfg_clone, (next_gp, safe_changed), _) = self.mutate_and_save_config(|cfg| {
            let prev_safe = cfg.gamepad.hud_safe_area;
            cfg.gamepad.user_configured = true;

            if let Some(b) = req.get("enabled").and_then(Value::as_bool) {
                cfg.gamepad.enabled = b;
            }
            if let Some(b) = req
                .get("hud_safe_area")
                .or_else(|| req.get("gamepad_hud_layout"))
                .and_then(Value::as_bool)
            {
                cfg.gamepad.hud_safe_area = b;
            }
            if let Some(gs) = req.get("glyph_style").and_then(Value::as_str) {
                cfg.gamepad.glyph_style = gs.to_owned();
            }
            if let Some(tt) = req.get("trigger_threshold").and_then(Value::as_f64)
                && tt.is_finite()
            {
                cfg.gamepad.trigger_threshold = tt as f32;
            }
            if let Some(sd) = req.get("stick_deadzone").and_then(Value::as_f64)
                && sd.is_finite()
            {
                cfg.gamepad.stick_deadzone = sd as f32;
            }
            if req.get("clear").and_then(Value::as_bool) == Some(true) {
                cfg.gamepad.bindings.clear();
            }
            if let Some(preset) = req.get("preset").and_then(Value::as_str)
                && preset.trim().eq_ignore_ascii_case("safe")
            {
                cfg.gamepad.bindings = safe_default_gamepad_bindings();
            }
            if let Some(map) = req.get("bindings").and_then(Value::as_object) {
                for (act, val) in map {
                    if let Some(combo) = val.as_str() {
                        cfg.gamepad.set_action_binding(act, combo);
                    }
                }
            }
            if let (Some(act), Some(combo)) = (
                req.get("action").and_then(Value::as_str),
                req.get("combo").or_else(|| req.get("binding")).and_then(Value::as_str),
            ) {
                cfg.gamepad.set_action_binding(act, combo);
            }

            cfg.gamepad.normalize();
            let safe_changed = cfg.gamepad.hud_safe_area != prev_safe;
            (cfg.gamepad.clone(), safe_changed)
        });

        let status_json = self.apply_gamepad_runtime_update(&next_gp, safe_changed);
        Ok(json!({
            "ok": true,
            "gamepad": status_json,
        }))
    }

    pub fn handle_gamepad_record(&self, mode: &str, payload: &Value) -> CoreResult<Value> {
        let req = payload.as_object().cloned().unwrap_or_default();
        match mode {
            "start" => {
                let action = req
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                self.gamepad_mgr
                    .start_recording(action)
                    .map_err(CoreError::InvalidArgument)?;
            }
            "cancel" => {
                self.gamepad_mgr.cancel_recording();
            }
            _ => {}
        }
        let record = self.gamepad_mgr.poll_record_status();
        Ok(json!({
            "ok": true,
            "record": record,
        }))
    }

    pub fn check_gamepad_conflicts(&self, payload: &Value) -> CoreResult<Value> {
        let req = payload.as_object().cloned().unwrap_or_default();
        let cfg_gp = self.config.read().unwrap_or_else(|e| e.into_inner()).gamepad.clone();
        let snap = self.gamepad_mgr.telemetry_snapshot();
        let lang = req
            .get("lang")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(get_language);

        let mut bindings = cfg_gp.bindings;
        if let Some(map) = req.get("bindings").and_then(Value::as_object) {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    bindings.insert(k.to_ascii_lowercase(), s.to_owned());
                }
            }
        }
        let raw_style = req
            .get("glyph_style")
            .and_then(Value::as_str)
            .unwrap_or(&cfg_gp.glyph_style);
        let style = match GamepadGlyphStyle::from_str_lossy(raw_style) {
            GamepadGlyphStyle::Auto => GamepadGlyphStyle::from_str_lossy(&snap.detected_glyph_style),
            other => other,
        };

        Ok(HotkeyConflictAdvisor::analyze_gamepad_bindings(
            &bindings,
            &lang,
            style,
        ))
    }

    pub fn set_language(self: &Arc<Self>, lang: &str) -> CoreResult<Value> {
        let lower = lang.trim().to_ascii_lowercase();
        let raw = if gh_core::config::VALID_LANGUAGES.contains(&lower.as_str()) {
            lower
        } else {
            "auto".to_owned()
        };

        let (_cfg_clone, (resolved, offline_gate), _) = self.mutate_and_save_config(|cfg| {
            let resolved = set_language(Some(&raw), Some(&Win32LocaleProvider::new()));
            cfg.language = raw.clone();
            let offline = !cfg.hoyolab_sync.auto_check_on_startup
                || cfg.hoyolab_sync.auto_update_mode.eq_ignore_ascii_case("off");
            (resolved, offline)
        });

        let cur_map_id = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .as_ref()
            .and_then(|v| json_i64(v.get("map_id")))
            .map(|i| i as i32)
            .unwrap_or(2);

        let (cur_target, route_map_id) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let cur_id = nav.current_target().map(|p| p.id.clone());
            if let Some(ref pid) = cur_id
                && let Some(pin) = nav.get_pin_mut(pid)
            {
                pin.description.clear();
            }
            let r_mid = nav.active_route_doc().map(|(d, _)| d.map_id);
            (nav.current_target().cloned(), r_mid)
        };
        if !offline_gate {
            self.label_catalog.prefetch(cur_map_id, Some(&resolved));
            if let Some(ref tgt) = cur_target
                && tgt.map_id != cur_map_id
            {
                self.label_catalog.prefetch(tgt.map_id, Some(&resolved));
            }
            if let Some(rmid) = route_map_id
                && rmid != cur_map_id
            {
                self.label_catalog.prefetch(rmid, Some(&resolved));
            }
            self.prefetch_map_locales_for_lang(&resolved);
        }
        if !offline_gate && self.world_map.is_open() {
            let wm_mid = self.wm_selected_map_id.load(Ordering::Acquire).max(2);
            self.label_catalog.prefetch_map_locale(wm_mid, Some(&resolved));
        }
        self.refresh_last_sync_localization(&resolved);
        self.refresh_nav_hud_labels();
        self.nav_hud.set_language(Some(&resolved));
        self.refresh_world_map_if_open();

        if let Some(ref tgt) = cur_target
            && !offline_gate
        {
            self.ensure_guide(Some(tgt));
        }

        if let Some(tray) = self
            .tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            tray.set_language(Some(&resolved));
        }
        self.refresh_tray_state();
        self.push_lan_snapshot(true);
        self.broadcast_active_target_state(false);

        Ok(json!({
            "language": raw,
            "resolved": resolved,
        }))
    }

    pub fn set_nav_hud(&self, payload: &Value) -> CoreResult<Value> {
        #[derive(Default)]
        struct NavHudApplyPlan {
            custom_pos_set: Option<Option<[f64; 2]>>,
            position_set: Option<(String, Option<[f64; 2]>)>,
            force_edit_true_on_custom: bool,
            edit_req_toggle: bool,
            edit_req_set: Option<bool>,
            capture_visible_set: Option<bool>,
            combat_auto_fade_disabled: bool,
            guide_video_disabled: bool,
            video_follow_disabled: bool,
            video_overlay_opacity_set: Option<f64>,
            video_overlay_reset: bool,
            guide_zoom_set: Option<String>,
            guide_source_set: Option<String>,
            hide_mmap: bool,
        }

        let req = payload.as_object().cloned().unwrap_or_default();
        let (cfg_clone, plan, _) = self.mutate_and_save_config(|cfg| {
            let mut plan = NavHudApplyPlan::default();

            if let Some(v) = req.get("enabled").or_else(|| req.get("nav_hud_enabled"))
                && !v.is_null()
            {
                cfg.nav_hud_enabled = json_truthy(Some(v), true);
            }

            if let Some(cp_val) = req.get("custom_pos") {
                let parsed = if let Some(arr) = cp_val.as_array()
                    && arr.len() == 2
                    && let (Some(fx), Some(fy)) = (json_f64(Some(&arr[0])), json_f64(Some(&arr[1])))
                    && fx.is_finite()
                    && fy.is_finite()
                {
                    NavMiniHud::norm_custom_pos(Some([fx, fy]))
                } else {
                    None
                };
                cfg.nav_hud_custom_pos = parsed;
                plan.custom_pos_set = Some(parsed);
            }

            if let Some(pos_raw) = req
                .get("position")
                .or_else(|| req.get("nav_hud_position"))
                .and_then(Value::as_str)
            {
                let norm = pos_raw.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    if norm == "custom" && cfg.nav_hud_custom_pos.is_none() {
                        if cfg.nav_hud_position == "custom" {
                            cfg.nav_hud_position = "under_minimap".to_owned();
                        }
                        plan.position_set =
                            Some((cfg.nav_hud_position.clone(), cfg.nav_hud_custom_pos));
                        plan.force_edit_true_on_custom = true;
                    } else {
                        let parsed = NavMiniHud::norm_position_mode(Some(&norm));
                        cfg.nav_hud_position = parsed.as_str().to_owned();
                        plan.position_set =
                            Some((cfg.nav_hud_position.clone(), cfg.nav_hud_custom_pos));
                    }
                }
            }

            if let Some(edit_req) = req.get("edit_mode").filter(|v| !v.is_null()) {
                if edit_req
                    .as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("toggle"))
                {
                    plan.edit_req_toggle = true;
                } else {
                    plan.edit_req_set = Some(json_truthy(Some(edit_req), false));
                }
            }

            if let Some(cap_req) = req
                .get("capture_visible")
                .or_else(|| req.get("nav_hud_capture_visible"))
                .filter(|v| !v.is_null())
            {
                let vis = json_truthy(Some(cap_req), false);
                cfg.nav_hud_capture_visible = vis;
                plan.capture_visible_set = Some(vis);
            }

            if let Some(cf_req) = req.get("combat_auto_fade").filter(|v| !v.is_null()) {
                let en = json_truthy(Some(cf_req), true);
                cfg.combat_auto_fade = en;
                if !en {
                    plan.combat_auto_fade_disabled = true;
                }
            }

            if let Some(gv_req) = req
                .get("guide_video_enabled")
                .or_else(|| req.get("nav_hud_guide_video_enabled"))
                .filter(|v| !v.is_null())
            {
                let en = json_truthy(Some(gv_req), false);
                cfg.nav_hud_guide_video_enabled = en;
                if !en {
                    plan.guide_video_disabled = true;
                }
            }

            if let Some(vf_req) = req.get("video_follow_enabled").filter(|v| !v.is_null()) {
                let en = json_truthy(Some(vf_req), false);
                cfg.video_follow_enabled = en;
                if !en {
                    plan.video_follow_disabled = true;
                    cfg.video_overlay_enabled = false;
                }
            }

            if let Some(vo_req) = req.get("video_overlay_enabled").filter(|v| !v.is_null()) {
                let en = json_truthy(Some(vo_req), false);
                cfg.video_overlay_enabled = en;
                if en {
                    cfg.video_follow_enabled = true;
                }
            }

            if let Some(op_req) = req.get("video_overlay_opacity").and_then(Value::as_f64)
                && op_req.is_finite()
            {
                let clamped = op_req.clamp(
                    gh_core::config::VIDEO_OVERLAY_OPACITY_MIN,
                    gh_core::config::VIDEO_OVERLAY_OPACITY_MAX,
                );
                cfg.video_overlay_opacity = clamped;
                plan.video_overlay_opacity_set = Some(clamped);
            }

            if json_truthy(req.get("video_overlay_reset"), false) {
                cfg.video_overlay_rect = None;
                plan.video_overlay_reset = true;
            }

            if let Some(zoom_req) = req
                .get("guide_zoom_mode")
                .or_else(|| req.get("nav_hud_guide_zoom_mode"))
                .and_then(Value::as_str)
            {
                let norm = NavMiniHud::norm_guide_zoom_mode(Some(zoom_req));
                cfg.nav_hud_guide_zoom_mode = norm.as_str().to_owned();
                plan.guide_zoom_set = Some(cfg.nav_hud_guide_zoom_mode.clone());
            }

            if let Some(src_req) = req
                .get("guide_source")
                .or_else(|| req.get("nav_hud_guide_source"))
                .and_then(Value::as_str)
            {
                let norm = src_req.trim().to_ascii_lowercase();
                if VALID_GUIDE_SOURCES.contains(&norm.as_str()) {
                    cfg.nav_hud_guide_source = norm.clone();
                    plan.guide_source_set = Some(norm);
                }
            }

            if let Some(ov_req) = req.get("mmap_overlay_mode").and_then(Value::as_str) {
                let norm = ov_req.trim().to_ascii_lowercase();
                if VALID_MMAP_OVERLAY_MODES.contains(&norm.as_str()) {
                    cfg.mmap_overlay_mode = norm;
                    if cfg.mmap_overlay_mode == "off" {
                        plan.hide_mmap = true;
                    }
                }
            }

            plan
        });

        // Apply all HUD / Radar / M-Map / Capturer side effects AFTER releasing config_io_lock &
        // config.write() to eliminate AB-BA deadlocks with apply_radar_enabled & config_watcher.
        if let Some(parsed) = plan.custom_pos_set {
            self.nav_hud.set_custom_position(parsed);
        }
        if let Some((pos, custom)) = plan.position_set {
            self.nav_hud.set_position_mode(&pos, custom);
            if plan.force_edit_true_on_custom {
                self.nav_hud.set_edit_mode(true);
            }
        }
        if plan.edit_req_toggle {
            let editing = self.nav_hud.toggle_edit_mode();
            self.set_radar_edit_mode(editing);
            self.set_video_overlay_edit_mode(editing);
        } else if let Some(want) = plan.edit_req_set {
            self.nav_hud.set_edit_mode(want);
            self.set_radar_edit_mode(want);
            self.set_video_overlay_edit_mode(want);
        }
        if let Some(vis) = plan.capture_visible_set {
            self.nav_hud.set_capture_visible(vis);
            self.hud_toast.set_capture_visible(vis);
            if self.radar_active.load(Ordering::Acquire)
                && let Ok(guard) = self.radar_map.lock()
                && let Some(ref ctrl) = *guard
            {
                ctrl.set_capture_visible(vis);
            }
            if self.video_overlay_active.load(Ordering::Acquire)
                && let Ok(guard) = self.video_overlay.lock()
                && let Some(ref ctrl) = *guard
            {
                ctrl.set_capture_visible(vis);
            }
            if !vis {
                self.mmap_overlay.set_capture_visible(false);
                self.capturer.release_window_capture();
            }
        }
        if let Some(op) = plan.video_overlay_opacity_set
            && self.video_overlay_active.load(Ordering::Acquire)
            && let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.set_opacity(op);
        }
        if plan.video_overlay_reset
            && self.video_overlay_active.load(Ordering::Acquire)
            && let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.reset_layout();
        }
        if let Some(ref gz) = plan.guide_zoom_set {
            self.nav_hud.set_guide_zoom_mode(gz);
        }
        if plan.combat_auto_fade_disabled || !cfg_clone.nav_hud_enabled {
            self.set_overlays_combat_faded(false);
        }
        if plan.guide_video_disabled || !cfg_clone.nav_hud_enabled {
            self.stop_guide_video(true, true);
        }
        if plan.video_follow_disabled {
            self.reset_video_follow();
            self.shutdown_video_overlay();
        }
        if plan.hide_mmap {
            self.mmap_overlay.hide();
        }
        let edit_mode = self.nav_hud.is_edit_mode();
        self.sync_nav_hud_user_enabled();
        self.sync_edit_mode_escape_hotkey();
        self.sync_toast_top_clearance();
        self.refresh_tray_state();

        Ok(json!({
            "enabled": cfg_clone.nav_hud_enabled,
            "nav_hud_enabled": cfg_clone.nav_hud_enabled,
            "position": cfg_clone.nav_hud_position,
            "nav_hud_position": cfg_clone.nav_hud_position,
            "custom_pos": cfg_clone.nav_hud_custom_pos,
            "edit_mode": edit_mode,
            "capture_visible": cfg_clone.nav_hud_capture_visible,
            "nav_hud_capture_visible": cfg_clone.nav_hud_capture_visible,
            "combat_auto_fade": cfg_clone.combat_auto_fade,
            "guide_video_enabled": cfg_clone.nav_hud_guide_video_enabled,
            "nav_hud_guide_video_enabled": cfg_clone.nav_hud_guide_video_enabled,
            "video_follow_enabled": cfg_clone.video_follow_enabled,
            "video_overlay_enabled": cfg_clone.video_overlay_enabled,
            "video_overlay_opacity": cfg_clone.video_overlay_opacity,
            "video_overlay_rect": cfg_clone.video_overlay_rect,
            "guide_zoom_mode": cfg_clone.nav_hud_guide_zoom_mode,
            "nav_hud_guide_zoom_mode": cfg_clone.nav_hud_guide_zoom_mode,
            "guide_source": cfg_clone.nav_hud_guide_source,
            "nav_hud_guide_source": cfg_clone.nav_hud_guide_source,
            "mmap_overlay_mode": cfg_clone.mmap_overlay_mode,
        }))
    }

    /// Keeps `NavMiniHud`'s atomic user-enabled flag synchronized with config and engine state so
    /// in-flight tracking ticks cannot resurrect the Mini-HUD after it is switched off.
    pub fn sync_nav_hud_user_enabled(&self) {
        let enabled = {
            let g = self.config.read().unwrap_or_else(|e| e.into_inner());
            g.nav_hud_enabled
        } && self.engine_active.load(Ordering::Acquire);
        self.nav_hud.set_user_enabled(enabled);
    }

    /// Keeps top-center toast notifications clear of the Mini-HUD when positioned at `top_center`.
    pub fn sync_toast_top_clearance(&self) {
        let (enabled, pos, scale) = {
            let g = self.config.read().unwrap_or_else(|e| e.into_inner());
            (g.nav_hud_enabled, g.nav_hud_position.clone(), g.nav_hud_scale)
        };
        let clearance = if enabled && pos.eq_ignore_ascii_case("top_center") {
            (108.0 * scale).round() as i32
        } else {
            0
        };
        self.hud_toast.set_top_clearance_y(clearance);
    }

    /// Who owns sync/mark feedback for the event happening now: `true` = in-game HUD toast +
    /// chime, `false` = the HoYoLAB page (its own toast/beep/animation). Replaces the old manual
    /// "Single-Monitor Mode" toggle: the in-game HUD speaks up whenever the user cannot see a map
    /// tab (no fresh `visible` report), and always on a single monitor where the browser sits
    /// behind the game even if Chromium's occlusion tracking misreports it.
    pub fn native_feedback_wanted(&self) -> bool {
        WindowFinder::get_monitor_count() <= 1 || !self.server.any_map_tab_visible()
    }

    pub fn handle_debug_action(&self, trigger_source: &str, user_note: &str, broadcast: bool) -> Value {
        // Keep Lazy ZIP (`create_zip: false`) when a browser client is connected so the Extension
        // Popup's note modal can append a note before zipping. When NO browser is connected,
        // `Alt+F12` immediately creates a ready-to-share `.zip` so standalone No-Browser users can
        // report bugs without ever opening a browser.
        let create_zip =
            trigger_source != "hotkey_debug" || !self.server.has_active_map_client(10.0);
        let bundle = self
            .diagnostics
            .capture_and_create_bundle_with_zip(
                None,
                None,
                trigger_source,
                user_note,
                true,
                None,
                "",
                None,
                None,
                create_zip,
            )
            .unwrap_or_else(|e| json!({"success": false, "error": e.to_string()}));
        self.invalidate_wm_disk_meta_cache();
        self.refresh_world_map_if_open();
        if broadcast {
            self.server.broadcast(
                json!({
                    "type": "DIAGNOSTIC_CAPTURED",
                    "folder_name": bundle.get("folder_name").and_then(Value::as_str).unwrap_or(""),
                    "zip_name": bundle.get("zip_name").and_then(Value::as_str).unwrap_or(""),
                    "zip_created": bundle.get("zip_created").and_then(Value::as_bool).unwrap_or(false),
                    "zip_size_bytes": bundle.get("zip_size_bytes").and_then(Value::as_u64).unwrap_or(0),
                    "has_world_coords": bundle.get("has_world_coords").and_then(Value::as_bool).unwrap_or(false),
                    "reason": bundle.get("reason").and_then(Value::as_str).unwrap_or(""),
                    "summary": bundle.get("summary").cloned().unwrap_or(Value::Null),
                }),
                false,
                false,
            );
        }
        self.confirm_diagnostic_in_game(trigger_source, &bundle);
        bundle
    }

    /// Confirms an `Alt+F12` capture in game with a toast and chime.
    ///
    /// The only other sign of a save is the HoYoLAB page's note modal, which sits on another
    /// monitor or behind the fullscreen game, and third-party map tabs show nothing at all. So
    /// without this the player cannot tell whether the report was saved. Captures started from
    /// the web page or the tray are confirmed there and get no toast. Returns the toast title
    /// when one was shown.
    pub fn confirm_diagnostic_in_game(&self, trigger_source: &str, bundle: &Value) -> Option<String> {
        if trigger_source != "hotkey_debug" {
            return None;
        }
        let (title, detail, kind, sound) = diagnostic_toast_content(bundle);
        let rect = self.game_state.lock().unwrap_or_else(|e| e.into_inner()).rect;
        let delivered = self.hud_toast.show_toast(&title, &detail, kind, 3500, rect);
        let sound_played = self.audio.play_cue(AudioCue::Alerts, sound, false);
        self.record_session_event_with("hud_feedback", || {
            json!({
                "event_type": "DIAGNOSTIC",
                "status": if kind == ToastKind::Success { "saved" } else { "error" },
                "seq": 0,
                "shown": true,
                "reason": "",
                "output": "toast",
                "delivered": delivered,
                "sound": sound,
                "sound_played": sound_played,
            })
        });
        Some(title)
    }

    pub fn build_diag_env_health(&self) -> Value {
        let mut contended_locks: Vec<&'static str> = Vec::new();
        let cfg_opt = match self.config.try_read() {
            Ok(c) => Some(c.clone()),
            Err(_) => {
                contended_locks.push("config");
                None
            }
        };
        let (game_hwnd, uipi_val) = match self.game_state.try_lock() {
            Ok(gs) => (
                gs.hwnd,
                gs.uipi_status
                    .as_ref()
                    .and_then(|u| serde_json::to_value(u).ok())
                    .unwrap_or(Value::Null),
            ),
            Err(_) => {
                contended_locks.push("game_state");
                (None, Value::Null)
            }
        };

        let (paimon_bootstrapped, global_relocator_ready, tracker_json) =
            match self.tracker.try_lock() {
                Ok(g) => g
                    .as_ref()
                    .map(|(tr, _)| {
                        let (dx, dy) = tr.calibrated_offset_px();
                        let paimon = tr.has_paimon_tpl();
                        let reloc = tr.global_relocator_ready();
                        let tj = json!({
                            "state": tr.state().as_str(),
                            "mode": tr.minimap_mode().as_str(),
                            "zoom_regime": tr.zoom_regime().as_str(),
                            "hud_layout": if tr.active_gamepad_hud() { "gamepad" } else { "desktop" },
                            "calibrated_offset_px": [dx, dy],
                            "matcher_calls": tr.matcher_calls(),
                            "stationary_skips": tr.stationary_skips(),
                            "last_match_ms": (tr.last_match_ms() * 100.0).round() / 100.0,
                            "last_paimon_score": (tr.last_paimon_score() * 1000.0).round() / 1000.0,
                            "paimon_heal_count": tr.paimon_heal_count(),
                            "paimon_tpl_stats": tr.paimon_tpl_stats().map(|(m, s, b)| json!([
                                (m * 10.0).round() / 10.0,
                                (s * 10.0).round() / 10.0,
                                (b * 1000.0).round() / 1000.0,
                            ])),
                        });
                        (paimon, reloc, tj)
                    })
                    .unwrap_or((false, false, json!({"state": "unavailable"}))),
                Err(_) => {
                    contended_locks.push("tracker");
                    (false, false, json!({"state": "contended"}))
                }
            };

        let (route_active, route_provider, route_sections) = match self.nav_controller.try_lock() {
            Ok(nav) => {
                if let Some((doc, _)) = nav.active_route_doc() {
                    (true, doc.source.provider.clone(), doc.sections.len())
                } else {
                    (false, String::new(), 0)
                }
            }
            Err(_) => {
                contended_locks.push("nav_controller");
                (false, "contended".to_owned(), 0)
            }
        };

        let (radar_running, radar_visible, radar_edit_mode) = match self.radar_map.try_lock() {
            Ok(g) => match g.as_ref() {
                Some(c) => (c.is_running(), c.is_visible(), c.is_edit_mode()),
                None => (false, false, false),
            },
            Err(_) => {
                contended_locks.push("radar_map");
                (self.is_radar_active(), false, false)
            }
        };

        let assets = self.live_assets();
        let (terrain_count, cave_count, ui_anchors_count, ocr_available) = assets
            .locator
            .as_ref()
            .map(|l| {
                (
                    l.terrain_map_count(),
                    l.cave_masks().len(),
                    l.ui_anchors().len(),
                    l.has_ocr(),
                )
            })
            .unwrap_or((0, 0, 0, false));

        let conflicts_summary = if let Some(ref cfg) = cfg_opt {
            let mut bindings = BTreeMap::new();
            for act in HOTKEY_ACTIONS {
                bindings.insert(act.to_owned(), get_hotkey_field(cfg, act));
            }
            let req = json!({
                "bindings": bindings,
                "lang": get_language(),
                "suppress_enabled": cfg.hotkey_suppress_conflicts,
            });
            let analysis = self
                .conflict_advisor
                .check_conflicts(&req)
                .unwrap_or(Value::Null);
            let mut internal_count = 0usize;
            let mut genshin_count = 0usize;
            let mut external_count = 0usize;
            if let Some(actions) = analysis.get("actions").and_then(Value::as_object) {
                for act_val in actions.values() {
                    if let Some(list) = act_val.get("conflicts").and_then(Value::as_array) {
                        for c in list {
                            match c.get("kind").and_then(Value::as_str).unwrap_or("") {
                                "internal" => internal_count += 1,
                                "genshin" => genshin_count += 1,
                                _ => external_count += 1,
                            }
                        }
                    }
                }
            }
            json!({
                "internal_count": internal_count,
                "genshin_count": genshin_count,
                "external_count": external_count,
            })
        } else {
            json!({})
        };

        let radar_pins_cached = match self.radar_pins.try_lock() {
            Ok(g) => g.as_ref().map(|(_, pins)| pins.len()).unwrap_or(0),
            Err(_) => {
                contended_locks.push("radar_pins");
                0
            }
        };
        let app_update_mode = cfg_opt
            .as_ref()
            .map(|c| c.app_update_mode.clone())
            .unwrap_or_else(|| "notify".to_owned());
        let updater_snap = self.updater.status_summary_json(&app_update_mode);

        let (video_arrive_gap_ms, video_paint_gap_ms) = self.nav_hud.guide_video_gaps_ms();
        let provider_and_overlays = json!({
            "active_provider": self.server.active_provider(),
            "guide_video_active": self.nav_hud.is_guide_video_active(),
            "guide_video_arrive_gap_ms": video_arrive_gap_ms,
            "guide_video_paint_gap_ms": video_paint_gap_ms,
            "poll_waiters": self.server.active_poll_waiters(),
            "has_active_client": self.server.has_active_client(15.0),
            "has_active_map_client": self.server.has_active_map_client(10.0),
            "radar_pins_cached": radar_pins_cached,
            "radar_active": self.is_radar_active(),
            "radar_running": radar_running,
            "radar_visible": radar_visible,
            "radar_edit_mode": radar_edit_mode,
            "nav_hud_guide_open": self.nav_hud.is_guide_open(),
            "nav_hud_edit_mode": self.nav_hud.is_edit_mode(),
            "route_active": route_active,
            "route_provider": route_provider,
            "route_sections": route_sections,
            "lan_companion_running": self.lan_companion.is_running(),
            "app_update_mode": app_update_mode,
            "app_update_phase": updater_snap.get("phase").cloned().unwrap_or(Value::Null),
        });

        let hook_health =
            serde_json::to_value(self.hotkey_mgr.health_snapshot()).unwrap_or(Value::Null);
        let process_resources =
            serde_json::to_value(gh_win32::sys_info::collect_process_resources())
                .unwrap_or(Value::Null);
        let tracking_perf = self
            .diag_perf
            .snapshot(self.start_instant.elapsed().as_millis() as u64);
        let gamepad_health = self.gamepad_mgr.telemetry_snapshot();

        let game_prefs_json = match self.game_display_prefs.as_ref() {
            Some(p) => json!({
                "ocr_lang": p.bcp47_ocr_tag(),
                "minimap_follow_view": p.minimap_is_follow_view(),
                "gamma_value": p.gamma_value,
                "gamma_non_default": p.gamma_is_non_default(),
                "map_open_vk": p.map_open_vk,
            }),
            None => Value::Null,
        };

        let native_ui_perf = serde_json::to_value(self.world_map.perf_snapshot())
            .unwrap_or_else(|_| json!({}));
        json!({
            "uptime_sec": self.start_instant.elapsed().as_secs(),
            "elevated_self": gh_win32::game_settings::is_process_elevated(),
            "engine_active": self.engine_active.load(Ordering::Acquire),
            "game_hwnd": game_hwnd,
            "uipi_status": uipi_val,
            "game_display_prefs": game_prefs_json,
            "chat_ui_open": self.hotkey_mgr.is_chat_ui_open(),
            "datasets": {
                "multimap_maps_count": assets.maps_db.maps.len(),
                "terrain_maps_count": terrain_count,
                "cave_masks_count": cave_count,
                "ui_anchors_count": ui_anchors_count,
                "paimon_bootstrapped": paimon_bootstrapped,
                "global_relocator_ready": global_relocator_ready,
                "ocr_available": ocr_available,
                "hd_tile_downloads": assets.hd_provider.downloads(),
            },
            "minimap_tracker": tracker_json,
            "wgc_window_capture": self.capturer.window_capture_status(),
            "mmap_overlay_capture_visible": self.mmap_overlay.capture_visible(),
            "hotkey_conflicts_summary": conflicts_summary,
            "hook_health": hook_health,
            "connected_controllers": gamepad_health.connected_controllers,
            "gamepad_health": gamepad_health,
            "process_resources": process_resources,
            "tracking_perf": tracking_perf,
            "provider_and_overlays": provider_and_overlays,
            "local_pin_store": self.local_pin_store_diag_json(),
            "sync_journal": self.sync_journal_diag_json(),
            "native_ui_perf": native_ui_perf,
            "previous_session": self.previous_session.clone().unwrap_or(Value::Null),
            "contended_locks": contended_locks,
            "runtime_timeline": self.event_ring.snapshot(),
        })
    }

    pub fn handle_switch_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let active_prov = self.server.active_provider();
        let server_cb = self.server.clone();
        let cb = move || {
            server_cb.broadcast(json!({"type": "FOCUS_MAP_TAB"}), false, false);
        };
        let target = WindowSwitcher::toggle_game_and_browser_for_provider(
            &WINDOW_TITLES,
            Some(active_prov.as_str()),
            Some(&cb),
        );
        self.handle_switch_target(target);
    }

    fn handle_switch_target(self: &Arc<Self>, target: &str) {
        if target == "no_browser" {
            let no_browser_fallback = self
                .config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .no_browser_fallback_enabled;
            if no_browser_fallback {
                self.handle_world_map_toggle_hotkey();
                return;
            }
            let rect = self
                .game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rect;
            self.hud_toast.show_toast(
                &t("toast.map_not_ready.title", &[]),
                &t("toast.map_not_ready.detail", &[]),
                ToastKind::Warning,
                2400,
                rect,
            );
            self.audio.play_cue(AudioCue::Alerts, "warning", false);
        }
    }

    pub fn handle_nav_mark_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let (target, dist, ready, now_s) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let tgt = nav.current_target().cloned();
            let d = nav.last_guidance().and_then(|g| {
                if g.target.as_ref().map(|t| &t.id) == tgt.as_ref().map(|t| &t.id) {
                    g.target_distance_m
                } else {
                    None
                }
            });
            (tgt, d, nav.selection_ready(), nav.now_s())
        };
        let Some(target) = target else {
            self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
            self.audio.play_cue(AudioCue::Alerts, "warning", false);
            return;
        };
        if !ready {
            self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
            self.audio.play_cue(AudioCue::Alerts, "warning", false);
            return;
        }
        if matches!(target.stop_kind.as_deref(), Some("waypoint" | "teleport")) {
            let (passed, next_pin) = {
                let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                let next_pin = nav.pass_route_nav_stop(Some(&target.id)).cloned();
                (nav.is_route_stop_done(&target.id), next_pin)
            };
            if !passed {
                self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
                return;
            }
            let name = self.resolve_pin_display_name(&target, &get_language());
            self.nav_flash(
                "hud.flash.waypoint_passed",
                HudPalette::Info,
                2.2,
                &[("name", &name)],
            );
            self.audio.play_cue(AudioCue::PinMark, "info", false);
            self.persist_active_route_state();
            if !self.sync_active_route_progress_update() {
                self.push_lan_snapshot(true);
                self.broadcast_active_target_state(false);
            }
            self.ensure_guide(next_pin.as_ref());
            return;
        }

        let (armed, too_soon) = {
            let conf = self
                .nav_mark_confirm
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let is_armed = conf.pin_id.as_deref() == Some(target.id.as_str())
                && conf.until.is_some_and(|u| now_s < u);
            let early = is_armed
                && conf
                    .armed_at
                    .is_some_and(|a| now_s < a + NAV_MARK_CONFIRM_MIN_DELAY_SECS);
            (is_armed, early)
        };
        if let Some(d) = dist
            && d > NAV_MARK_CONFIRM_DIST_M
        {
            if !armed {
                let mut conf = self
                    .nav_mark_confirm
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                conf.pin_id = Some(target.id.clone());
                conf.armed_at = Some(now_s);
                conf.until = Some(now_s + 3.0);
                let meters = (d.round() as i64).to_string();
                let hk = self.hotkey_mgr.get_display_name("nav_mark");
                self.nav_flash(
                    "hud.flash.far_confirm",
                    HudPalette::Warning,
                    3.0,
                    &[("meters", &meters), ("hotkey", &hk)],
                );
                return;
            }
            if too_soon {
                return;
            }
        }

        {
            let mut conf = self
                .nav_mark_confirm
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            conf.pin_id = None;
            conf.armed_at = None;
            conf.until = None;
        }

        let (marked, lock_changed) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let had_lock = nav.locked_target_pin().is_some();
            nav.mark_collected(Some(&target.id));
            let has_lock = nav.locked_target_pin().is_some();
            (nav.collected_ids.contains(&target.id), had_lock != has_lock)
        };
        if !marked {
            self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
            return;
        }
        if lock_changed {
            self.broadcast_target_lock_state();
        }

        let name = self.resolve_pin_display_name(&target, &get_language());
        if self.broadcast_nav_mark(&target, "mark") {
            self.mirror_live_pin_mark(target.map_id, &target.id, true);
            let undo_hk = self.hotkey_mgr.get_display_name("nav_undo");
            self.nav_flash(
                "hud.flash.marked",
                HudPalette::Success,
                3.2,
                &[("name", &name), ("undo", &undo_hk)],
            );
        } else {
            if self.pin_source_mode() == "no_browser_local"
                && !matches!(target.stop_kind.as_deref(), Some("waypoint" | "teleport"))
                && self.is_locally_managed_pin(&target)
            {
                self.record_local_journal_op(target.map_id, &target.id, PinOpAction::Mark);
            }
            self.nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_local_only_collected(&target.id);
            self.nav_flash(
                "hud.flash.marked_local",
                HudPalette::Success,
                3.2,
                &[("name", &name)],
            );
        }
        self.audio.play_cue(AudioCue::PinMark, "success", false);
        self.refresh_world_map_if_open();
        let section_pushed = self.maybe_notify_route_section_completion();
        if !section_pushed {
            self.persist_active_route_state();
            if !self.sync_active_route_progress_update() {
                self.push_lan_snapshot(true);
                self.broadcast_active_target_state(false);
            }
        }
    }

    pub fn handle_nav_undo_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let (last_action, pin_id, pin_opt, sec_changed) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let prev_sec = nav.active_route_section_index();
            match nav.peek_history() {
                None => (None, String::new(), None, false),
                Some((act, pid)) => {
                    let act_owned = act.to_owned();
                    let pid_owned = pid.to_owned();
                    let pin = nav.get_pin(&pid_owned).cloned();
                    nav.undo();
                    let next_sec = nav.active_route_section_index();
                    (Some(act_owned), pid_owned, pin, prev_sec != next_sec)
                }
            }
        };
        let Some(action) = last_action else {
            self.nav_flash("hud.flash.nothing_to_undo", HudPalette::Info, 2.6, &[]);
            return;
        };
        let mut web_synced = true;
        if action == "collected" {
            if let Some(ref pin) = pin_opt {
                web_synced = self.broadcast_nav_mark(pin, "unmark");
                if web_synced {
                    self.mirror_live_pin_mark(pin.map_id, &pin.id, false);
                } else if self.pin_source_mode() == "no_browser_local"
                    && self.is_locally_managed_pin(pin)
                {
                    self.record_local_journal_op(pin.map_id, &pin.id, PinOpAction::Unmark);
                    web_synced = true;
                }
            } else {
                web_synced = false;
            }
        }
        let lang = get_language();
        let display = pin_opt
            .as_ref()
            .map(|p| self.resolve_pin_display_name(p, &lang))
            .unwrap_or(pin_id);
        if action == "collected" && !web_synced {
            self.nav_flash("hud.flash.web_unmark_failed", HudPalette::Warning, 3.5, &[]);
            self.audio.play_cue(AudioCue::Alerts, "warning", false);
        } else {
            self.nav_flash(
                "hud.flash.undone",
                HudPalette::Info,
                2.6,
                &[("name", &display)],
            );
            self.audio.play_cue(AudioCue::PinMark, "info", false);
        }
        if sec_changed {
            let cached_opt = pin_opt.as_ref().and_then(|p| {
                self.guide_fetcher
                    .get_cached(&p.id, None)
                    .or_else(|| {
                        p.guide_pin_id
                            .as_deref()
                            .filter(|id| PinGuideFetcher::is_fetchable_id(id))
                            .and_then(|hid| self.guide_fetcher.get_cached(hid, None))
                    })
                    .or_else(|| {
                        self.find_nearby_appsample_guide_pin(p)
                            .and_then(|(as_id, _, _)| self.guide_fetcher.get_cached(&as_id, None))
                    })
            });
            match (pin_opt.as_ref(), cached_opt) {
                (Some(p), Some(cached)) => self.apply_guide_for(&p.id, &cached),
                _ => {
                    self.nav_hud.set_guide_status("");
                    self.nav_hud.set_guide_suggestion(None);
                }
            }
        }
        self.persist_active_route_state();
        self.refresh_world_map_if_open();
        if !self.sync_active_route_progress_update() {
            self.push_lan_snapshot(true);
            self.broadcast_active_target_state(false);
        }
    }

    pub fn handle_nav_guide_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let opened = self.nav_hud.toggle_guide();
        if opened {
            let cur = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_target()
                .cloned();
            if cur.is_none() {
                self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
            }
            self.ensure_guide(cur.as_ref());
        } else {
            self.stop_guide_video(true, true);
        }
    }

    /// Shows the target pin's next community guide suggestion (AppSample screenshots, by votes),
    /// so the player can skip memes and unrelated photos. Opens the guide card if it is closed.
    /// When Pin Video Guide is currently active, the first `Alt+N` switches cleanly to the
    /// official image guide (Page 1), and subsequent `Alt+N` presses cycle images only.
    pub fn handle_nav_guide_next_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let cur = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_target()
            .cloned();
        let Some(pin) = cur else {
            self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]);
            return;
        };
        if self.nav_hud.is_guide_open() && self.nav_hud.is_guide_video_active() {
            self.switch_active_guide_video_to_official_image(
                &pin,
                "hud.flash.guide_video_to_image",
                HudPalette::Info,
            );
            return;
        }
        if !self.nav_hud.is_guide_open() {
            self.nav_hud.set_guide_open(true, None);
        }
        let has_direct_comm = self.guide_fetcher.has_community_source(&pin.id);
        let appsample_fb = if has_direct_comm {
            None
        } else {
            self.find_nearby_appsample_guide_pin(&pin)
        };
        let comm_id = if has_direct_comm {
            Some(pin.id.clone())
        } else {
            appsample_fb.as_ref().map(|(id, _, _)| id.clone())
        };
        let target_id = pin.id.clone();
        let state_weak = Arc::downgrade(self);
        let result = match comm_id.as_deref() {
            Some(cid) => self.guide_fetcher.next_community_suggestion(
                cid,
                move |guide| {
                    if let Some(st) = state_weak.upgrade() {
                        st.apply_guide_for(&target_id, &guide);
                        if let Some((i, n)) = guide.suggestion {
                            st.nav_flash(
                                "hud.flash.guide_next",
                                HudPalette::Info,
                                1.6,
                                &[("index", &i.to_string()), ("total", &n.to_string())],
                            );
                        }
                    }
                },
                None,
            ),
            None => NextSuggestion::Unavailable,
        };
        match result {
            NextSuggestion::Queued => {
                self.nav_flash("hud.flash.guide_next_loading", HudPalette::Info, 1.6, &[]);
            }
            NextSuggestion::Single => {
                self.nav_flash("hud.flash.guide_single", HudPalette::Info, 2.0, &[]);
            }
            NextSuggestion::Unavailable => {
                if comm_id.as_deref() == Some(pin.id.as_str()) {
                    // The list is not loaded yet: load the first suggestion.
                    self.ensure_guide(Some(&pin));
                } else if let Some((as_id, as_desc, as_img)) = appsample_fb {
                    if self.guide_fetcher.get_cached(&as_id, None).is_some() {
                        self.nav_flash("hud.flash.guide_no_suggestions", HudPalette::Info, 2.2, &[]);
                    } else {
                        let lead_text = if !pin.description.is_empty() {
                            pin.description.as_str()
                        } else {
                            as_desc.as_str()
                        };
                        if self.request_appsample_fallback_guide(
                            &pin.id,
                            &pin.id,
                            None,
                            &as_id,
                            lead_text,
                            &as_img,
                        ) {
                            self.nav_flash(
                                "hud.flash.guide_next_loading",
                                HudPalette::Info,
                                1.6,
                                &[],
                            );
                        } else {
                            self.nav_flash(
                                "hud.flash.guide_no_suggestions",
                                HudPalette::Info,
                                2.2,
                                &[],
                            );
                        }
                    }
                } else {
                    self.nav_flash("hud.flash.guide_no_suggestions", HudPalette::Info, 2.2, &[]);
                }
            }
        }
    }

    /// Alt+E: locks navigation like clicking a pin and Navigate on the web map, so the player
    /// never has to Alt+Tab. The first press locks the pin already shown; each further press
    /// moves the lock to the next pin. The lock holds until Alt+F marks the pin (guidance then
    /// returns to the nearest pin) or Cancel lock (Alt+F2) clears it. Routes only step.
    pub fn handle_nav_next_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let (in_route, route_title, prev_target_id, picked_pin, locked, lock_changed) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let route_title = nav.active_route_doc().map(|(d, _)| d.title.clone());
            let in_route = route_title.is_some() || nav.is_route_mode();
            let prev_id = nav.current_target_peek().map(|p| p.id.clone());
            let had_lock = nav.locked_target_pin().map(|p| p.id.clone());
            let picked_pin = nav.lock_or_cycle_target();
            let has_lock = nav.locked_target_pin().map(|p| p.id.clone());
            (
                in_route,
                route_title.unwrap_or_default(),
                prev_id,
                picked_pin,
                has_lock.is_some(),
                had_lock != has_lock,
            )
        };
        let picked = picked_pin
            .as_ref()
            .map(|p| self.resolve_pin_display_name(p, &get_language()));
        if lock_changed {
            self.broadcast_target_lock_state();
            self.push_lan_snapshot(true);
        }
        self.broadcast_active_target_state(false);
        self.refresh_world_map_if_open();
        self.ensure_guide(picked_pin.as_ref());
        if in_route {
            let wm_hk = self.hotkey_mgr.get_display_name("world_map_toggle");
            let stayed_same = picked_pin
                .as_ref()
                .map(|p| p.id.as_str())
                == prev_target_id.as_deref();
            if picked_pin.is_none() || stayed_same {
                let label = if route_title.is_empty() {
                    "Route".to_owned()
                } else {
                    route_title
                };
                self.nav_flash(
                    "hud.flash.route_alt_e_locked",
                    HudPalette::Warning,
                    3.6,
                    &[("route", &label), ("wm_hk", &wm_hk)],
                );
            } else if let Some(name) = picked {
                self.nav_flash(
                    "hud.flash.route_next_stop",
                    HudPalette::Info,
                    2.6,
                    &[("name", &name), ("wm_hk", &wm_hk)],
                );
            }
            return;
        }
        match picked {
            Some(name) if locked => {
                self.nav_flash("hud.flash.locked_target", HudPalette::Info, 2.8, &[("name", &name)]);
            }
            Some(name) => {
                self.nav_flash("hud.flash.next", HudPalette::Info, 2.0, &[("name", &name)]);
            }
            None => self.nav_flash("hud.flash.no_target", HudPalette::Warning, 2.6, &[]),
        }
    }

    pub fn handle_nav_unlock_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let cleared = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.clear_user_locks()
        };
        if cleared {
            self.nav_flash("hud.flash.unlocked_target", HudPalette::Info, 2.2, &[]);
            self.audio.play_cue(AudioCue::Nav, "info", false);
            self.broadcast_target_lock_state();
            self.push_lan_snapshot(true);
            self.broadcast_active_target_state(false);
            self.refresh_world_map_if_open();
        } else {
            // Nothing was locked: say so instead of staying silent.
            self.nav_flash("hud.flash.no_lock", HudPalette::Info, 1.8, &[]);
        }
    }

    pub fn handle_nav_detour_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let res = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.detour_lock_or_cycle_nearby_pin()
        };
        match res {
            gh_core::nav_controller::DetourLockResult::Locked(pin)
            | gh_core::nav_controller::DetourLockResult::Cycled(pin) => {
                let name = self.resolve_pin_display_name(&pin, &get_language());
                self.nav_flash(
                    "hud.flash.detour_locked",
                    HudPalette::Info,
                    2.8,
                    &[("name", &name)],
                );
                self.audio.play_cue(AudioCue::Nav, "info", false);
                self.broadcast_target_lock_state();
                self.push_lan_snapshot(true);
                self.broadcast_active_target_state(false);
                self.refresh_world_map_if_open();
            }
            gh_core::nav_controller::DetourLockResult::NoNearbyOffRoute => {
                self.nav_flash("hud.flash.detour_none", HudPalette::Info, 2.0, &[]);
            }
        }
    }

    pub fn handle_nav_floor_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let pos_opt = {
            let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            gs.last_pos.as_ref().and_then(|lp| {
                let wx = lp
                    .get("world_x")
                    .or_else(|| lp.get("lng"))
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())?;
                let wy = lp
                    .get("world_y")
                    .or_else(|| lp.get("lat"))
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())?;
                let map_id = lp
                    .get("map_id")
                    .and_then(Value::as_i64)
                    .map(|v| v as i32)
                    .filter(|&m| m > 0)
                    .unwrap_or(2);
                let cur_is_ug = lp
                    .get("is_underground")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let cur_fid = lp
                    .get("floor_id")
                    .and_then(Value::as_i64)
                    .map(|v| v as i32)
                    .filter(|&f| f > 0);
                Some((map_id, wx, wy, cur_is_ug, cur_fid))
            })
        };
        let Some((map_id, wx, wy, cur_is_ug, cur_fid)) = pos_opt else {
            let _ = self.audio.play_cue(AudioCue::Alerts, "warning", false);
            self.nav_flash("hud.flash.floor_no_pos", HudPalette::Warning, 2.4, &[]);
            return;
        };

        let (has_tracker, tracker_locked) = match self.tracker.try_lock() {
            Ok(guard) => match guard.as_ref() {
                Some((tr, _)) => {
                    let locked = tr.manual_floor_locked();
                    self.wm_last_manual_floor_locked
                        .store(locked, Ordering::Relaxed);
                    (true, locked)
                }
                None => (false, false),
            },
            Err(std::sync::TryLockError::WouldBlock) => {
                (true, self.wm_last_manual_floor_locked.load(Ordering::Relaxed))
            }
            Err(std::sync::TryLockError::Poisoned(e)) => match e.into_inner().as_ref() {
                Some((tr, _)) => {
                    let locked = tr.manual_floor_locked();
                    self.wm_last_manual_floor_locked
                        .store(locked, Ordering::Relaxed);
                    (true, locked)
                }
                None => (false, false),
            },
        };
        let was_locked = tracker_locked
            || (!has_tracker
                && self
                    .floor_cycle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some());

        let maps_db = self.maps_db();
        let mut floors = maps_db.find_overlapping_floors(map_id, wx, wy, 80.0);
        floors.sort_by_key(|r| (r.group_id, r.floor_id));
        floors.dedup_by_key(|r| r.floor_id);
        if floors.is_empty() {
            if was_locked {
                self.clear_manual_floor_lock();
                let _ = self.audio.play_cue(AudioCue::Nav, "info", false);
            } else {
                self.clear_floor_cycle();
                let _ = self.audio.play_cue(AudioCue::Nav, "info", false);
                self.nav_flash("hud.flash.floor_no_cave", HudPalette::Info, 2.2, &[]);
            }
            return;
        }

        let next_target: Option<Option<i32>> = if was_locked {
            let mut guard = self.floor_cycle.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut st) = *guard
                && st.map_id == map_id
                && (wx - st.origin_x).hypot(wy - st.origin_y) <= 120.0
            {
                st.remaining.pop_front()
            } else {
                None
            }
        } else {
            let mut all: Vec<Option<i32>> = floors.iter().map(|r| Some(r.floor_id)).collect();
            all.push(None);
            let cur: Option<i32> = if cur_is_ug { cur_fid } else { None };
            if let Some(pos) = all.iter().position(|&cand| cand == cur) {
                let rot = (pos + 1) % all.len();
                all.rotate_left(rot);
            }
            let mut remaining: VecDeque<Option<i32>> = all.into_iter().collect();
            if let Some(first_t) = remaining.pop_front() {
                *self.floor_cycle.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(FloorCycleState {
                        map_id,
                        origin_x: wx,
                        origin_y: wy,
                        remaining,
                    });
                Some(first_t)
            } else {
                None
            }
        };

        let Some(target_floor) = next_target else {
            self.clear_manual_floor_lock();
            let _ = self.audio.play_cue(AudioCue::Nav, "info", false);
            return;
        };
        let (next_is_ug, next_fid, next_gid) = match target_floor {
            Some(fid) => {
                let gid = floors.iter().find(|r| r.floor_id == fid).map(|r| r.group_id);
                (true, Some(fid), gid)
            }
            None => (false, None, None),
        };
        let _ = self.apply_manual_anchor(
            map_id,
            wx,
            wy,
            next_is_ug,
            next_gid,
            next_fid,
            None,
            true,
        );
        self.refresh_world_map_if_open();
    }

    pub fn handle_route_prev_hotkey(self: &Arc<Self>) {
        self.handle_route_section_step_hotkey(-1);
    }

    pub fn handle_route_next_hotkey(self: &Arc<Self>) {
        self.handle_route_section_step_hotkey(1);
    }

    /// Stops/clears the active route without clearing collected pin history, broadcasting
    /// `ROUTE_UPDATED(active=false)` so overlays, Radar, LAN, and web tabs update immediately.
    pub fn handle_route_stop_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let nav_hud_enabled = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_enabled;
        let mmap_open = self
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state()
            != MapState::Closed;
        let show_toast_feedback = !nav_hud_enabled || mmap_open;
        let game_rect = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rect;

        let (was_active, lock_cleared) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if !nav.is_route_mode() {
                (false, false)
            } else {
                let lc = nav.clear_target_lock();
                nav.clear_route_document();
                (true, lc)
            }
        };
        if !was_active {
            self.nav_flash("hud.flash.route_none", HudPalette::Warning, 2.2, &[]);
            if show_toast_feedback {
                self.hud_toast.show_toast(
                    &t("hud.flash.route_none", &[]),
                    "",
                    ToastKind::Warning,
                    2200,
                    game_rect,
                );
            }
            return;
        }

        self.mmap_overlay.hide();
        {
            let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
            rs.legs.clear();
            rs.legs_gen = rs.legs_gen.wrapping_add(1);
            self.radar_legs_gen.fetch_add(1, Ordering::Release);
            rs.last_route = None;
            rs.active_library_filename = None;
            rs.active_route_key = None;
        }
        if lock_cleared {
            self.broadcast_target_lock_state();
        }
        *self
            .restored_route_notice_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.persist_active_route_state();
        self.push_route_state_update();
        self.invalidate_wm_disk_meta_cache();
        self.refresh_world_map_if_open();
        self.audio.play_cue(AudioCue::Nav, "info", false);

        let msg = t("hud.flash.route_stopped", &[]);
        self.nav_hud.flash(&msg, HudPalette::Info, 2.6);
        if show_toast_feedback {
            self.hud_toast
                .show_toast(&msg, "", ToastKind::Info, 2200, game_rect);
        }
        self.record_diag_event("route_stop_hotkey", "cleared");
    }

    fn handle_route_section_step_hotkey(self: &Arc<Self>, delta: isize) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let (step, next_target) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let step = nav.step_route_section(delta);
            let switched = matches!(step, RouteSectionStepResult::Switched { .. });
            (step, switched.then(|| nav.current_target_peek().cloned()).flatten())
        };
        let nav_hud_enabled = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_enabled;
        let mmap_open = self
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state()
            != MapState::Closed;
        let show_toast_feedback = !nav_hud_enabled || mmap_open;
        let game_rect = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rect;

        match step {
            RouteSectionStepResult::NoRoute => {
                self.nav_flash("hud.flash.route_none", HudPalette::Warning, 2.4, &[]);
                if show_toast_feedback {
                    self.hud_toast.show_toast(
                        &t("hud.flash.route_none", &[]),
                        "",
                        ToastKind::Warning,
                        2200,
                        game_rect,
                    );
                }
            }
            RouteSectionStepResult::SingleSection { section_name, .. } => {
                self.nav_flash(
                    "hud.flash.route_single_section",
                    HudPalette::Info,
                    2.2,
                    &[("name", &section_name)],
                );
                if show_toast_feedback {
                    self.hud_toast.show_toast(
                        &t("hud.flash.route_single_section", &[("name", &section_name)]),
                        "",
                        ToastKind::Info,
                        2200,
                        game_rect,
                    );
                }
            }
            RouteSectionStepResult::Switched {
                section_index,
                section_total,
                section_name,
                done,
                total,
                lock_cleared,
            } => {
                if lock_cleared {
                    self.broadcast_target_lock_state();
                }
                self.persist_active_route_state();
                self.push_route_state_update();
                self.refresh_world_map_if_open();
                self.ensure_guide(next_target.as_ref());
                self.audio.play_cue(AudioCue::Nav, "info", false);

                let sec = format!("S{}/{}", section_index + 1, section_total);
                let progress = format!("{done}/{total}");
                let short_tag = format!("S{}", section_index + 1);
                let sec_name = section_name.trim();
                let msg = if sec_name.is_empty() || sec_name.eq_ignore_ascii_case(&short_tag) {
                    t(
                        "hud.flash.route_section_switched_short",
                        &[("sec", &sec), ("progress", &progress)],
                    )
                } else {
                    t(
                        "hud.flash.route_section_switched",
                        &[("sec", &sec), ("name", sec_name), ("progress", &progress)],
                    )
                };
                self.nav_hud.flash(&msg, HudPalette::Info, 2.6);
                if show_toast_feedback {
                    self.hud_toast
                        .show_toast(&msg, "", ToastKind::Info, 2200, game_rect);
                }
                self.record_diag_event(
                    "route_section_hotkey",
                    &format!("delta={delta} sec={}/{}", section_index + 1, section_total),
                );
            }
        }
    }

    pub fn is_radar_edit_mode(&self) -> bool {
        self.radar_active.load(Ordering::Acquire)
            && self
                .radar_map
                .lock()
                .map(|g| g.as_ref().is_some_and(|c| c.is_edit_mode()))
                .unwrap_or(false)
    }

    pub fn sync_edit_mode_escape_hotkey(&self) {
        let editing = self.nav_hud.is_edit_mode() || self.is_radar_edit_mode();
        let _ = self.hotkey_mgr.set_enabled("edit_mode_cancel", editing);
    }

    pub fn handle_edit_mode_cancel(&self) {
        if !(self.nav_hud.is_edit_mode() || self.is_radar_edit_mode()) {
            let _ = self.hotkey_mgr.set_enabled("edit_mode_cancel", false);
            return;
        }
        self.nav_hud.set_edit_mode(false);
        self.set_radar_edit_mode(false);
        self.set_video_overlay_edit_mode(false);
        let _ = self.hotkey_mgr.set_enabled("edit_mode_cancel", false);
        self.nav_flash("hud.edit.saved", HudPalette::Success, 2.0, &[]);
    }

    pub fn handle_nav_layout_hotkey(&self) {
        let editing = self.nav_hud.toggle_edit_mode();
        self.set_radar_edit_mode(editing);
        self.set_video_overlay_edit_mode(editing);
        self.sync_edit_mode_escape_hotkey();
        if !editing {
            self.nav_flash("hud.edit.saved", HudPalette::Success, 2.0, &[]);
        } else if self.radar_waiting_for_position() {
            // The Mini-HUD shows the edit hint instead of flashes, so explain the empty Radar
            // card with a toast: without it a first-time user sees no map and gives up.
            self.hud_toast.show_toast(
                &t("toast.radar_no_position.title", &[]),
                &t("toast.radar_no_position.body", &[]),
                ToastKind::Info,
                5000,
                Some(self.overlay_anchor_rect()),
            );
        }
    }

    pub fn is_radar_active(&self) -> bool {
        self.radar_active.load(Ordering::Acquire)
    }

    /// `true` when the Radar is on but the tracker feeds it no position (first run, login
    /// screen, menus, pause, map open).
    fn radar_waiting_for_position(&self) -> bool {
        self.radar_active.load(Ordering::Acquire)
            && self
                .radar_map
                .lock()
                .map(|g| g.as_ref().is_none_or(|c| !c.has_live_scene()))
                .unwrap_or(false)
    }

    /// Game window to anchor overlays on when the tracker may have none: the last tracked
    /// rect, else the game window found now, else the primary screen.
    fn overlay_anchor_rect(&self) -> RectI32 {
        let known = self.game_state.lock().unwrap_or_else(|e| e.into_inner()).rect;
        if let Some(r) = known.filter(|r| r.width >= 1000 && r.height >= 600) {
            return r;
        }
        let (x, y, width, height) = match WindowFinder::get_game_window(&WINDOW_TITLES, true) {
            Some((_, l, t, w, h)) => (l, t, w, h),
            None => {
                let (sw, sh) = WindowFinder::get_screen_dimensions();
                (0, 0, sw, sh)
            }
        };
        RectI32 {
            x,
            y,
            width: width.max(640),
            height: height.max(480),
        }
    }

    /// Empty card the Radar shows in Edit Mode until the tracker sends a scene.
    fn radar_edit_placeholder(&self) -> RadarEditPlaceholder {
        RadarEditPlaceholder {
            game_rect: self.overlay_anchor_rect(),
            edit_hint: self.cached_radar_edit_hint(),
            status: t("radar.edit.no_position", &[]),
        }
    }

    pub fn set_radar_edit_mode(&self, enabled: bool) {
        if !self.radar_active.load(Ordering::Acquire) {
            return;
        }
        // Built before locking `radar_map`: it takes `game_state` and may enumerate windows.
        let placeholder = enabled.then(|| self.radar_edit_placeholder());
        if let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            if placeholder.is_some() {
                ctrl.set_edit_placeholder(placeholder);
            }
            ctrl.set_edit_mode(enabled);
        }
    }

    /// `true` when live minimap tracking is on, M-Map is closed, and a finite player position is
    /// already known (so a freshly toggled Radar will receive its first frame on the next tick).
    fn has_known_player_position(&self) -> bool {
        let minimap_on = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .minimap_tracking;
        if !minimap_on {
            return false;
        }
        let map_closed = self
            .state_machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state()
            == MapState::Closed;
        if !map_closed {
            return false;
        }
        self.game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .as_ref()
            .is_some_and(|lp| {
                json_f64(lp.get("lat")).is_some_and(f64::is_finite)
                    && json_f64(lp.get("lng")).is_some_and(f64::is_finite)
            })
    }

    pub fn renew_radar_lease(&self) {
        if !self.radar_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.renew_lease();
        }
    }

    pub fn hide_radar(&self) {
        if !self.radar_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.hide();
        }
    }

    pub fn set_overlays_combat_faded(&self, faded: bool) {
        self.nav_hud.set_combat_faded(faded);
        if self.radar_active.load(Ordering::Acquire)
            && let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.set_combat_faded(faded);
        }
        if self.video_overlay_active.load(Ordering::Acquire)
            && let Ok(guard) = self.video_overlay.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.set_combat_faded(faded);
        }
    }

    pub fn shutdown_radar(&self) {
        self.radar_active.store(false, Ordering::Release);
        self.suppress_ctx.set_radar_hwnd(None);
        let ctrl_opt = self
            .radar_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(ctrl) = ctrl_opt {
            ctrl.close();
        }
        let wm_open = self.world_map.is_open();
        if !wm_open && !self.lan_companion.is_running() {
            self.pin_icon_cache.stop();
        }
        if !wm_open {
            *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.radar_pins_gen.fetch_add(1, Ordering::Release);
        }
        *self
            .radar_overlay_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Enables or completely tears down the Native Floating Live Radar Map.
    /// Turning OFF destroys the Win32 window, UI/decoder threads, icon worker, and all RGBA caches
    /// so zero CPU, threads, HWND, or RAM remain allocated.
    pub fn apply_radar_enabled(self: &Arc<Self>, enabled: bool) {
        self.record_diag_event("radar_toggle", if enabled { "on" } else { "off" });
        if !enabled {
            self.shutdown_radar();
            return;
        }
        // Snapshot config BEFORE locking radar_map to preserve lock order (config -> radar_map).
        let cfg = self.config.read().unwrap_or_else(|e| e.into_inner()).clone();
        let edit_placeholder = self
            .nav_hud
            .is_edit_mode()
            .then(|| self.radar_edit_placeholder());
        let mut slot = self.radar_map.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            self.radar_active.store(true, Ordering::Release);
            return;
        }
        self.pin_icon_cache.reopen();
        let assets: Arc<dyn RadarAssetSource> = Arc::new(AppRadarAssetSource {
            live_assets: Arc::clone(&self.live_assets),
            icon_cache: self.pin_icon_cache.clone(),
        });
        let st_weak = Arc::downgrade(self);
        let on_layout_saved: gh_hud::radar_map::RadarLayoutCallback =
            Arc::new(move |rel_rect, zoom, opacity| {
                if let Some(st) = st_weak.upgrade() {
                    let (cfg_saved, _, _) = st.mutate_and_save_config(|c| {
                        c.radar_rect = rel_rect;
                        c.radar_zoom = zoom;
                        c.radar_opacity = opacity;
                        c.normalize();
                    });
                    st.server.broadcast(
                        json!({
                            "type": "RADAR_UPDATED",
                            "enabled": cfg_saved.radar_enabled,
                            "radar_enabled": cfg_saved.radar_enabled,
                            "radar_rect": cfg_saved.radar_rect,
                            "radar_zoom": cfg_saved.radar_zoom,
                            "radar_opacity": cfg_saved.radar_opacity,
                        }),
                        false,
                        false,
                    );
                }
            });
        let radar_offset = self.radar_screen_offset;
        let ctrl = RadarMapController::new_with_offset(
            assets,
            cfg.radar_rect,
            cfg.radar_zoom,
            cfg.radar_opacity,
            cfg.nav_hud_capture_visible,
            Some(on_layout_saved),
            radar_offset,
        );
        self.suppress_ctx.set_radar_hwnd(ctrl.hwnd());
        if edit_placeholder.is_some() {
            ctrl.set_edit_placeholder(edit_placeholder);
            ctrl.set_edit_mode(true);
        }
        *slot = Some(ctrl);
        drop(slot);
        self.radar_active.store(true, Ordering::Release);

        // Immediately hydrate pins for Radar without routing stale LAN snapshots back through
        // `on_lan_pins_received` (which would overwrite `foreign_pins_cache` & offline marks).
        if self.pin_source_mode() == "browser_live" {
            let active_owner = self.server.active_owner_tab_id();
            let active_provider = self.server.active_provider();
            if let Some(raw_json) = self.lan_companion.latest_pins_snapshot_json()
                && let Ok(val) = serde_json::from_str::<Value>(&raw_json)
            {
                let snap_owner = val
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let snap_prov = val
                    .get("provider_id")
                    .or_else(|| val.get("provider"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "hoyolab".to_owned());
                let owner_ok = match (active_owner.as_deref(), snap_owner) {
                    (Some(cur), Some(so)) => cur == so,
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if owner_ok && snap_prov == active_provider {
                    let (rmid, mut pins) = parse_radar_pins_payload(&val);
                    if rmid > 0 {
                        pins.truncate(MAX_CACHED_WEB_PINS_PER_MAP);
                        self.reconcile_hydrated_radar_pins(&active_provider, rmid, &mut pins);
                        *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((rmid, Arc::new(pins)));
                        self.radar_pins_gen.fetch_add(1, Ordering::Release);
                    }
                }
            }
        } else if self.pin_source_mode() == "no_browser_local" {
            let last_pos = {
                let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                gs.last_pos.as_ref().and_then(|p| {
                    let mid = p.get("map_id").and_then(Value::as_i64)? as i32;
                    let lat = p.get("world_y").or_else(|| p.get("lat")).and_then(Value::as_f64)?;
                    let lng = p.get("world_x").or_else(|| p.get("lng")).and_then(Value::as_f64)?;
                    Some((mid, lat, lng))
                })
            };
            if let Some((mid, lat, lng)) = last_pos {
                let _ = self.refresh_local_pins_from_loaded_index(mid, lat, lng);
            }
        }
        let cur_mid = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_pos
            .as_ref()
            .and_then(|v| json_i64(v.get("map_id")))
            .map(|i| i as i32)
            .unwrap_or(2);
        self.hd_provider().prefetch_coarse_overview_async(cur_mid);
    }

    pub fn set_radar(self: &Arc<Self>, payload: &Value) -> CoreResult<Value> {
        let req = payload.as_object().cloned().unwrap_or_default();
        let (cfg_clone, _, _) = self.mutate_and_save_config(|cfg| {
            if let Some(v) = req.get("enabled").or_else(|| req.get("radar_enabled"))
                && !v.is_null()
            {
                cfg.radar_enabled = json_truthy(Some(v), cfg.radar_enabled);
            }
            if let Some(z) = json_f64(req.get("radar_zoom")) {
                cfg.radar_zoom = z;
            }
            if let Some(op) = json_f64(req.get("radar_opacity")) {
                cfg.radar_opacity = op;
            }
            if let Some(r) = req.get("radar_rect") {
                if r.is_null() {
                    cfg.radar_rect = None;
                } else if let Some(arr) = r.as_array()
                    && arr.len() == 4
                    && let (Some(x), Some(y), Some(w), Some(h)) = (
                        arr[0].as_f64(),
                        arr[1].as_f64(),
                        arr[2].as_f64(),
                        arr[3].as_f64(),
                    )
                {
                    cfg.radar_rect = Some([x, y, w, h]);
                }
            }
            cfg.normalize();
        });

        self.apply_radar_enabled(cfg_clone.radar_enabled);
        if cfg_clone.radar_enabled
            && let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            ctrl.set_layout_params(
                cfg_clone.radar_rect,
                cfg_clone.radar_zoom,
                cfg_clone.radar_opacity,
            );
        }

        Ok(json!({
            "enabled": cfg_clone.radar_enabled,
            "radar_enabled": cfg_clone.radar_enabled,
            "radar_rect": cfg_clone.radar_rect,
            "radar_zoom": cfg_clone.radar_zoom,
            "radar_opacity": cfg_clone.radar_opacity,
        }))
    }

    pub fn handle_radar_toggle_hotkey(self: &Arc<Self>) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let next_enabled = !self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .radar_enabled;
        let Ok(res) = self.set_radar(&json!({"enabled": next_enabled})) else {
            return;
        };
        let final_enabled = res
            .get("radar_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(next_enabled);

        let mut bcast = match res {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        bcast.insert(
            "type".to_owned(),
            Value::String("RADAR_UPDATED".to_owned()),
        );
        self.server.broadcast(Value::Object(bcast), false, false);

        let rect = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rect;
        let toast_key = if final_enabled {
            "toast.radar_shown"
        } else {
            "toast.radar_hidden"
        };
        let (sub, dur_ms) = if final_enabled
            && self.radar_waiting_for_position()
            && !self.has_known_player_position()
        {
            (t("toast.radar_no_position.body", &[]), 3500u64)
        } else {
            (self.hotkey_mgr.get_display_name("radar_toggle"), 1500u64)
        };
        self.hud_toast.show_toast(
            &t(toast_key, &[]),
            &sub,
            ToastKind::Info,
            dur_ms,
            rect,
        );
        self.refresh_tray_state();
        self.audio.play_cue(AudioCue::Nav, "info", false);
    }

    /// Reconciles cached `radar_pins` against the authoritative unmarked-pin coverage disc from
    /// `POST /nearby_pins` so pins already marked on HoYoLAB/providers disappear from the Radar
    /// immediately even when `/lan_pins` lags, is throttled/deduped, or carries stale `marked = 0`.
    pub fn reconcile_radar_pins_with_nearby(
        &self,
        map_id: i32,
        lat: f64,
        lng: f64,
        coverage_radius: f64,
        norm_pins: &[NavPin],
    ) {
        if !lat.is_finite()
            || !lng.is_finite()
            || !coverage_radius.is_finite()
            || coverage_radius <= 0.0
        {
            return;
        }
        let mut effective_radius = coverage_radius;
        if norm_pins.len() >= NEARBY_PINS_QUERY_LIMIT {
            let max_dist = norm_pins
                .iter()
                .map(|p| (p.lat - lat).hypot(p.lng - lng))
                .filter(|d| d.is_finite())
                .fold(0.0_f64, f64::max);
            if max_dist > 0.0 {
                effective_radius = effective_radius.min(max_dist);
            }
        }
        let inside_r = effective_radius * RADAR_NEARBY_COVERAGE_INSIDE_FACTOR;
        let live_ids: HashSet<String> = norm_pins.iter().map(|p| p.id.clone()).collect();
        {
            let mut cov_guard = self
                .radar_nearby_coverage
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *cov_guard = Some(RadarNearbyCoverage {
                map_id,
                lat,
                lng,
                radius: effective_radius,
                live_ids: live_ids.clone(),
                received_at: Instant::now(),
            });
        }
        if !self.radar_active.load(Ordering::Acquire) && !self.world_map.is_open() {
            return;
        }
        let mut pins_guard = self.radar_pins.lock().unwrap_or_else(|e| e.into_inner());
        let Some((cached_map_id, pins_arc)) = pins_guard.as_mut() else {
            return;
        };
        if *cached_map_id != map_id {
            return;
        }
        let needs_update = pins_arc.iter().any(|p| {
            let inside = (p.lat - lat).hypot(p.lng - lng) <= inside_r;
            if !inside {
                return false;
            }
            let is_live = live_ids.contains(&p.id);
            (!p.marked && !is_live) || (p.marked && is_live)
        });
        if needs_update {
            let mut updated = (**pins_arc).clone();
            for p in &mut updated {
                if (p.lat - lat).hypot(p.lng - lng) <= inside_r {
                    p.marked = !live_ids.contains(&p.id);
                }
            }
            *pins_arc = Arc::new(updated);
            self.radar_pins_gen.fetch_add(1, Ordering::Release);
            self.refresh_world_map_if_open();
        }
    }

    /// Synchronizes the active owner HoYoLAB Web Map tab's enabled pin filter IDs into
    /// `live_web_filters` with strict multi-tab, multi-provider, and per-map isolation.
    ///
    /// Guards:
    /// 1. Rejects payloads whose `_active_owner_tab_id` / `tab_id` disagrees with the server's
    ///    authoritative `active_owner_tab_id()` (prevents background/stale tab races).
    /// 2. Accepts ONLY `"hoyolab"` matching the server's `active_provider()` (never mixes
    ///    AppSample/Kongying category IDs into HoYoLAB label filters).
    /// 3. Scopes filter sets per `map_id` and resets the entire map table whenever ownership
    ///    changes to a different tab or provider.
    pub fn sync_live_web_filters_from_payload(
        &self,
        payload: &Value,
        allow_categories_fallback: bool,
    ) -> bool {
        let Some(obj) = payload.as_object() else {
            return false;
        };
        let active_owner = self.server.active_owner_tab_id();
        let payload_owner = obj
            .get("_active_owner_tab_id")
            .or_else(|| obj.get("tab_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(cur_owner), Some(p_owner)) = (active_owner.as_deref(), payload_owner)
            && p_owner != cur_owner
        {
            return false;
        }
        let eff_owner = payload_owner
            .map(str::to_owned)
            .or(active_owner);

        let server_provider = self.server.active_provider();
        let payload_provider = obj
            .get("_active_provider")
            .or_else(|| obj.get("provider_id"))
            .or_else(|| obj.get("provider"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| server_provider.clone());
        if payload_provider != server_provider {
            return false;
        }

        let map_id = json_i64(obj.get("map_id")).unwrap_or(0) as i32;
        if !LocalCatalogManager::is_allowed_map_id(map_id) {
            return false;
        }

        if !is_official_web_provider(&server_provider) {
            if !allow_categories_fallback {
                return false;
            }
            let has_cats = obj.get("categories").and_then(Value::as_array).is_some();
            let has_pins = obj.get("pins").and_then(Value::as_array).is_some();
            if !has_cats && !has_pins {
                return false;
            }
            let (_, parsed_pins) = parse_radar_pins_payload(payload);
            let meta = ForeignWebMapMeta::from_payload(obj, &parsed_pins);
            let filter_sig = obj
                .get("filter_sig")
                .and_then(Value::as_str)
                .unwrap_or("");
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            filter_sig.hash(&mut h);
            for c in &meta.categories {
                c.name.hash(&mut h);
                c.total_count.hash(&mut h);
            }
            meta.explicitly_empty.hash(&mut h);
            let new_hash = h.finish();

            let mut guard = self
                .live_web_filters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let same_scope = guard.as_ref().is_some_and(|st| {
                st.provider == server_provider
                    && (st.owner_tab_id == eff_owner || eff_owner.is_none())
            });
            let is_new_scope = !same_scope;
            let st = if same_scope {
                let existing = guard.as_mut().expect("checked above");
                if existing.owner_tab_id.is_none() && eff_owner.is_some() {
                    existing.owner_tab_id = eff_owner;
                }
                existing
            } else {
                *guard = Some(LiveWebFilterState {
                    owner_tab_id: eff_owner,
                    provider: server_provider.clone(),
                    filters_by_map: std::collections::HashMap::new(),
                    web_filter_hash_by_map: std::collections::HashMap::new(),
                    local_override_by_map: std::collections::HashMap::new(),
                    foreign_meta_by_map: std::collections::HashMap::new(),
                    active_area_id: None,
                    last_active_map_id: Some(map_id),
                    updated_at: Instant::now(),
                });
                guard.as_mut().expect("just inserted")
            };
            st.last_active_map_id = Some(map_id);
            st.updated_at = Instant::now();
            let web_hash_changed =
                st.web_filter_hash_by_map.get(&map_id).copied() != Some(new_hash);
            st.web_filter_hash_by_map.insert(map_id, new_hash);
            let is_first_for_map = is_new_scope || !st.foreign_meta_by_map.contains_key(&map_id);
            let mut changed = st.foreign_meta_by_map.get(&map_id) != Some(&meta);
            if !is_first_for_map && web_hash_changed && st.local_override_by_map.remove(&map_id).is_some() {
                changed = true;
            }
            let has_foreign_pins = !meta.explicitly_empty && !parsed_pins.is_empty();
            st.foreign_meta_by_map.insert(map_id, meta);
            drop(guard);
            if is_new_scope || web_hash_changed {
                self.local_filters_edited_offline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&map_id);
                if has_foreign_pins {
                    let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                    if f.explicitly_cleared_maps.remove(&map_id) {
                        let _ = f.save_atomic(&self.paths.local_filters_path());
                    }
                }
            }
            return changed;
        }

        let parsed_labels: Option<std::collections::BTreeSet<u32>> =
            if let Some(arr) = obj.get("active_label_ids").and_then(Value::as_array) {
                let set = arr
                    .iter()
                    .take(512)
                    .filter_map(|v| {
                        let n = json_i64(Some(v)).filter(|&x| x > 0)?;
                        u32::try_from(n).ok()
                    })
                    .collect();
                Some(set)
            } else if allow_categories_fallback
                && let Some(cats) = obj.get("categories").and_then(Value::as_array)
            {
                let set: std::collections::BTreeSet<u32> = cats
                    .iter()
                    .take(512)
                    .filter_map(|c| {
                        let id = json_i64(c.get("id")).filter(|&x| x > 0)?;
                        u32::try_from(id).ok()
                    })
                    .collect();
                let pins_explicitly_empty = obj
                    .get("pins")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty);
                if !set.is_empty() || pins_explicitly_empty {
                    Some(set)
                } else {
                    None
                }
            } else {
                None
            };

        let Some(labels) = parsed_labels else {
            return false;
        };

        let parsed_area_id = if map_id == 2 {
            json_i64(obj.get("active_area_id"))
                .filter(|&a| a >= 0 && a <= i64::from(u16::MAX))
                .map(|a| a as i32)
        } else {
            None
        };

        let (changed, active_web_change) = self.apply_live_web_filters(
            eff_owner,
            &server_provider,
            map_id,
            labels.clone(),
            parsed_area_id,
        );
        let is_overridden = self.is_hoyolab_live_filter_overridden(map_id);
        if let Some(aid) = parsed_area_id
            && map_id == 2
            && !is_overridden
        {
            self.wm_selected_area_id.store(aid, Ordering::Release);
        }
        if !labels.is_empty() {
            // Keep offline local_filters synced to the active HoYoLAB Web Map unless this map
            // was manually edited in App Map (until the user actively changes Web Map filters
            // or clicks [Pull from Web]).
            let persisted = {
                let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                if active_web_change
                    || (!is_overridden
                        && !f.user_edited_maps.contains(&map_id)
                        && !f.explicitly_cleared_maps.contains(&map_id))
                {
                    match f.set_web_synced_labels(map_id, labels) {
                        Ok(true) => {
                            let _ = f.save_atomic(&self.paths.local_filters_path());
                            true
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            };
            if persisted {
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .filter_gen += 1;
            }
        }
        changed
    }

    fn apply_live_web_filters(
        &self,
        owner_tab_id: Option<String>,
        provider: &str,
        map_id: i32,
        labels: std::collections::BTreeSet<u32>,
        area_id: Option<i32>,
    ) -> (bool, bool) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        labels.hash(&mut h);
        let new_hash = h.finish();
        // Read offline-edit state before locking `live_web_filters` to keep lock ordering flat.
        let has_offline_edit = is_official_web_provider(provider)
            && self
                .local_filters_edited_offline
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&map_id);
        let local_cur_opt = has_offline_edit.then(|| {
            self.local_filters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .effective_active_labels(map_id)
        });
        let mut consume_offline = false;
        let (changed, active_web_change) = {
            let mut guard = self
                .live_web_filters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let same_scope = guard.as_ref().is_some_and(|st| {
                st.provider == provider
                    && (st.owner_tab_id == owner_tab_id || owner_tab_id.is_none())
            });
            let is_new_scope = !same_scope;
            let st = if same_scope {
                let existing = guard.as_mut().expect("checked above");
                if existing.owner_tab_id.is_none() && owner_tab_id.is_some() {
                    existing.owner_tab_id = owner_tab_id;
                }
                existing
            } else {
                *guard = Some(LiveWebFilterState {
                    owner_tab_id,
                    provider: provider.to_owned(),
                    filters_by_map: std::collections::HashMap::new(),
                    web_filter_hash_by_map: std::collections::HashMap::new(),
                    local_override_by_map: std::collections::HashMap::new(),
                    foreign_meta_by_map: std::collections::HashMap::new(),
                    active_area_id: None,
                    last_active_map_id: Some(map_id),
                    updated_at: Instant::now(),
                });
                guard.as_mut().expect("just inserted")
            };
            st.last_active_map_id = Some(map_id);
            st.updated_at = Instant::now();
            let web_hash_changed = st.web_filter_hash_by_map.get(&map_id).copied() != Some(new_hash);
            st.web_filter_hash_by_map.insert(map_id, new_hash);
            let is_first_for_map = is_new_scope || !st.filters_by_map.contains_key(&map_id);
            let mut preserved_local = false;
            if is_first_for_map && is_official_web_provider(provider) && has_offline_edit {
                consume_offline = true;
                if let Some(local_cur) = local_cur_opt
                    && !local_cur.is_empty()
                    && local_cur != labels
                {
                    st.local_override_by_map.insert(map_id, local_cur);
                    preserved_local = true;
                }
            }
            if !preserved_local && !is_first_for_map && web_hash_changed {
                st.local_override_by_map.remove(&map_id);
            }
            let prev = st.filters_by_map.get(&map_id);
            let mut changed = prev != Some(&labels) || preserved_local;
            if map_id == 2
                && area_id.is_some()
                && st.active_area_id != area_id
            {
                st.active_area_id = area_id;
                changed = true;
            }
            let active_web_change =
                is_official_web_provider(provider) && !is_first_for_map && web_hash_changed;
            st.filters_by_map.insert(map_id, labels);
            (changed, active_web_change)
        };
        if consume_offline {
            self.local_filters_edited_offline
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&map_id);
        }
        (changed, active_web_change)
    }

    /// Returns whether the active HoYoLAB live filter set for `map_id` is currently overridden by
    /// an App Map edit (either made live or preserved across reconnect).
    pub fn is_hoyolab_live_filter_overridden(&self, map_id: i32) -> bool {
        let cur_prov = self.server.active_provider();
        if self.pin_source_mode() != "browser_live" || !is_official_web_provider(&cur_prov) {
            return false;
        }
        self.is_live_web_filter_overridden(map_id)
    }

    /// Returns whether ANY active live Web Map provider (`hoyolab`, `miyoushe`, `appsample`,
    /// `kongying`) is currently overridden by an explicit App Map filter edit for `map_id`.
    pub fn is_live_web_filter_overridden(&self, map_id: i32) -> bool {
        if self.pin_source_mode() != "browser_live" {
            return false;
        }
        let cur_prov = self.server.active_provider();
        let active_owner = self.server.active_owner_tab_id();
        let guard = self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(st) = guard.as_ref() else {
            return false;
        };
        if st.provider != cur_prov {
            return false;
        }
        if let Some(ref cur_owner) = active_owner
            && st.owner_tab_id.as_deref() != Some(cur_owner.as_str())
        {
            return false;
        }
        st.local_override_by_map.contains_key(&map_id)
    }

    pub fn active_foreign_web_meta(&self, map_id: i32) -> Option<ForeignWebMapMeta> {
        if self.pin_source_mode() != "browser_live" {
            return None;
        }
        let cur_prov = self.server.active_provider();
        if is_official_web_provider(&cur_prov) {
            return None;
        }
        let active_owner = self.server.active_owner_tab_id();
        let guard = self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = guard.as_ref()?;
        if st.provider != cur_prov {
            return None;
        }
        if let Some(ref cur_owner) = active_owner
            && st.owner_tab_id.as_deref() != Some(cur_owner.as_str())
        {
            return None;
        }
        st.foreign_meta_by_map.get(&map_id).cloned()
    }

    fn set_live_web_filter_override(&self, map_id: i32, labels: std::collections::BTreeSet<u32>) {
        let cur_prov = self.server.active_provider();
        if cur_prov.is_empty() {
            return;
        }
        let active_owner = self.server.active_owner_tab_id();
        let mut guard = self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let same_scope = guard.as_ref().is_some_and(|st| {
            st.provider == cur_prov
                && (active_owner.is_none() || st.owner_tab_id == active_owner)
        });
        let st = if same_scope {
            guard.as_mut().expect("checked above")
        } else {
            *guard = Some(LiveWebFilterState {
                owner_tab_id: active_owner,
                provider: cur_prov,
                filters_by_map: std::collections::HashMap::new(),
                web_filter_hash_by_map: std::collections::HashMap::new(),
                local_override_by_map: std::collections::HashMap::new(),
                foreign_meta_by_map: std::collections::HashMap::new(),
                active_area_id: None,
                last_active_map_id: Some(map_id),
                updated_at: Instant::now(),
            });
            guard.as_mut().expect("just inserted")
        };
        st.local_override_by_map.insert(map_id, labels);
        st.updated_at = Instant::now();
    }

    /// Returns the active owner HoYoLAB Web Map's synced Teyvat `area_id` (0 = All Teyvat).
    pub fn active_hoyolab_live_area_id(&self, map_id: i32) -> Option<i32> {
        let cur_prov = self.server.active_provider();
        if map_id != 2
            || self.pin_source_mode() != "browser_live"
            || !is_official_web_provider(&cur_prov)
        {
            return None;
        }
        let active_owner = self.server.active_owner_tab_id();
        let guard = self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = guard.as_ref()?;
        if st.provider != cur_prov || st.local_override_by_map.contains_key(&map_id) {
            return None;
        }
        if let Some(ref cur_owner) = active_owner
            && st.owner_tab_id.as_deref() != Some(cur_owner.as_str())
        {
            return None;
        }
        st.active_area_id
    }

    /// Returns the active owner HoYoLAB Web Map's synced filter set for `map_id` (preferring any
    /// App Map local override until the Web Map itself changes its own filter selection).
    pub fn active_hoyolab_live_filters(
        &self,
        map_id: i32,
    ) -> Option<std::collections::BTreeSet<u32>> {
        if self.pin_source_mode() != "browser_live" {
            return None;
        }
        let cur_prov = self.server.active_provider();
        if !is_official_web_provider(&cur_prov) {
            return None;
        }
        let active_owner = self.server.active_owner_tab_id();
        let guard = self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = guard.as_ref()?;
        if st.provider != cur_prov {
            return None;
        }
        if let Some(ref cur_owner) = active_owner
            && st.owner_tab_id.as_deref() != Some(cur_owner.as_str())
        {
            return None;
        }
        if let Some(ov) = st.local_override_by_map.get(&map_id) {
            return Some(ov.clone());
        }
        st.filters_by_map.get(&map_id).cloned()
    }

    pub fn clear_live_web_filters(&self) {
        *self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Clears stale tab-scoped live filters & radar pins whenever multi-tab ownership shifts to
    /// a different browser tab or when the active owner tab closes, preventing cross-tab leaks.
    pub fn on_active_owner_changed(&self, owner_tab_id: Option<&str>, provider_id: &str) {
        let should_clear = {
            let guard = self
                .live_web_filters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.as_ref().is_some_and(|st| {
                st.owner_tab_id.as_deref() != owner_tab_id || st.provider != provider_id
            })
        };
        if should_clear {
            self.clear_live_web_filters();
        }
        if should_clear || owner_tab_id.is_none() {
            self.lan_companion.clear_pins_snapshot();
        }
        // Drop previous tab's cached radar pins so switching between two map tabs never renders
        // stale pins from the inactive tab while the newly active tab pushes its snapshot.
        let cleared_pins = {
            let mut rp = self.radar_pins.lock().unwrap_or_else(|e| e.into_inner());
            rp.take().is_some()
        };
        if cleared_pins {
            self.radar_pins_gen.fetch_add(1, Ordering::Release);
        }
        if should_clear || cleared_pins {
            self.refresh_world_map_if_open();
        }
        if owner_tab_id.is_none() && !self.server.has_active_map_client(10.0) {
            self.stop_guide_video(true, !self.nav_hud.is_guide_open());
            if self.pin_source_mode() == "browser_disconnected" {
                self.nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_pins(Vec::new(), true, None);
            } else {
                let last_pos = {
                    let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                    gs.last_pos.as_ref().and_then(|p| {
                        let mid = p.get("map_id").and_then(Value::as_i64)? as i32;
                        let lat = p
                            .get("world_y")
                            .or_else(|| p.get("lat"))
                            .and_then(Value::as_f64)?;
                        let lng = p
                            .get("world_x")
                            .or_else(|| p.get("lng"))
                            .and_then(Value::as_f64)?;
                        Some((mid, lat, lng))
                    })
                };
                if let Some((mid, lat, lng)) = last_pos {
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                    let _ = self.refresh_local_pins_from_loaded_index(mid, lat, lng);
                }
            }
            self.refresh_world_map_if_open();
        }
    }

    fn persist_foreign_pins_cache(&self) {
        let path = self.paths.cache_dir.join(FOREIGN_PINS_CACHE_FILENAME);
        let Some(bytes) = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .serialize_bounded()
        else {
            return;
        };
        if cfg!(test) || gh_win32::virtual_desktop::active().is_some() {
            let _ = create_dir_all_no_reparse(&self.paths.cache_dir);
            let _ = gh_core::atomic_io::write_bytes_atomic(&path, &bytes);
            return;
        }
        let handle = {
            let mut g = self
                .foreign_pins_writer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let writer = g.get_or_insert_with(|| {
                SyncJournalAsyncWriter::new_with_options(path, "gh-web-pins-save", false)
            });
            writer.handle()
        };
        handle.schedule(bytes);
    }

    pub fn flush_foreign_pins_cache_sync(&self) {
        let path = self.paths.cache_dir.join(FOREIGN_PINS_CACHE_FILENAME);
        let Some(bytes) = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .serialize_bounded()
        else {
            return;
        };
        let existing = self
            .foreign_pins_writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(SyncJournalAsyncWriter::handle);
        if let Some(handle) = existing {
            let _ = handle.flush_bytes_sync(bytes);
            return;
        }
        let _ = create_dir_all_no_reparse(&self.paths.cache_dir);
        let _ = gh_core::atomic_io::write_bytes_atomic(&path, &bytes);
    }

    fn build_lan_pins_snapshot_json(map_id: i32, radar_vec: &[RadarPin]) -> Value {
        let mut names: Vec<String> = Vec::new();
        let mut name_idx: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut icon_urls: Vec<String> = Vec::new();
        let mut icon_idx: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        let mut cat_map: std::collections::HashMap<i32, (String, usize, Option<String>)> =
            std::collections::HashMap::new();
        let mut lan_rows: Vec<Value> = Vec::with_capacity(radar_vec.len());
        for rp in radar_vec {
            let n_idx = if let Some(&idx) = name_idx.get(&rp.category) {
                idx
            } else {
                let idx = names.len();
                names.push(rp.category.clone());
                name_idx.insert(rp.category.clone(), idx);
                idx
            };
            let i_idx: i64 = match rp
                .icon_url
                .as_deref()
                .filter(|u| u.starts_with("https://"))
            {
                Some(url) => {
                    if let Some(&idx) = icon_idx.get(url) {
                        idx
                    } else {
                        let idx = icon_urls.len() as i64;
                        icon_urls.push(url.to_owned());
                        icon_idx.insert(url.to_owned(), idx);
                        idx
                    }
                }
                None => -1,
            };
            let entry = cat_map.entry(rp.label_id).or_insert_with(|| {
                let cname = if rp.category.is_empty() {
                    rp.label_id.to_string()
                } else {
                    rp.category.clone()
                };
                (cname, 0, None)
            });
            entry.1 += 1;
            if entry.2.is_none()
                && let Some(ref url) = rp.icon_url
                && url.starts_with("https://")
            {
                entry.2 = Some(url.clone());
            }
            let floor_val = match rp.floor_id.as_deref() {
                Some(f) if !f.is_empty() => Value::String(f.to_owned()),
                _ => Value::Null,
            };
            lan_rows.push(json!([
                rp.id,
                rp.lat,
                rp.lng,
                rp.label_id,
                floor_val,
                i32::from(rp.marked),
                n_idx,
                i32::from(rp.is_underground),
                rp.icon_sign,
                rp.z_level,
                i_idx,
            ]));
        }
        let mut cats_vec: Vec<(i32, String, usize, Option<String>)> = cat_map
            .into_iter()
            .map(|(id, (name, count, icon_url))| (id, name, count, icon_url))
            .collect();
        cats_vec.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let categories: Vec<Value> = cats_vec
            .into_iter()
            .map(|(id, name, count, icon_url)| {
                let mut obj = Map::new();
                obj.insert("id".to_owned(), json!(id));
                obj.insert("name".to_owned(), json!(name));
                obj.insert("count".to_owned(), json!(count));
                if let Some(u) = icon_url {
                    obj.insert("icon_url".to_owned(), json!(u));
                }
                Value::Object(obj)
            })
            .collect();
        json!({
            "map_id": map_id,
            "names": names,
            "icon_urls": icon_urls,
            "categories": categories,
            "pins": lan_rows,
        })
    }

    fn apply_journal_marks_to_cached_pins(&self, prov: &str, map_id: i32, pins: &mut [RadarPin]) {
        let (has_baseline, marked_set, pending_ov) = {
            let mut j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
            let acct = j.account_for_provider(prov);
            let has_match = acct.provider.as_str() == prov;
            let has_base = has_match && j.has_baseline_for(&acct, map_id);
            let (m_str, _) = j.effective_marked_arcs(&acct, map_id);
            let pend = j.pending_pin_overrides(&acct, map_id);
            (has_base, m_str, pend)
        };
        for p in pins.iter_mut() {
            if has_baseline {
                p.marked = marked_set.contains(&p.id);
            } else if let Some(&ov) = pending_ov.get(&p.id) {
                p.marked = ov;
            } else if marked_set.contains(&p.id) {
                p.marked = true;
            }
        }
    }

    fn reconcile_hydrated_radar_pins(&self, provider: &str, map_id: i32, pins: &mut [RadarPin]) {
        {
            let cov_guard = self
                .radar_nearby_coverage
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref cov) = *cov_guard
                && cov.map_id == map_id
                && cov.received_at.elapsed() <= RADAR_NEARBY_COVERAGE_TTL
            {
                let inside_r = cov.radius * RADAR_NEARBY_COVERAGE_INSIDE_FACTOR;
                for p in pins.iter_mut() {
                    if !p.marked
                        && (p.lat - cov.lat).hypot(p.lng - cov.lng) <= inside_r
                        && !cov.live_ids.contains(&p.id)
                    {
                        p.marked = true;
                    }
                }
            }
        }
        let nav_collected = {
            let nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nav.collected_ids.clone()
        };
        let pending_ov = {
            let j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
            let acct = j.account_for_provider(provider);
            j.pending_pin_overrides(&acct, map_id)
        };
        for p in pins.iter_mut() {
            if let Some(&ov) = pending_ov.get(&p.id) {
                p.marked = ov;
            } else if nav_collected.contains(&p.id) {
                p.marked = true;
            }
        }
    }

    fn resolve_offline_foreign_provider(&self, map_id: i32) -> Option<String> {
        if self.pin_source_mode() != "no_browser_local" {
            return None;
        }
        if self
            .local_filters_edited_offline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&map_id)
        {
            return None;
        }
        if self
            .local_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .explicitly_cleared_maps
            .contains(&map_id)
        {
            return None;
        }
        let sync_provider = self
            .sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_account()
            .provider
            .as_str()
            .to_owned();
        let cache = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let last = cache.last_provider.as_str();
        if !last.is_empty()
            && !is_official_web_provider(last)
            && cache.pins_for_provider_map(last, map_id).is_some()
        {
            return Some(last.to_owned());
        }
        if !is_official_web_provider(&sync_provider)
            && sync_provider != "offline"
            && cache.pins_for_provider_map(&sync_provider, map_id).is_some()
        {
            return Some(sync_provider);
        }
        None
    }

    fn cached_web_pins_with_marks(
        &self,
        map_id: i32,
        allow_official: bool,
    ) -> Option<(String, Vec<RadarPin>)> {
        let preferred_provider = {
            let j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
            j.active_account().provider.as_str().to_owned()
        };
        let (prov, mut pins) = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pins_for_map(map_id, Some(&preferred_provider), allow_official)?;
        self.apply_journal_marks_to_cached_pins(&prov, map_id, &mut pins);
        Some((prov, pins))
    }

    fn cached_web_pins_for_provider_with_marks(
        &self,
        provider: &str,
        map_id: i32,
    ) -> Option<(Vec<RadarPin>, Option<ForeignWebMapMeta>)> {
        let (mut pins, meta) = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pins_for_provider_map(provider, map_id)?;
        let before_marked: Vec<(String, bool)> = pins
            .iter()
            .map(|p| (p.category.trim().to_owned(), p.marked))
            .collect();
        self.apply_journal_marks_to_cached_pins(provider, map_id, &mut pins);
        let adjusted_meta = meta.map(|mut m| {
            let mut total_delta: i64 = 0;
            let mut cat_deltas: std::collections::HashMap<&str, i64> =
                std::collections::HashMap::new();
            for ((cat, was), p) in before_marked.iter().zip(pins.iter()) {
                if *was != p.marked {
                    let d = if p.marked { 1i64 } else { -1i64 };
                    total_delta += d;
                    if !cat.is_empty() {
                        *cat_deltas.entry(cat.as_str()).or_insert(0) += d;
                    }
                }
            }
            if total_delta != 0 {
                m.marked_visible = (i64::from(m.marked_visible) + total_delta)
                    .clamp(0, i64::from(m.total_visible)) as u32;
                for c in &mut m.categories {
                    if let Some(&cd) = cat_deltas.get(c.name.as_str()) {
                        c.collected_count = (i64::from(c.collected_count) + cd)
                            .clamp(0, i64::from(c.total_count)) as u32;
                    }
                }
            }
            m
        });
        Some((pins, adjusted_meta))
    }

    pub fn on_lan_pins_received(&self, payload: &Value) {
        let active_owner = self.server.active_owner_tab_id();
        let payload_owner = payload
            .get("_active_owner_tab_id")
            .or_else(|| payload.get("tab_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(cur_owner), Some(p_owner)) = (active_owner.as_deref(), payload_owner)
            && p_owner != cur_owner
        {
            return;
        }
        let server_provider = self.server.active_provider();
        let payload_provider = payload
            .get("_active_provider")
            .or_else(|| payload.get("provider_id"))
            .or_else(|| payload.get("provider"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| server_provider.clone());
        if active_owner.is_some() && payload_provider != server_provider {
            return;
        }
        // Always capture the active Web Map tab's enabled filters / foreign metadata even when
        // Radar and World Map are closed, so opening World Map immediately mirrors Web Map!
        let live_filters_changed = self.sync_live_web_filters_from_payload(payload, true);
        let is_foreign_provider = !is_official_web_provider(&payload_provider);
        let radar_on = self.radar_active.load(Ordering::Acquire);
        let keep_pin_cache = radar_on || self.world_map.is_open();
        let has_collected = {
            let nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            !nav.collected_ids.is_empty()
        };
        let has_pins_array = payload
            .get("pins")
            .and_then(Value::as_array)
            .is_some();
        if !keep_pin_cache && !has_collected && !is_foreign_provider && !has_pins_array {
            return;
        }
        let (map_id, mut pins) = parse_radar_pins_payload(payload);
        if map_id <= 0 {
            if live_filters_changed {
                self.refresh_world_map_if_open();
            }
            return;
        }
        pins.truncate(MAX_CACHED_WEB_PINS_PER_MAP);
        {
            let cov_guard = self
                .radar_nearby_coverage
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref cov) = *cov_guard
                && cov.map_id == map_id
                && cov.received_at.elapsed() <= RADAR_NEARBY_COVERAGE_TTL
            {
                let inside_r = cov.radius * RADAR_NEARBY_COVERAGE_INSIDE_FACTOR;
                for p in &mut pins {
                    if !p.marked
                        && (p.lat - cov.lat).hypot(p.lng - cov.lng) <= inside_r
                        && !cov.live_ids.contains(&p.id)
                    {
                        p.marked = true;
                    }
                }
            }
        }
        let foreign_meta = is_foreign_provider
            .then(|| payload.as_object().map(|obj| ForeignWebMapMeta::from_payload(obj, &pins)))
            .flatten();
        let persisted_cache_changed = {
            let mut cache = self
                .foreign_pins_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.update_provider_map_with_meta(&payload_provider, map_id, pins.clone(), foreign_meta)
        };
        if persisted_cache_changed {
            self.foreign_pins_cache_gen.fetch_add(1, Ordering::Release);
            self.local_pin_feed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .filter_gen += 1;
            self.persist_foreign_pins_cache();
        }
        let any_unmarked = {
            let mut nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nav.reconcile_web_pin_states(pins.iter().map(|p| (p.id.as_str(), p.marked)))
        };
        let mut refresh_wm = live_filters_changed;
        if keep_pin_cache {
            *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((map_id, Arc::new(pins)));
            self.radar_pins_gen.fetch_add(1, Ordering::Release);
            refresh_wm = true;
        }
        if any_unmarked {
            self.persist_active_route_state();
            if !self.sync_active_route_progress_update() {
                self.push_lan_snapshot(true);
                self.broadcast_active_target_state(false);
            }
            refresh_wm = true;
        }
        if refresh_wm {
            self.refresh_world_map_if_open();
        }
    }

    fn current_epoch_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn pin_source_mode(&self) -> &'static str {
        if self.server.has_active_map_client(10.0) {
            "browser_live"
        } else if self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .no_browser_fallback_enabled
        {
            "no_browser_local"
        } else {
            "browser_disconnected"
        }
    }

    pub fn local_pin_store_diag_json(&self) -> Value {
        let mut cat = self.local_catalog.diagnostics_summary();
        let active_counts = self
            .local_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_counts_summary();
        if let Some(m) = cat.as_object_mut() {
            m.insert("mode".to_owned(), Value::String(self.pin_source_mode().to_owned()));
            m.insert("active_filters_by_map".to_owned(), json!(active_counts));
        }
        cat
    }

    pub fn sync_journal_diag_json(&self) -> Value {
        let now_ms = Self::current_epoch_ms();
        self.sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .diagnostics_summary(now_ms)
    }

    pub fn local_sync_status_json(&self) -> Value {
        let now_ms = Self::current_epoch_ms();
        let journal = self
            .sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .diagnostics_summary(now_ms);
        let active_counts = self
            .local_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_counts_summary();
        json!({
            "mode": self.pin_source_mode(),
            "active_provider": journal["active_provider"],
            "account_hash_present": journal["account_hash_present"],
            "pending_ops": journal["pending_ops"],
            "conflicts": journal["conflicts"],
            "flush_policy": journal["flush_policy"],
            "active_filters_by_map": active_counts,
            "catalog": self.local_catalog.diagnostics_summary(),
        })
    }

    pub fn is_locally_managed_pin(&self, pin: &NavPin) -> bool {
        if self
            .sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .knows_pin(pin.map_id, &pin.id)
        {
            return true;
        }
        if self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .find_pin(pin.map_id, &pin.id)
            .is_some()
        {
            return true;
        }
        pin.id.parse::<u64>().ok().is_some_and(|pid| {
            self.local_catalog
                .get_loaded_index(pin.map_id)
                .is_some_and(|idx| idx.get_by_id(pid).is_some())
        })
    }

    fn update_live_foreign_meta_mark(&self, map_id: i32, cat_name: &str, marked: bool) {
        if let Some(ref mut st) = *self
            .live_web_filters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            && !is_official_web_provider(&st.provider)
            && let Some(meta) = st.foreign_meta_by_map.get_mut(&map_id)
        {
            if marked {
                meta.marked_visible =
                    meta.marked_visible.saturating_add(1).min(meta.total_visible);
            } else {
                meta.marked_visible = meta.marked_visible.saturating_sub(1);
            }
            if !cat_name.is_empty()
                && let Some(cat) = meta.categories.iter_mut().find(|c| c.name == cat_name)
            {
                if marked {
                    cat.collected_count =
                        cat.collected_count.saturating_add(1).min(cat.total_count);
                } else {
                    cat.collected_count = cat.collected_count.saturating_sub(1);
                }
            }
        }
    }

    fn set_radar_pin_marked(&self, map_id: i32, pin_id: &str, marked: bool) -> Option<String> {
        if !self.radar_active.load(Ordering::Acquire) && !self.world_map.is_open() {
            return None;
        }
        let mut pins_guard = self.radar_pins.lock().unwrap_or_else(|e| e.into_inner());
        let (cached_map_id, pins_arc) = pins_guard.as_mut()?;
        if *cached_map_id != map_id {
            return None;
        }
        let mut flipped_cat: Option<String> = None;
        if let Some(pos) = pins_arc.iter().position(|p| p.id == pin_id && p.marked != marked) {
            let mut updated = (**pins_arc).clone();
            updated[pos].marked = marked;
            flipped_cat = Some(updated[pos].category.trim().to_owned());
            *pins_arc = Arc::new(updated);
            self.radar_pins_gen.fetch_add(1, Ordering::Release);
        }
        flipped_cat
    }

    fn persist_sync_journal_bytes_sync(&self, encoded: Vec<u8>) -> CoreResult<()> {
        if gh_win32::virtual_desktop::active().is_some() || cfg!(test) {
            let existing = self
                .sync_journal_writer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(SyncJournalAsyncWriter::handle);
            if let Some(handle) = existing {
                return handle.flush_bytes_sync(encoded);
            }
            return SyncJournalStore::write_serialized_atomic(
                &self.paths.sync_journal_path(),
                &encoded,
                true,
            );
        }
        let handle = {
            let mut g = self
                .sync_journal_writer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let writer = g.get_or_insert_with(|| {
                SyncJournalAsyncWriter::new(self.paths.sync_journal_path())
            });
            writer.handle()
        };
        handle.flush_bytes_sync(encoded)
    }

    pub fn flush_sync_journal_sync(&self) {
        let encoded_opt = self
            .sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .serialize_disk_bytes()
            .ok();
        let Some(encoded) = encoded_opt else {
            return;
        };
        let existing = self
            .sync_journal_writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(SyncJournalAsyncWriter::handle);
        if let Some(handle) = existing {
            let _ = handle.flush_bytes_sync(encoded);
            return;
        }
        let _ = SyncJournalStore::write_serialized_atomic(
            &self.paths.sync_journal_path(),
            &encoded,
            true,
        );
    }

    fn schedule_sync_journal_persist(&self) {
        let Ok(encoded) = self
            .sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .serialize_disk_bytes()
        else {
            return;
        };
        if gh_win32::virtual_desktop::active().is_some() || cfg!(test) {
            let _ = SyncJournalStore::write_serialized_atomic(
                &self.paths.sync_journal_path(),
                &encoded,
                true,
            );
            return;
        }
        let handle = {
            let mut g = self
                .sync_journal_writer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let writer = g.get_or_insert_with(|| {
                SyncJournalAsyncWriter::new(self.paths.sync_journal_path())
            });
            writer.handle()
        };
        handle.schedule(encoded);
    }

    pub(crate) fn mirror_live_pin_mark(&self, map_id: i32, pin_id: &str, marked: bool) {
        self.sync_journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply_live_baseline_override(map_id, pin_id, marked);
        let active_prov = self.server.active_provider();
        let cache_cat = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_pin_marked_for_provider(Some(&active_prov), map_id, pin_id, marked);
        if cache_cat.is_some() {
            self.foreign_pins_cache_gen.fetch_add(1, Ordering::Release);
            self.persist_foreign_pins_cache();
        }
        self.local_pin_feed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .journal_gen += 1;
        let radar_cat = self.set_radar_pin_marked(map_id, pin_id, marked);
        if let Some(cat_name) = cache_cat.or(radar_cat) {
            self.update_live_foreign_meta_mark(map_id, &cat_name, marked);
        }
        self.schedule_sync_journal_persist();
    }

    pub fn record_local_journal_op(&self, map_id: i32, pin_id: &str, action: PinOpAction) {
        if map_id <= 0 || validate_pin_id(pin_id).is_err() {
            return;
        }
        let now_ms = Self::current_epoch_ms();
        let (recorded, prov_hint) = {
            let mut journal = self
                .sync_journal
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let target_acct = journal.account_for_pin_id(pin_id);
            let hint = (target_acct.provider != SyncProvider::Offline)
                .then(|| target_acct.provider.as_str().to_owned());
            let ok = journal
                .record_local_op_for_account(&target_acct, map_id, pin_id, action, now_ms)
                .is_ok();
            (ok, hint)
        };
        let marked = action == PinOpAction::Mark;
        let cache_cat = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_pin_marked_for_provider(prov_hint.as_deref(), map_id, pin_id, marked);
        if cache_cat.is_some() {
            self.foreign_pins_cache_gen.fetch_add(1, Ordering::Release);
            self.persist_foreign_pins_cache();
        }
        if recorded {
            self.schedule_sync_journal_persist();
            self.local_pin_feed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .journal_gen += 1;
            let radar_cat = self.set_radar_pin_marked(map_id, pin_id, marked);
            if let Some(cat_name) = cache_cat.or(radar_cat) {
                self.update_live_foreign_meta_mark(map_id, &cat_name, marked);
            }
            self.refresh_world_map_if_open();
            let kind = match action {
                PinOpAction::Mark => "queued_mark",
                PinOpAction::Unmark => "queued_unmark",
            };
            self.record_diag_event("sync_journal", kind);
        }
    }

    /// Feeds nearby pins from the pure-Rust `CompactPinIndex` into `NavController` (and Radar/LAN
    /// when active) strictly when `pin_source_mode() == "no_browser_local"`. Early-exits on
    /// stationary unchanged frames so idle tracking cost is near zero.
    pub fn refresh_local_pins_if_needed(self: &Arc<Self>, map_id: i32, lat: f64, lng: f64) {
        self.ensure_default_catalog_listener();
        if !self.refresh_local_pins_from_loaded_index(map_id, lat, lng)
            && lat.is_finite()
            && lng.is_finite()
            && LocalCatalogManager::is_allowed_map_id(map_id)
            && self.pin_source_mode() == "no_browser_local"
        {
            self.local_catalog.ensure_map_loading_async(map_id, None);
        }
    }

    /// `&self` variant used by `apply_map_m_anchor_at` / `apply_manual_anchor`.
    /// Returns `false` if the catalog index for `map_id` is not loaded yet.
    fn refresh_local_pins_from_loaded_index(&self, map_id: i32, lat: f64, lng: f64) -> bool {
        if !lat.is_finite()
            || !lng.is_finite()
            || !LocalCatalogManager::is_allowed_map_id(map_id)
            || self.pin_source_mode() != "no_browser_local"
        {
            return true;
        }
        let radar_on = self.radar_active.load(Ordering::Acquire);
        let lan_connected = self.lan_companion.connected_client_count() > 0;
        let want_wide = radar_on || lan_connected;
        let (filter_gen, journal_gen, skip, filter_changed) = {
            let feed = self
                .local_pin_feed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let changed_meta = feed.last_map_id != map_id
                || feed.last_filter_gen != feed.filter_gen
                || feed.last_journal_gen != feed.journal_gen
                || feed.last_radar_on != want_wide;
            let moved = (lat - feed.last_lat).hypot(lng - feed.last_lng) >= 15.0;
            let filt_changed = feed.last_map_id != map_id || feed.last_filter_gen != feed.filter_gen;
            (feed.filter_gen, feed.journal_gen, !changed_meta && !moved, filt_changed)
        };
        if skip {
            return true;
        }

        let (active_labels, show_marked_on_radar, explicitly_cleared) = {
            let filters = self
                .local_filters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (
                filters.effective_active_labels(map_id),
                filters.show_marked_on_radar,
                filters.explicitly_cleared_maps.contains(&map_id),
            )
        };
        let offline_edited_map = self
            .local_filters_edited_offline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&map_id);
        let search_radius = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .chest_search_radius
            .max(250.0);

        // Share offline foreign-provider resolution with World Map so Mini-HUD, Radar, and LAN
        // always guide the exact same AppSample/Kongying pins as World Map in `no_browser_local`.
        if let Some(fprov) = self.resolve_offline_foreign_provider(map_id)
            && let Some((cached_pins, _)) =
                self.cached_web_pins_for_provider_with_marks(&fprov, map_id)
        {
            let mut nav_pins: Vec<NavPin> = Vec::new();
            for p in &cached_pins {
                if p.marked {
                    continue;
                }
                if (p.lat - lat).hypot(p.lng - lng) <= search_radius {
                    nav_pins.push(NavPin {
                        id: p.id.clone(),
                        map_id,
                        lat: p.lat,
                        lng: p.lng,
                        name: if p.category.is_empty() {
                            format!("#{}", p.id)
                        } else {
                            p.category.clone()
                        },
                        category: p.category.clone(),
                        label_id: Some(i64::from(p.label_id)),
                        floor_id: p.floor_id.clone(),
                        is_underground: p.is_underground,
                        icon_url: p.icon_url.clone(),
                        ..Default::default()
                    });
                    if nav_pins.len() >= 400 {
                        break;
                    }
                }
            }
            let had_pins = !nav_pins.is_empty() || !cached_pins.is_empty();
            {
                let mut nav = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                nav.set_pins(nav_pins, filter_changed, None);
            }
            if want_wide {
                let wide: Vec<RadarPin> = cached_pins
                    .into_iter()
                    .filter(|p| show_marked_on_radar || !p.marked)
                    .take(1_500)
                    .collect();
                if lan_connected {
                    self.lan_companion
                        .update_pins_snapshot(Self::build_lan_pins_snapshot_json(map_id, &wide));
                }
                if radar_on {
                    *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((map_id, Arc::new(wide)));
                    self.radar_pins_gen.fetch_add(1, Ordering::Release);
                }
            }
            let mut feed = self
                .local_pin_feed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            feed.last_map_id = map_id;
            feed.last_lat = lat;
            feed.last_lng = lng;
            feed.last_filter_gen = filter_gen;
            feed.last_journal_gen = journal_gen;
            feed.last_radar_on = want_wide;
            feed.last_had_pins = had_pins;
            return true;
        }

        if active_labels.is_empty() {
            if !explicitly_cleared
                && !offline_edited_map
                && let Some((_prov, cached_pins)) = self.cached_web_pins_with_marks(map_id, true)
            {
                let mut nav_pins: Vec<NavPin> = Vec::new();
                for p in &cached_pins {
                    if p.marked {
                        continue;
                    }
                    if (p.lat - lat).hypot(p.lng - lng) <= search_radius {
                        nav_pins.push(NavPin {
                            id: p.id.clone(),
                            map_id,
                            lat: p.lat,
                            lng: p.lng,
                            name: if p.category.is_empty() {
                                format!("#{}", p.id)
                            } else {
                                p.category.clone()
                            },
                            category: p.category.clone(),
                            label_id: Some(i64::from(p.label_id)),
                            floor_id: p.floor_id.clone(),
                            is_underground: p.is_underground,
                            icon_url: p.icon_url.clone(),
                            ..Default::default()
                        });
                        if nav_pins.len() >= 400 {
                            break;
                        }
                    }
                }
                let had_pins = !nav_pins.is_empty() || !cached_pins.is_empty();
                {
                    let mut nav = self
                        .nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    nav.set_pins(nav_pins, filter_changed, None);
                }
                if want_wide {
                    let wide: Vec<RadarPin> = cached_pins
                        .into_iter()
                        .filter(|p| show_marked_on_radar || !p.marked)
                        .take(1_500)
                        .collect();
                    if lan_connected {
                        self.lan_companion
                            .update_pins_snapshot(Self::build_lan_pins_snapshot_json(map_id, &wide));
                    }
                    if radar_on {
                        *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((map_id, Arc::new(wide)));
                        self.radar_pins_gen.fetch_add(1, Ordering::Release);
                    }
                }
                let mut feed = self
                    .local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                feed.last_map_id = map_id;
                feed.last_lat = lat;
                feed.last_lng = lng;
                feed.last_filter_gen = filter_gen;
                feed.last_journal_gen = journal_gen;
                feed.last_radar_on = want_wide;
                feed.last_had_pins = had_pins;
                return true;
            }
            let mut feed = self
                .local_pin_feed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let had = feed.last_had_pins;
            feed.last_map_id = map_id;
            feed.last_lat = lat;
            feed.last_lng = lng;
            feed.last_filter_gen = filter_gen;
            feed.last_journal_gen = journal_gen;
            feed.last_radar_on = want_wide;
            feed.last_had_pins = false;
            drop(feed);
            if had {
                self.nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_pins(Vec::new(), true, None);
                if radar_on {
                    *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((map_id, Arc::new(Vec::new())));
                    self.radar_pins_gen.fetch_add(1, Ordering::Release);
                }
                if lan_connected {
                    self.lan_companion.update_pins_snapshot(json!({
                        "map_id": map_id,
                        "names": [],
                        "icon_urls": [],
                        "categories": [],
                        "pins": [],
                    }));
                }
            }
            return true;
        }

        let Some(index) = self.local_catalog.get_loaded_index(map_id) else {
            // While `LocalCatalog` is still downloading on a cold offline launch, immediately serve
            // any cached official/foreign web snapshot unless the user explicitly cleared/edited.
            if !explicitly_cleared
                && !offline_edited_map
                && let Some((_prov, cached_pins)) = self.cached_web_pins_with_marks(map_id, true)
            {
                let nav_pins: Vec<NavPin> = cached_pins
                    .iter()
                    .filter(|p| !p.marked && (p.lat - lat).hypot(p.lng - lng) <= search_radius)
                    .take(400)
                    .map(|p| NavPin {
                        id: p.id.clone(),
                        map_id,
                        lat: p.lat,
                        lng: p.lng,
                        name: if p.category.is_empty() {
                            format!("#{}", p.id)
                        } else {
                            p.category.clone()
                        },
                        category: p.category.clone(),
                        label_id: Some(i64::from(p.label_id)),
                        floor_id: p.floor_id.clone(),
                        is_underground: p.is_underground,
                        icon_url: p.icon_url.clone(),
                        ..Default::default()
                    })
                    .collect();
                self.nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_pins(nav_pins, filter_changed, None);
            }
            return false;
        };

        let lang = get_language();
        let tree = self.local_catalog.get_loaded_tree(map_id);

        let marked_u64 = {
            let mut journal = self
                .sync_journal
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let acct = journal.official_account();
            let (_, marked_u64) = journal.effective_marked_arcs(&acct, map_id);
            drop(journal);
            marked_u64
        };
        let nav_hits = index.query_radius(
            lat,
            lng,
            search_radius,
            &active_labels,
            false,
            |id| marked_u64.contains(&id),
            400,
        );
        let radar_hits_with_mark = if want_wide {
            let raw = index.query_radius(
                lat,
                lng,
                900.0,
                &active_labels,
                true,
                |_| false,
                1_500,
            );
            let mut out = Vec::with_capacity(raw.len());
            for p in raw {
                let marked = marked_u64.contains(&p.id);
                if marked && !show_marked_on_radar {
                    continue;
                }
                out.push((p, marked));
            }
            Some(out)
        } else {
            None
        };

        let mut nav_pins = Vec::with_capacity(nav_hits.len());
        for p in &nav_hits {
            let pid_str = p.id.to_string();
            let lid_i32 = p.label_id as i32;
            let cat_name = self
                .label_catalog
                .get_label(map_id, Some(lid_i32), Some(&lang))
                .or_else(|| tree.as_ref().and_then(|t| t.lookup_name(p.label_id).map(str::to_owned)))
                .unwrap_or_else(|| format!("Pin {pid_str}"));
            let icon_url = self
                .label_catalog
                .get_icon_url(map_id, lid_i32)
                .or_else(|| {
                    tree.as_ref()
                        .and_then(|t| t.lookup_icon_url(p.label_id).map(str::to_owned))
                });
            let floor_id_opt = (p.floor_id > 0).then_some(p.floor_id as i32);
            let floor_id_str = floor_id_opt.map(|f| f.to_string());
            let floor_name_short = floor_id_opt
                .map(|_| {
                    self.localize_floor(
                        map_id,
                        floor_id_opt,
                        "",
                        None,
                        p.is_underground(),
                        &lang,
                    )
                    .short
                })
                .unwrap_or_default();
            let mut pin = NavPin {
                id: pid_str.clone(),
                map_id,
                lat: f64::from(p.lat),
                lng: f64::from(p.lng),
                name: cat_name.clone(),
                category: cat_name,
                label_id: Some(i64::from(p.label_id)),
                floor_id: floor_id_str,
                floor_name: (!floor_name_short.is_empty()).then_some(floor_name_short),
                is_underground: p.is_underground(),
                icon_url,
                ..Default::default()
            };
            if let Some(cached) = self.guide_fetcher.get_cached(&pid_str, None) {
                merge_guide_into_pin(&mut pin, &cached);
            }
            nav_pins.push(pin);
        }

        let had_pins = !nav_pins.is_empty();
        {
            let mut nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nav.set_pins(nav_pins, filter_changed, Some((lat, lng, search_radius)));
        }

        if let Some(wide_pins) = radar_hits_with_mark {
            let mut radar_vec = Vec::with_capacity(wide_pins.len());
            for (p, marked) in wide_pins {
                let lid_i32 = p.label_id as i32;
                let cat_name = self
                    .label_catalog
                    .get_label(map_id, Some(lid_i32), Some(&lang))
                    .or_else(|| tree.as_ref().and_then(|t| t.lookup_name(p.label_id).map(str::to_owned)))
                    .unwrap_or_default();
                let icon_url = self
                    .label_catalog
                    .get_icon_url(map_id, lid_i32)
                    .or_else(|| {
                        tree.as_ref()
                            .and_then(|t| t.lookup_icon_url(p.label_id).map(str::to_owned))
                    });
                radar_vec.push(RadarPin {
                    id: p.id.to_string(),
                    lat: f64::from(p.lat),
                    lng: f64::from(p.lng),
                    label_id: lid_i32,
                    icon_url,
                    floor_id: (p.floor_id > 0).then(|| p.floor_id.to_string()),
                    marked,
                    is_underground: p.is_underground(),
                    icon_sign: i32::from(p.icon_sign()),
                    z_level: i32::from(p.z_level()),
                    category: cat_name,
                });
            }
            if lan_connected {
                self.lan_companion
                    .update_pins_snapshot(Self::build_lan_pins_snapshot_json(map_id, &radar_vec));
            }
            if radar_on {
                *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((map_id, Arc::new(radar_vec)));
                self.radar_pins_gen.fetch_add(1, Ordering::Release);
            }
        }

        let mut feed = self
            .local_pin_feed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        feed.last_map_id = map_id;
        feed.last_lat = lat;
        feed.last_lng = lng;
        feed.last_filter_gen = filter_gen;
        feed.last_journal_gen = journal_gen;
        feed.last_radar_on = want_wide;
        feed.last_had_pins = had_pins;
        true
    }

    pub fn handle_local_sync_command(&self, method: &str, payload: &Value) -> CoreResult<Value> {
        if method.eq_ignore_ascii_case("GET") {
            return Ok(self.local_sync_status_json());
        }
        let req = payload
            .as_object()
            .ok_or_else(|| CoreError::InvalidArgument("local_sync payload must be an object".into()))?;
        let action = json_str_trimmed(req.get("action")).to_ascii_lowercase();
        let now_ms = Self::current_epoch_ms();
        match action.as_str() {
            "catalog_status" => Ok(self.local_pin_store_diag_json()),
            "set_filters" => {
                let map_id = json_i64(req.get("map_id")).unwrap_or(0) as i32;
                if !LocalCatalogManager::is_allowed_map_id(map_id) {
                    return Err(CoreError::InvalidArgument(format!("unsupported map_id: {map_id}")));
                }
                let raw_labels = req
                    .get("label_ids")
                    .and_then(Value::as_array)
                    .ok_or_else(|| CoreError::InvalidArgument("label_ids array required".into()))?;
                let mut labels = std::collections::BTreeSet::new();
                for v in raw_labels.iter().take(512) {
                    if let Some(n) = json_i64(Some(v)).filter(|&x| x > 0)
                        && let Ok(u) = u32::try_from(n)
                    {
                        labels.insert(u);
                    }
                }
                let (count, show_marked) = {
                    let mut filters = self
                        .local_filters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(sm) = req.get("show_marked_on_radar").and_then(Value::as_bool) {
                        filters.show_marked_on_radar = sm;
                    }
                    let count = filters.set_active_labels(map_id, labels)?;
                    filters.save_atomic(&self.paths.local_filters_path())?;
                    (count, filters.show_marked_on_radar)
                };
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .filter_gen += 1;
                self.record_diag_event("local_filters", "updated");
                Ok(json!({
                    "ok": true,
                    "map_id": map_id,
                    "active_label_count": count,
                    "show_marked_on_radar": show_marked,
                }))
            }
            "ingest_snapshot" => {
                let provider = SyncProvider::parse(&json_str_trimmed(req.get("provider")))?;
                let account = AccountKey::new(provider, &json_str_trimmed(req.get("account_hash")))?;
                let map_id = json_i64(req.get("map_id")).unwrap_or(0) as i32;
                if !LocalCatalogManager::is_allowed_map_id(map_id) {
                    return Err(CoreError::InvalidArgument(format!("unsupported map_id: {map_id}")));
                }
                let logged_in = req.get("logged_in").and_then(Value::as_bool).unwrap_or(false);
                let raw_ids = req
                    .get("marked_ids")
                    .and_then(Value::as_array)
                    .ok_or_else(|| CoreError::InvalidArgument("marked_ids array required".into()))?;
                if raw_ids.len() > gh_core::sync_journal::MAX_SNAPSHOT_IDS_PER_MAP {
                    return Err(CoreError::InvalidData("marked_ids exceeds cap".into()));
                }
                let mut marked_ids = std::collections::BTreeSet::new();
                for item in raw_ids {
                    if let Some(s) = item.as_str() {
                        marked_ids.insert(validate_pin_id(s)?);
                    } else if let Some(n) = item.as_u64().filter(|&v| v > 0) {
                        marked_ids.insert(n.to_string());
                    }
                }
                let active_labels: std::collections::BTreeSet<u32> = req
                    .get("active_label_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(512)
                            .filter_map(|v| {
                                let n = json_i64(Some(v)).filter(|&x| x > 0)?;
                                u32::try_from(n).ok()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let (outcome, encoded) = {
                    let mut journal = self
                        .sync_journal
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let out = journal.ingest_web_snapshot(
                        account,
                        map_id,
                        marked_ids,
                        logged_in,
                        now_ms,
                    )?;
                    let bytes = journal.serialize_disk_bytes()?;
                    (out, bytes)
                };
                self.persist_sync_journal_bytes_sync(encoded)?;
                if is_official_sync_provider(provider)
                    && !outcome.account_mismatch
                    && !active_labels.is_empty()
                {
                    let owner_opt = {
                        let o = json_str_trimmed(req.get("_active_owner_tab_id"));
                        if !o.is_empty() {
                            Some(o)
                        } else {
                            self.server.active_owner_tab_id()
                        }
                    };
                    let cur_prov = self.server.active_provider();
                    if cur_prov == provider.as_str() {
                        let _ = self.apply_live_web_filters(
                            owner_opt,
                            &cur_prov,
                            map_id,
                            active_labels.clone(),
                            None,
                        );
                    }
                    let seeded = {
                        let mut filters = self
                            .local_filters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if filters.active_labels(map_id).is_empty()
                            && !filters.explicitly_cleared_maps.contains(&map_id)
                        {
                            let _ = filters.set_web_synced_labels(map_id, active_labels)?;
                            filters.save_atomic(&self.paths.local_filters_path())?;
                            true
                        } else {
                            false
                        }
                    };
                    if seeded {
                        self.local_pin_feed
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .filter_gen += 1;
                    }
                }
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .journal_gen += 1;
                self.record_diag_event(
                    "sync_journal",
                    if outcome.account_mismatch {
                        "snapshot_account_mismatch"
                    } else {
                        "snapshot_ingested"
                    },
                );
                self.refresh_world_map_if_open();
                serde_json::to_value(outcome).map_err(CoreError::Json)
            }
            "claim_flush_batch" => {
                let provider = SyncProvider::parse(&json_str_trimmed(req.get("provider")))?;
                let account = AccountKey::new(provider, &json_str_trimmed(req.get("account_hash")))?;
                let owner_tab_id = {
                    let active = json_str_trimmed(req.get("_active_owner_tab_id"));
                    if req.get("_caller_is_map_tab").and_then(Value::as_bool) == Some(true)
                        && !active.is_empty()
                    {
                        active
                    } else {
                        json_str_trimmed(req.get("owner_tab_id").or_else(|| req.get("tab_id")))
                    }
                };
                let map_id_filter = json_i64(req.get("map_id")).map(|m| m as i32);
                let max_batch = json_i64(req.get("max_batch")).unwrap_or(50).clamp(1, 50) as usize;
                let allow_confirmed_large = req
                    .get("allow_confirmed_large")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let batch = self
                    .sync_journal
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .acquire_flush_batch(
                        &owner_tab_id,
                        &account,
                        map_id_filter,
                        max_batch,
                        allow_confirmed_large,
                        now_ms,
                    )?;
                if batch.is_some() {
                    self.record_diag_event("sync_journal", "flush_batch_claimed");
                }
                Ok(json!({ "ok": true, "batch": batch }))
            }
            "ack_flush_batch" => {
                let lease_id = json_str_trimmed(req.get("lease_id"));
                let owner_tab_id = {
                    let active = json_str_trimmed(req.get("_active_owner_tab_id"));
                    if req.get("_caller_is_map_tab").and_then(Value::as_bool) == Some(true)
                        && !active.is_empty()
                    {
                        active
                    } else {
                        json_str_trimmed(req.get("owner_tab_id").or_else(|| req.get("tab_id")))
                    }
                };
                let acked_op_ids: Vec<u64> = req
                    .get("acked_op_ids")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let failed_op_ids: Vec<(u64, String)> = req
                    .get("failed_op_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let obj = item.as_object()?;
                                let id = obj.get("op_id")?.as_u64()?;
                                let code = json_str_trimmed(obj.get("error_code"));
                                Some((id, code))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let (outcome, encoded) = {
                    let mut journal = self
                        .sync_journal
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let out = journal.ack_flush_batch(
                        &lease_id,
                        &owner_tab_id,
                        &acked_op_ids,
                        &failed_op_ids,
                        now_ms,
                    )?;
                    let bytes = journal.serialize_disk_bytes()?;
                    (out, bytes)
                };
                self.persist_sync_journal_bytes_sync(encoded)?;
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .journal_gen += 1;
                self.record_diag_event("sync_journal", "flush_batch_acked");
                self.refresh_world_map_if_open();
                serde_json::to_value(outcome).map_err(CoreError::Json)
            }
            "adopt_offline_ops" => {
                let provider = SyncProvider::parse(&json_str_trimmed(req.get("provider")))?;
                let account = AccountKey::new(provider, &json_str_trimmed(req.get("account_hash")))?;
                let (adopted, flush_decision, encoded) = {
                    let mut journal = self
                        .sync_journal
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let count = journal.adopt_offline_ops_into(&account, now_ms)?;
                    let bytes = journal.serialize_disk_bytes()?;
                    let dec = journal.evaluate_flush_policy(&account);
                    (count, dec, bytes)
                };
                self.persist_sync_journal_bytes_sync(encoded)?;
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .journal_gen += 1;
                self.record_diag_event("sync_journal", "offline_ops_adopted");
                self.refresh_world_map_if_open();
                Ok(json!({
                    "ok": true,
                    "adopted": adopted,
                    "flush_decision": flush_decision,
                }))
            }
            "discard_offline_ops" => {
                let req_provider = {
                    let p = json_str_trimmed(req.get("provider"));
                    if p.is_empty() {
                        None
                    } else {
                        SyncProvider::parse(&p).ok()
                    }
                };
                let (discarded, encoded) = {
                    let mut journal = self
                        .sync_journal
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let eff_provider = req_provider.or_else(|| {
                        let ap = journal.active_account().provider;
                        (ap != SyncProvider::Offline).then_some(ap)
                    });
                    let count = journal.discard_offline_ops_for_provider(eff_provider);
                    let bytes = journal.serialize_disk_bytes()?;
                    (count, bytes)
                };
                self.persist_sync_journal_bytes_sync(encoded)?;
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .journal_gen += 1;
                self.record_diag_event("sync_journal", "offline_ops_discarded");
                self.refresh_world_map_if_open();
                Ok(json!({
                    "ok": true,
                    "discarded": discarded,
                }))
            }
            _ => Err(CoreError::InvalidArgument("unsupported local_sync action".into())),
        }
    }

    pub fn last_diag_bundle_name(&self) -> Option<String> {
        let entries = std::fs::read_dir(&self.paths.diagnostics_dir).ok()?;
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                (n.starts_with("diag_") && !n.ends_with(".zip") && e.path().is_dir()).then_some(n)
            })
            .collect();
        names.sort();
        names.pop()
    }

    pub fn invalidate_wm_disk_meta_cache(&self) {
        *self
            .wm_disk_meta_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn probe_map_catalog_files(&self) -> [bool; 7] {
        let mut flags = [false; 7];
        for (slot, &id) in flags.iter_mut().zip(WORLD_MAP_IDS.iter()) {
            *slot = self
                .paths
                .cache_dir
                .join(format!("crossmap_hoyo_pts_map{id}_v1.json"))
                .is_file();
        }
        flags
    }

    fn cached_wm_disk_meta(&self) -> (Vec<SavedRouteMeta>, Option<String>, [bool; 7]) {
        const TTL: std::time::Duration = std::time::Duration::from_secs(5);
        let cached_opt = {
            let g = self
                .wm_disk_meta_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.as_ref()
                .map(|(at, r, d, mf)| (at.elapsed() < TTL, r.clone(), d.clone(), *mf))
        };
        if let Some((fresh, routes, diag, map_files)) = cached_opt
            && (fresh || (!cfg!(test) && gh_win32::virtual_desktop::active().is_none()))
        {
            return (routes, diag, map_files);
        }
        let saved_routes = list_saved_routes(&self.paths.routes_dir()).unwrap_or_default();
        let last_diag_folder = self.last_diag_bundle_name().filter(|s| !s.is_empty());
        let map_files = self.probe_map_catalog_files();
        *self
            .wm_disk_meta_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((
            Instant::now(),
            saved_routes.clone(),
            last_diag_folder.clone(),
            map_files,
        ));
        (saved_routes, last_diag_folder, map_files)
    }

    fn refresh_wm_disk_meta_async(self: &Arc<Self>) {
        if cfg!(test) || gh_win32::virtual_desktop::active().is_some() {
            self.invalidate_wm_disk_meta_cache();
            let _ = self.cached_wm_disk_meta();
            return;
        }
        if self.wm_disk_meta_refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let st = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("gh-wm-disk-meta".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                let saved_routes = list_saved_routes(&st.paths.routes_dir()).unwrap_or_default();
                let last_diag_folder = st.last_diag_bundle_name().filter(|s| !s.is_empty());
                let map_files = st.probe_map_catalog_files();
                let _ = st.autostart_status();
                *st.wm_disk_meta_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) =
                    Some((Instant::now(), saved_routes, last_diag_folder, map_files));
                st.wm_disk_meta_refreshing.store(false, Ordering::Release);
                st.refresh_world_map_if_open();
            });
    }

    fn default_map_center(&self, map_id: i32) -> (f64, f64) {
        let db = self.maps_db();
        if let Some(mdata) = db.map(map_id) {
            let mut sx = 0.0f64;
            let mut sy = 0.0f64;
            let mut n = 0usize;
            for wp in mdata.waypoints.iter().filter(|w| w.is_primary) {
                if wp.x_pos.is_finite() && wp.y_pos.is_finite() {
                    sx += wp.x_pos;
                    sy += wp.y_pos;
                    n += 1;
                }
            }
            if n == 0 {
                for wp in &mdata.waypoints {
                    if wp.x_pos.is_finite() && wp.y_pos.is_finite() {
                        sx += wp.x_pos;
                        sy += wp.y_pos;
                        n += 1;
                    }
                }
            }
            if n > 0 {
                return (sx / n as f64, sy / n as f64);
            }
            if let Some(ref d2) = mdata.detail_v2
                && let Some([mw, mh]) = d2.original_map_size
            {
                return (mw * 0.5 - d2.origin[0], mh * 0.5 - d2.origin[1]);
            }
        }
        (0.0, 0.0)
    }

    fn localized_short_map_name(map_id: i32, lang: &str) -> &'static str {
        match (lang, map_id) {
            ("vi", 2) => "Teyvat",
            ("vi", 7) => "Enkanomiya",
            ("vi", 9) => "Vực Đá Sâu",
            ("vi", 34) => "Biển Kỷ Nguyên Cũ",
            ("vi", 36) => "Núi Thánh Viễn Cổ",
            ("vi", 37) => "Thần Điện Không Gian",
            ("vi", 40) => "Sương Nguyệt",
            ("ja", 2) => "テイワット",
            ("ja", 7) => "淵下宮",
            ("ja", 9) => "層岩巨淵",
            ("ja", 34) => "往日の海",
            ("ja", 36) => "古の聖山",
            ("ja", 37) => "空間の神殿",
            ("ja", 40) => "霜月",
            ("ru", 2) => "Тейват",
            ("ru", 7) => "Энканомия",
            ("ru", 9) => "Разлом",
            ("ru", 34) => "Море древн.",
            ("ru", 36) => "Священная гора",
            ("ru", 37) => "Храм пространства",
            ("ru", 40) => "Морозная Луна",
            ("zh-hans", 2) => "提瓦特",
            ("zh-hans", 7) => "渊下宫",
            ("zh-hans", 9) => "层岩巨渊",
            ("zh-hans", 34) => "旧日之海",
            ("zh-hans", 36) => "远古圣山",
            ("zh-hans", 37) => "空间神殿",
            ("zh-hans", 40) => "霜月",
            (_, 2) => "Teyvat",
            (_, 7) => "Enkanomiya",
            (_, 9) => "The Chasm",
            (_, 34) => "Bygone Sea",
            (_, 36) => "Sacred Mountain",
            (_, 37) => "Temple of Space",
            (_, 40) => "Frostmoon",
            _ => "Map",
        }
    }

    fn prefetch_viewport_tiles_async(
        &self,
        map_id: i32,
        center_wx: Option<f64>,
        center_wy: Option<f64>,
    ) {
        const MAX_PREFETCH: usize = 24;
        let assets = self.live_assets();
        if let Some(mdata) = assets.maps_db.map(map_id)
            && let Some(ref d2) = mdata.detail_v2
            && !d2.map_version.trim().is_empty()
        {
            let (fb_x, fb_y) = self.default_map_center(map_id);
            let cx_w = center_wx.filter(|v| v.is_finite()).unwrap_or(fb_x);
            let cy_w = center_wy.filter(|v| v.is_finite()).unwrap_or(fb_y);
            let mut tiles: Vec<(i32, i32, i32)> = Vec::with_capacity(MAX_PREFETCH);

            let push_window = |tiles: &mut Vec<(i32, i32, i32)>, z: i32, half: i32| {
                let (max_tx, max_ty) = d2.max_tile_xy(z);
                let s = 2f64.powi(z);
                let ctx = (((cx_w + d2.origin[0]) * s / 256.0).floor() as i32).clamp(0, max_tx);
                let cty = (((cy_w + d2.origin[1]) * s / 256.0).floor() as i32).clamp(0, max_ty);
                let mut ring = Vec::new();
                for ty in (cty - half).max(0)..=(cty + half).min(max_ty) {
                    for tx in (ctx - half).max(0)..=(ctx + half).min(max_tx) {
                        ring.push((tx, ty));
                    }
                }
                ring.sort_by_key(|&(tx, ty)| {
                    (tx - ctx).abs() + (ty - cty).abs()
                });
                for (tx, ty) in ring {
                    if tiles.len() >= MAX_PREFETCH {
                        break;
                    }
                    let key = (z, tx, ty);
                    if !tiles.contains(&key) {
                        tiles.push(key);
                    }
                }
            };

            let z_min = d2.min_zoom;
            push_window(&mut tiles, z_min, 1);
            let (cam_zoom, cam_dpi) = self.world_map.current_camera_zoom_and_dpi();
            let target_z = ((cam_zoom + f64::from(cam_dpi.max(0.75)).log2()).ceil() as i32)
                .clamp(d2.min_zoom, d2.max_zoom);
            if target_z != z_min {
                push_window(&mut tiles, target_z, 2);
            }
            if !tiles.is_empty() {
                assets
                    .hd_provider
                    .prefetch_priority_color_tiles_async(map_id, &tiles);
            }
        }
    }

    fn player_world_xy_for_map(&self, map_id: i32) -> (Option<f64>, Option<f64>) {
        let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref lp) = gs.last_pos
            && lp.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32 == map_id
        {
            (
                lp.get("world_x").and_then(Value::as_f64),
                lp.get("world_y").and_then(Value::as_f64),
            )
        } else {
            (None, None)
        }
    }

    fn ensure_default_catalog_listener(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.local_catalog
            .set_default_on_ready(Arc::new(move |ready_map_id| {
                if let Some(st) = weak.upgrade() {
                    st.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                    let pos_opt = {
                        let gs = st.game_state.lock().unwrap_or_else(|e| e.into_inner());
                        gs.last_pos.as_ref().and_then(|lp| {
                            let mid = lp.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32;
                            let lat = lp.get("world_y").and_then(Value::as_f64)?;
                            let lng = lp.get("world_x").and_then(Value::as_f64)?;
                            (mid == ready_map_id).then_some((lat, lng))
                        })
                    };
                    if let Some((lat, lng)) = pos_opt {
                        let _ = st.refresh_local_pins_from_loaded_index(ready_map_id, lat, lng);
                    }
                    st.invalidate_wm_disk_meta_cache();
                    st.refresh_world_map_if_open();
                }
            }));
    }

    fn ensure_world_map_catalog_async(self: &Arc<Self>, map_id: i32) {
        self.ensure_default_catalog_listener();
        if !LocalCatalogManager::is_allowed_map_id(map_id)
            || self.local_catalog.get_loaded_index(map_id).is_some()
        {
            return;
        }
        self.local_catalog.ensure_map_loading_async(map_id, None);
    }

    pub fn open_world_map(self: &Arc<Self>) {
        #[cfg(not(windows))]
        {
            tracing::info!(
                "[WorldMap] Native World Map window is not supported on this platform yet; skipping open."
            );
        }
        #[cfg(windows)]
        {
            self.wm_open_epoch.fetch_add(1, Ordering::AcqRel);
            // Hydrate live filters & radar pins from the latest authoritative `/lan_pins` snapshot if
            // a Web Map tab was already open before the user opened the App Map.
            let mut hydrated_web_map_id: Option<i32> = None;
            if self.pin_source_mode() == "browser_live" {
                let active_owner = self.server.active_owner_tab_id();
                let active_provider = self.server.active_provider();
                if let Some(raw_json) = self.lan_companion.latest_pins_snapshot_json()
                    && let Ok(val) = serde_json::from_str::<Value>(&raw_json)
                {
                    let snap_owner = val
                        .get("tab_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let snap_prov = val
                        .get("provider_id")
                        .or_else(|| val.get("provider"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "hoyolab".to_owned());
                    let owner_ok = match (active_owner.as_deref(), snap_owner) {
                        (Some(cur), Some(so)) => cur == so,
                        (Some(_), None) => false,
                        (None, _) => true,
                    };
                    if owner_ok && snap_prov == active_provider {
                        let smid = json_i64(val.get("map_id")).unwrap_or(0) as i32;
                        if LocalCatalogManager::is_allowed_map_id(smid) {
                            hydrated_web_map_id = Some(smid);
                            let need_meta = if is_official_web_provider(&active_provider) {
                                self.active_hoyolab_live_filters(smid).is_none()
                            } else {
                                self.active_foreign_web_meta(smid).is_none()
                            };
                            if need_meta {
                                self.sync_live_web_filters_from_payload(&val, true);
                            }
                        }
                        let need_pins = self
                            .radar_pins
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_none();
                        if need_pins {
                            let (rmid, mut pins) = parse_radar_pins_payload(&val);
                            if rmid > 0 {
                                pins.truncate(MAX_CACHED_WEB_PINS_PER_MAP);
                                self.reconcile_hydrated_radar_pins(
                                    &active_provider,
                                    rmid,
                                    &mut pins,
                                );
                                *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some((rmid, Arc::new(pins)));
                                self.radar_pins_gen.fetch_add(1, Ordering::Release);
                            }
                        }
                    }
                }
                if hydrated_web_map_id.is_none() {
                    let guard = self
                        .live_web_filters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(ref st) = *guard
                        && st.provider == active_provider
                        && (active_owner.is_none()
                            || st.owner_tab_id.as_deref() == active_owner.as_deref())
                    {
                        hydrated_web_map_id = st.last_active_map_id;
                    }
                }
            }

            let cur_mid = {
                let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                gs.last_pos
                    .as_ref()
                    .and_then(|p| p.get("map_id").and_then(Value::as_i64))
                    .map(|v| v as i32)
                    .filter(|&m| LocalCatalogManager::is_allowed_map_id(m))
                    .or_else(|| {
                        hydrated_web_map_id.filter(|&m| LocalCatalogManager::is_allowed_map_id(m))
                    })
                    .unwrap_or_else(|| self.wm_selected_map_id.load(Ordering::Acquire).max(2))
            };
            let lang = get_language();
            self.wm_selected_map_id.store(cur_mid, Ordering::Release);
            {
                let saved_focus = self
                    .local_filters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .focus_keys(cur_mid);
                if !saved_focus.is_empty() {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    if nav.focus_keys_arc().is_empty() {
                        let _ = nav.set_focus_keys(saved_focus);
                    }
                }
            }
            self.pin_icon_cache.reopen();
            self.ensure_world_map_catalog_async(cur_mid);
            self.label_catalog.prefetch_map_locale(cur_mid, Some(&lang));
            let (pwx, pwy) = self.player_world_xy_for_map(cur_mid);
            self.prefetch_viewport_tiles_async(cur_mid, pwx, pwy);
            let sel_pin = self
                .wm_selected_pin_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let snap = self.build_world_map_snapshot(cur_mid, sel_pin.as_deref());
            self.wm_routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_snapshot = Some(snap.clone());
            let assets: Arc<dyn gh_hud::RadarAssetSource> = Arc::new(AppRadarAssetSource {
                live_assets: Arc::clone(&self.live_assets),
                icon_cache: self.pin_icon_cache.clone(),
            });
            let st = Arc::clone(self);
            self.world_map.open(
                snap,
                assets,
                Some(Arc::new(move |action| {
                    st.handle_world_map_action(action);
                })),
            );
            let rect_now = self
                .game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rect;
            self.maybe_show_restored_route_notice(rect_now);
            self.suppress_ctx
                .set_world_map_hwnd(self.world_map.hwnd_raw());
            let needs_meta = self
                .wm_disk_meta_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_none_or(|(at, _, _, _)| at.elapsed() >= std::time::Duration::from_secs(5));
            if needs_meta && !cfg!(test) && gh_win32::virtual_desktop::active().is_none() {
                self.refresh_wm_disk_meta_async();
            }
        }
    }

    /// Smart 3-state toggle (`Alt+M`): closed -> open, background -> bring to front,
    /// foreground -> close to 0 MB and return focus to Genshin Impact.
    pub fn handle_world_map_toggle_hotkey(self: &Arc<Self>) {
        if !self.world_map.is_open() {
            self.open_world_map();
        } else if self.world_map.is_foreground() {
            self.close_world_map_and_return_to_game();
        } else {
            self.world_map.bring_to_front();
        }
    }

    pub fn close_world_map(&self) {
        self.wm_open_epoch.fetch_add(1, Ordering::AcqRel);
        self.hotkey_mgr.set_recording_bypass(false);
        self.world_map.close();
        self.suppress_ctx.set_world_map_hwnd(None);
        *self
            .wm_selected_pin_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .wm_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let radar_on = self.radar_active.load(Ordering::Acquire);
        if !radar_on {
            if self
                .radar_pins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .is_some()
            {
                self.radar_pins_gen.fetch_add(1, Ordering::Release);
            }
            if !self.lan_companion.is_running() {
                self.pin_icon_cache.stop();
            }
        }
        let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
        wr.last_snapshot = None;
        wr.catalog_seq = wr.catalog_seq.wrapping_add(1);
        wr.preview_seq = wr.preview_seq.wrapping_add(1);
        wr.comm_loading = false;
        wr.comm_preview_loading = false;
        wr.comm_packs.clear();
        wr.comm_packs.shrink_to_fit();
        wr.comm_total_count = 0;
        wr.comm_has_more = false;
        wr.comm_error = None;
        wr.comm_search_hint = None;
        wr.comm_preview = None;
        wr.cached_hotkeys = None;
        wr.comm_preview_error = None;
        if wr.comm_download_title.is_none() {
            wr.comm_download_error = None;
        }
    }

    pub fn close_world_map_and_return_to_game(&self) {
        self.close_world_map();
        if !gh_win32::runtime::is_desktop_sandbox_env()
            && gh_win32::virtual_desktop::active().is_none()
            && let Some(game_hwnd) = WindowFinder::find_game_window_any_state(&WINDOW_TITLES)
        {
            let _ = WindowFinder::focus_window(game_hwnd);
        }
    }

    pub fn refresh_world_map_if_open(&self) {
        if !self.world_map.is_open() {
            return;
        }
        let map_id = self.wm_selected_map_id.load(Ordering::Acquire).max(2);
        let sel_pin = self
            .wm_selected_pin_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let snap = self.build_world_map_snapshot(map_id, sel_pin.as_deref());
        self.wm_routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_snapshot = Some(snap.clone());
        self.world_map.update_snapshot(snap);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_world_map_player(
        &self,
        map_id: i32,
        wx: f64,
        wy: f64,
        body_deg: Option<f64>,
        cam_deg: Option<f64>,
        is_ug: bool,
        floor_id: Option<i32>,
        floor_short: String,
    ) {
        self.push_world_map_player_ex(
            map_id,
            wx,
            wy,
            body_deg,
            cam_deg,
            is_ug,
            floor_id,
            floor_short,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_world_map_player_ex(
        &self,
        map_id: i32,
        wx: f64,
        wy: f64,
        body_deg: Option<f64>,
        cam_deg: Option<f64>,
        is_ug: bool,
        floor_id: Option<i32>,
        floor_short: String,
        force_teleport: bool,
    ) -> bool {
        let jumped = force_teleport || self.world_map.is_teleport_jump(map_id, wx, wy);
        let mut need_refresh = false;
        if LocalCatalogManager::is_allowed_map_id(map_id) {
            if jumped {
                self.prefetch_viewport_tiles_async(map_id, Some(wx), Some(wy));
            }
            if map_id == 2 {
                let cur_area = self.wm_selected_area_id.load(Ordering::Acquire);
                if cur_area > 0
                    && (jumped || self.world_map.is_following_player())
                    && let Some((new_aid, _)) = self.maps_db().nearest_area_for_pos(2, wx, wy)
                    && new_aid > 0
                    && new_aid != cur_area
                {
                    self.wm_selected_area_id.store(new_aid, Ordering::Release);
                    need_refresh = true;
                }
            }
        }
        if LocalCatalogManager::is_allowed_map_id(map_id)
            && self.world_map.should_auto_switch_map(map_id, jumped)
        {
            self.wm_selected_map_id.store(map_id, Ordering::Release);
            if map_id != 2 {
                self.wm_selected_area_id.store(0, Ordering::Release);
            }
            *self
                .wm_selected_pin_id
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            let lang = get_language();
            self.local_catalog.ensure_map_loading_async(map_id, None);
            self.label_catalog.prefetch_map_locale(map_id, Some(&lang));
            self.prefetch_viewport_tiles_async(map_id, Some(wx), Some(wy));
            need_refresh = true;
        } else if let Some(viewed_mid) = self.world_map.needs_catalog_refresh()
            && self.local_catalog.get_loaded_index(viewed_mid).is_some()
        {
            need_refresh = true;
        }
        self.world_map.update_player_ex(
            map_id,
            wx,
            wy,
            body_deg,
            cam_deg,
            is_ug,
            floor_id,
            floor_short,
            jumped,
        );
        if need_refresh {
            self.refresh_world_map_if_open();
        }
        need_refresh
    }

    pub fn build_world_map_snapshot(
        &self,
        viewed_map_id: i32,
        selected_pin_id: Option<&str>,
    ) -> gh_hud::world_map::WorldMapSnapshot {
        use gh_hud::world_map::{
            AreaChoice, HotkeyRow, MapChoice, PinCategoryGroup, PinCategoryItem,
            RouteOverviewBadge, RouteSectionRow, RouteStopMarker, WorldMapPinDetail,
            WorldMapSnapshot,
        };
        const MAX_WORLD_MAP_SNAPSHOT_PINS: usize = 25_000;

        let map_id = if LocalCatalogManager::is_allowed_map_id(viewed_map_id) {
            viewed_map_id
        } else {
            2
        };
        let cfg = self.config.read().unwrap_or_else(|e| e.into_inner()).clone();
        let lang = cfg.language;
        let engine_active = self.engine_active.load(Ordering::Acquire);
        let pin_source_mode = self.pin_source_mode();

        let (player_map_id, player_pos, player_body_deg, player_cam_deg, player_ug, player_fid, player_fshort) = {
            let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref lp) = gs.last_pos {
                let lat = lp.get("world_y").and_then(Value::as_f64);
                let lng = lp.get("world_x").and_then(Value::as_f64);
                let mid = lp.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32;
                let bh = lp.get("body_heading").and_then(Value::as_f64);
                let ch = lp.get("camera_heading").and_then(Value::as_f64);
                let ug = lp.get("is_underground").and_then(Value::as_bool).unwrap_or(false);
                let fid = lp.get("floor_id").and_then(Value::as_i64).map(|v| v as i32);
                let fshort = lp
                    .get("floor_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                (mid, lng.zip(lat), bh, ch, ug, fid, fshort)
            } else {
                (2, None, None, None, false, None, String::new())
            }
        };

        let current_map_name = self.localized_map_name(map_id, "", &lang);
        let player_map_name = self.localized_map_name(player_map_id, "", &lang);
        let map_default_center = self.default_map_center(map_id);
        let loaded_idx = self.local_catalog.get_loaded_index(map_id);
        let loaded_tree = self.local_catalog.get_loaded_tree(map_id);
        let catalog_available = loaded_idx.is_some() || loaded_tree.is_some();
        let pin_index_bytes = self.local_catalog.loaded_pin_index_bytes();

        let live_radar_pins: Option<Arc<Vec<RadarPin>>> = {
            let g = self.radar_pins.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref()
                .filter(|(rmid, _)| *rmid == map_id)
                .map(|(_, list)| Arc::clone(list))
        };
        let active_provider = self.server.active_provider();
        let live_web_labels = self.active_hoyolab_live_filters(map_id);
        let live_foreign_meta = self.active_foreign_web_meta(map_id);
        let live_web_overridden = self.is_live_web_filter_overridden(map_id);
        let foreign_live_provider =
            pin_source_mode == "browser_live" && !is_official_web_provider(&active_provider);
        let offline_edited_map = self
            .local_filters_edited_offline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&map_id);

        let foreign_display_source: Option<(String, bool)> =
            if foreign_live_provider && !live_web_overridden {
                let has_live_or_cached = live_radar_pins.is_some()
                    || live_foreign_meta.is_some()
                    || self
                        .foreign_pins_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pins_for_provider_map(&active_provider, map_id)
                        .is_some()
                    || self
                        .nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pins()
                        .iter()
                        .any(|p| p.map_id == map_id);
                has_live_or_cached.then(|| (active_provider.clone(), true))
            } else {
                self.resolve_offline_foreign_provider(map_id)
                    .map(|prov| (prov, false))
            };

        let (
            sync_provider,
            sync_account_badge,
            sync_baseline_count,
            effective_marked_arc,
            effective_marked_u64_arc,
            sync_pending_ops,
            sync_pending_overrides,
            sync_mismatch,
        ) = {
            let mut j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
            let active_acct = j.active_account().clone();
            let eff_acct = match foreign_display_source.as_ref() {
                Some((fprov, _)) => j.account_for_provider(fprov),
                None => j.official_account(),
            };
            let (marked_str, marked_u64) = j.effective_marked_arcs(&eff_acct, map_id);
            let pending_ov = j.pending_pin_overrides(&eff_acct, map_id);
            let sum = j.diagnostics_summary(Self::current_epoch_ms());
            let prov = active_acct.provider.as_str().to_owned();
            let badge = if prov == "offline" || active_acct.account_hash == "local" {
                format!("{prov}:local")
            } else if active_acct.account_hash.len() > 14 {
                format!(
                    "{}…{}",
                    &active_acct.account_hash[..active_acct.account_hash.len().min(12)],
                    &active_acct.account_hash[active_acct.account_hash.len() - 4..]
                )
            } else {
                active_acct.account_hash.clone()
            };
            let pending = sum.get("pending_ops").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mismatch = sum
                .get("flush_policy")
                .and_then(|v| v.get("kind"))
                .and_then(Value::as_str)
                == Some("blocked_account_mismatch");
            let baseline = marked_str.len();
            (
                prov,
                badge,
                baseline,
                marked_str,
                marked_u64,
                pending,
                pending_ov,
                mismatch,
            )
        };

        let (active_labels, presets, show_marked, explicitly_cleared_map) = {
            let f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
            let names: Vec<String> = f
                .presets
                .iter()
                .filter(|p| p.map_id == map_id)
                .map(|p| p.name.clone())
                .collect();
            let labels = if foreign_display_source.is_some() {
                std::collections::BTreeSet::new()
            } else if let Some(ref live) = live_web_labels {
                live.clone()
            } else {
                f.effective_active_labels(map_id)
            };
            (
                labels,
                names,
                f.show_marked_on_radar,
                f.explicitly_cleared_maps.contains(&map_id),
            )
        };
        let (nav_state_gen, nav_collected_live) = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            (nav.state_generation(), nav.collected_ids.clone())
        };
        let mut effective_marked_cow: std::borrow::Cow<'_, std::collections::BTreeSet<String>> =
            std::borrow::Cow::Borrowed(&effective_marked_arc);
        let mut effective_marked_u64_cow: std::borrow::Cow<'_, std::collections::HashSet<u64>> =
            std::borrow::Cow::Borrowed(&effective_marked_u64_arc);
        if pin_source_mode == "browser_live" && !nav_collected_live.is_empty() {
            let s = effective_marked_cow.to_mut();
            let u = effective_marked_u64_cow.to_mut();
            for cid in &nav_collected_live {
                if s.insert(cid.clone())
                    && let Ok(n) = cid.parse::<u64>()
                {
                    u.insert(n);
                }
            }
        }

        let viewed_area_id = if map_id == 2 {
            self.wm_selected_area_id.load(Ordering::Acquire).max(0)
        } else {
            0
        };
        let eff_area_u16 = (map_id == 2 && viewed_area_id > 0).then_some(viewed_area_id as u16);

        if pin_source_mode == "browser_live"
            && is_official_web_provider(&active_provider)
            && let Some(ref rpins) = live_radar_pins
        {
            for rp in rpins.iter() {
                if rp.marked {
                    if !effective_marked_cow.contains(&rp.id) {
                        effective_marked_cow.to_mut().insert(rp.id.clone());
                        if let Ok(n) = rp.id.parse::<u64>() {
                            effective_marked_u64_cow.to_mut().insert(n);
                        }
                    }
                } else if effective_marked_cow.contains(&rp.id)
                    && !sync_pending_overrides.contains_key(&rp.id)
                    && !nav_collected_live.contains(&rp.id)
                {
                    effective_marked_cow.to_mut().remove(&rp.id);
                    if let Ok(n) = rp.id.parse::<u64>() {
                        effective_marked_u64_cow.to_mut().remove(&n);
                    }
                }
            }
        }
        let effective_marked = &*effective_marked_cow;
        let effective_marked_u64 = &*effective_marked_u64_cow;

        let web_explicitly_empty =
            live_web_labels.as_ref().is_some_and(std::collections::BTreeSet::is_empty);
        let (filter_gen, journal_gen) = {
            let feed = self.local_pin_feed.lock().unwrap_or_else(|e| e.into_inner());
            (feed.filter_gen, feed.journal_gen)
        };
        let mode_code: u8 = match pin_source_mode {
            "browser_live" => 1,
            "browser_disconnected" => 2,
            _ => 0,
        };
        let live_filter_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            active_labels.hash(&mut h);
            active_provider.hash(&mut h);
            sync_provider.hash(&mut h);
            nav_state_gen.hash(&mut h);
            web_explicitly_empty.hash(&mut h);
            foreign_live_provider.hash(&mut h);
            live_web_overridden.hash(&mut h);
            foreign_display_source.hash(&mut h);
            live_foreign_meta.hash(&mut h);
            sync_pending_ops.hash(&mut h);
            effective_marked_u64.len().hash(&mut h);
            effective_marked.len().hash(&mut h);
            if !nav_collected_live.is_empty() {
                let mut sorted_nav: Vec<&str> =
                    nav_collected_live.iter().map(String::as_str).collect();
                sorted_nav.sort_unstable();
                sorted_nav.hash(&mut h);
            }
            self.foreign_pins_cache_gen
                .load(Ordering::Acquire)
                .hash(&mut h);
            explicitly_cleared_map.hash(&mut h);
            offline_edited_map.hash(&mut h);
            loaded_idx.as_ref().map_or(0usize, |i| i.pin_count()).hash(&mut h);
            loaded_tree.is_some().hash(&mut h);
            h.finish()
        };
        let pins_cache_key: WmPinsCacheKey = (
            map_id,
            viewed_area_id,
            filter_gen,
            journal_gen,
            self.radar_pins_gen.load(Ordering::Acquire),
            show_marked,
            mode_code,
            live_filter_hash,
        );
        let cached_entry = {
            let g = self.wm_pins_cache.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref()
                .filter(|(k, _)| *k == pins_cache_key)
                .map(|(_, data)| data.clone())
        };
        let WmPinsCacheData {
            pins: pins_arc,
            collected_by_label,
            collected_by_area,
            total_by_area,
            foreign_provider: cached_foreign_provider,
            foreign_meta: cached_foreign_meta,
        } = if let Some(hit) = cached_entry {
            hit
        } else {
            let mut collected_by_label_map: std::collections::HashMap<u32, u32> =
                std::collections::HashMap::new();
            let mut collected_by_area_map: std::collections::HashMap<u16, u32> =
                std::collections::HashMap::new();
            let mut total_by_area_map: std::collections::HashMap<u16, u32> =
                std::collections::HashMap::new();
            if foreign_display_source.is_none()
                && let Some(ref idx) = loaded_idx
            {
                for &pid in effective_marked_u64 {
                    if let Some(pin) = idx.get_by_id(pid) {
                        if eff_area_u16.is_none_or(|aid| pin.area_id == aid) {
                            *collected_by_label_map.entry(pin.label_id).or_insert(0) += 1;
                        }
                        if map_id == 2 && pin.area_id > 0 && active_labels.contains(&pin.label_id) {
                            *collected_by_area_map.entry(pin.area_id).or_insert(0) += 1;
                        }
                    }
                }
                if map_id == 2 && !active_labels.is_empty() {
                    for cp in idx.query_matching_pins(&active_labels, None, true, |_| false, 25_000)
                    {
                        if cp.area_id > 0 {
                            *total_by_area_map.entry(cp.area_id).or_insert(0) += 1;
                        }
                    }
                }
            }

            let mut raw_pins: Vec<RadarPin> = Vec::new();
            let mut resolved_foreign_provider: Option<String> = None;
            let mut resolved_foreign_meta: Option<ForeignWebMapMeta> = None;

            if let Some((ref fprov, is_live_foreign)) = foreign_display_source {
                resolved_foreign_provider = Some(fprov.clone());
                let (mut source_pins, base_meta_opt): (Vec<RadarPin>, Option<ForeignWebMapMeta>) =
                    if is_live_foreign {
                        if let Some(ref rpins) = live_radar_pins {
                            let meta = live_foreign_meta.clone().or_else(|| {
                                self.foreign_pins_cache
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .meta_for_provider_map(fprov, map_id)
                            });
                            ((**rpins).clone(), meta)
                        } else if live_foreign_meta
                            .as_ref()
                            .is_some_and(|m| m.explicitly_empty)
                        {
                            (Vec::new(), live_foreign_meta.clone())
                        } else if let Some((cpins, cmeta)) =
                            self.cached_web_pins_for_provider_with_marks(fprov, map_id)
                        {
                            (cpins, live_foreign_meta.clone().or(cmeta))
                        } else {
                            let nav = self
                                .nav_controller
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let npins: Vec<RadarPin> = nav
                                .pins()
                                .into_iter()
                                .filter(|p| p.map_id == map_id)
                                .take(MAX_WORLD_MAP_SNAPSHOT_PINS)
                                .map(|p| RadarPin {
                                    id: p.id.clone(),
                                    lat: p.lat,
                                    lng: p.lng,
                                    label_id: p.label_id.unwrap_or(0) as i32,
                                    icon_url: p.icon_url.clone().filter(|u| !u.is_empty()),
                                    floor_id: p.floor_id.clone(),
                                    marked: nav.collected_ids.contains(&p.id),
                                    is_underground: p.is_underground,
                                    icon_sign: 0,
                                    z_level: 0,
                                    category: p.category.clone(),
                                })
                                .collect();
                            (npins, live_foreign_meta.clone())
                        }
                    } else if let Some((cpins, cmeta)) =
                        self.cached_web_pins_for_provider_with_marks(fprov, map_id)
                    {
                        (cpins, cmeta)
                    } else {
                        (Vec::new(), None)
                    };

                if is_live_foreign {
                    let mut total_delta: i64 = 0;
                    let mut cat_deltas: std::collections::HashMap<String, i64> =
                        std::collections::HashMap::new();
                    for p in &mut source_pins {
                        let was = p.marked;
                        let mut now_marked = was;
                        if let Some(&ov) = sync_pending_overrides.get(&p.id) {
                            now_marked = ov;
                        } else if nav_collected_live.contains(&p.id) {
                            now_marked = true;
                        }
                        if now_marked != was {
                            p.marked = now_marked;
                            let d = if now_marked { 1i64 } else { -1i64 };
                            total_delta += d;
                            let cname = p.category.trim();
                            if !cname.is_empty() {
                                *cat_deltas.entry(cname.to_owned()).or_insert(0) += d;
                            }
                        }
                    }
                    let meta = match base_meta_opt {
                        Some(mut m) => {
                            if total_delta != 0 {
                                m.marked_visible = (i64::from(m.marked_visible) + total_delta)
                                    .clamp(0, i64::from(m.total_visible))
                                    as u32;
                                for c in &mut m.categories {
                                    if let Some(&cd) = cat_deltas.get(&c.name) {
                                        c.collected_count = (i64::from(c.collected_count) + cd)
                                            .clamp(0, i64::from(c.total_count))
                                            as u32;
                                    }
                                }
                            }
                            m
                        }
                        None => ForeignWebMapMeta::from_pins(&source_pins, source_pins.is_empty()),
                    };
                    resolved_foreign_meta = Some(meta);
                } else {
                    resolved_foreign_meta = Some(
                        base_meta_opt
                            .unwrap_or_else(|| ForeignWebMapMeta::from_pins(&source_pins, false)),
                    );
                }

                raw_pins = source_pins
                    .into_iter()
                    .filter(|p| show_marked || !p.marked)
                    .take(MAX_WORLD_MAP_SNAPSHOT_PINS)
                    .collect();
            } else {
                let use_live_radar_exact = pin_source_mode == "browser_live"
                    && is_official_web_provider(&active_provider)
                    && !live_web_overridden
                    && eff_area_u16.is_none()
                    && !web_explicitly_empty
                    && live_radar_pins
                        .as_ref()
                        .is_some_and(|rp| !rp.is_empty() && rp.len() < 1_950);
                if use_live_radar_exact
                    && let Some(ref rpins) = live_radar_pins
                {
                    let mut seen_ids = std::collections::HashSet::with_capacity(rpins.len());
                    for rp in rpins.iter() {
                        let is_marked = rp.marked || effective_marked.contains(&rp.id);
                        if (!is_marked || (show_marked && loaded_idx.is_none()))
                            && seen_ids.insert(rp.id.clone())
                        {
                            let mut cloned = rp.clone();
                            cloned.marked = is_marked;
                            raw_pins.push(cloned);
                        }
                    }
                    if show_marked
                        && let Some(ref idx) = loaded_idx
                        && !active_labels.is_empty()
                    {
                        for cp in idx.query_matching_pins(
                            &active_labels,
                            eff_area_u16,
                            true,
                            |_| false,
                            MAX_WORLD_MAP_SNAPSHOT_PINS,
                        ) {
                            if !effective_marked_u64.contains(&cp.id) {
                                continue;
                            }
                            let pid_str = cp.id.to_string();
                            if !seen_ids.insert(pid_str.clone()) {
                                continue;
                            }
                            let cat_name = loaded_tree
                                .as_ref()
                                .and_then(|t| t.lookup_name(cp.label_id))
                                .unwrap_or("")
                                .to_owned();
                            let icon_url = loaded_tree
                                .as_ref()
                                .and_then(|t| t.lookup_icon_url(cp.label_id))
                                .map(str::to_owned);
                            raw_pins.push(RadarPin {
                                id: pid_str,
                                lat: f64::from(cp.lat),
                                lng: f64::from(cp.lng),
                                label_id: cp.label_id as i32,
                                icon_url,
                                floor_id: (cp.floor_id != 0).then(|| cp.floor_id.to_string()),
                                marked: true,
                                is_underground: cp.is_underground(),
                                icon_sign: i32::from(cp.icon_sign()),
                                z_level: i32::from(cp.z_level()),
                                category: cat_name,
                            });
                        }
                    }
                } else if pin_source_mode != "browser_disconnected"
                    && let Some(ref idx) = loaded_idx
                    && !active_labels.is_empty()
                {
                    for cp in idx.query_matching_pins(
                        &active_labels,
                        eff_area_u16,
                        show_marked,
                        |id| effective_marked_u64.contains(&id),
                        MAX_WORLD_MAP_SNAPSHOT_PINS,
                    ) {
                        let marked = effective_marked_u64.contains(&cp.id);
                        let pid_str = cp.id.to_string();
                        let cat_name = loaded_tree
                            .as_ref()
                            .and_then(|t| t.lookup_name(cp.label_id))
                            .unwrap_or("")
                            .to_owned();
                        let icon_url = loaded_tree
                            .as_ref()
                            .and_then(|t| t.lookup_icon_url(cp.label_id))
                            .map(str::to_owned);
                        raw_pins.push(RadarPin {
                            id: pid_str,
                            lat: f64::from(cp.lat),
                            lng: f64::from(cp.lng),
                            label_id: cp.label_id as i32,
                            icon_url,
                            floor_id: (cp.floor_id != 0).then(|| cp.floor_id.to_string()),
                            marked,
                            is_underground: cp.is_underground(),
                            icon_sign: i32::from(cp.icon_sign()),
                            z_level: i32::from(cp.z_level()),
                            category: cat_name,
                        });
                    }
                }
                if raw_pins.is_empty() && !web_explicitly_empty {
                    if pin_source_mode == "browser_live"
                        && !live_web_overridden
                        && let Some(ref rpins) = live_radar_pins
                    {
                        raw_pins = rpins
                            .iter()
                            .filter(|p| show_marked || !p.marked)
                            .take(MAX_WORLD_MAP_SNAPSHOT_PINS)
                            .cloned()
                            .collect();
                    } else if pin_source_mode == "browser_live" && !live_web_overridden {
                        let nav = self
                            .nav_controller
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        raw_pins = nav
                            .pins()
                            .into_iter()
                            .filter(|p| p.map_id == map_id)
                            .filter(|p| show_marked || !nav.collected_ids.contains(&p.id))
                            .take(MAX_WORLD_MAP_SNAPSHOT_PINS)
                            .map(|p| RadarPin {
                                id: p.id.clone(),
                                lat: p.lat,
                                lng: p.lng,
                                label_id: p.label_id.unwrap_or(0) as i32,
                                icon_url: p.icon_url.clone().filter(|u| !u.is_empty()),
                                floor_id: p.floor_id.clone(),
                                marked: nav.collected_ids.contains(&p.id),
                                is_underground: p.is_underground,
                                icon_sign: 0,
                                z_level: 0,
                                category: p.category.clone(),
                            })
                            .collect();
                    } else if pin_source_mode == "no_browser_local"
                        && !explicitly_cleared_map
                        && !offline_edited_map
                        && let Some((_prov, cached_pins)) =
                            self.cached_web_pins_with_marks(map_id, true)
                    {
                        raw_pins = cached_pins
                            .into_iter()
                            .filter(|p| show_marked || !p.marked)
                            .take(MAX_WORLD_MAP_SNAPSHOT_PINS)
                            .collect();
                    }
                }
            }
            let built = WmPinsCacheData {
                pins: Arc::new(raw_pins),
                collected_by_label: Arc::new(collected_by_label_map),
                collected_by_area: Arc::new(collected_by_area_map),
                total_by_area: Arc::new(total_by_area_map),
                foreign_provider: resolved_foreign_provider,
                foreign_meta: resolved_foreign_meta,
            };
            *self.wm_pins_cache.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((pins_cache_key, built.clone()));
            built
        };

        let mut region_collected: u32 = 0;
        let mut region_total: u32 = 0;
        let label_counts = loaded_idx
            .as_ref()
            .map(|i| i.label_counts_for_area(eff_area_u16));
        let labels_snapshot = self.label_catalog.labels_map(map_id, Some(&lang));
        let mut groups = Vec::new();
        if let Some(ref fmeta) = cached_foreign_meta {
            region_collected = fmeta.marked_visible.min(fmeta.total_visible);
            region_total = fmeta.total_visible;
            if !fmeta.categories.is_empty() {
                let fgroup_name = match cached_foreign_provider.as_deref() {
                    Some("appsample") => "AppSample",
                    Some("kongying") => "Kongying",
                    _ => "Web Map",
                };
                let fitems: Vec<PinCategoryItem> = fmeta
                    .categories
                    .iter()
                    .map(|c| PinCategoryItem {
                        label_id: 0,
                        name: c.name.clone(),
                        alt_name: c.name.clone(),
                        total_count: c.total_count,
                        collected_count: c.collected_count,
                        selected: true,
                    })
                    .collect();
                groups.push(PinCategoryGroup {
                    group_id: 0,
                    name: fgroup_name.to_owned(),
                    items: fitems,
                });
            }
        }
        if let Some(ref tree) = loaded_tree {
            for root in &tree.roots {
                let root_name = labels_snapshot
                    .as_ref()
                    .and_then(|m| m.get(&(root.id as i32)).cloned())
                    .unwrap_or_else(|| root.name.clone());
                let mut items = Vec::new();
                if root.children.is_empty() {
                    let tot = label_counts
                        .as_ref()
                        .and_then(|m| m.get(&root.id).copied())
                        .unwrap_or(0);
                    let col = collected_by_label.get(&root.id).copied().unwrap_or(0);
                    let selected = active_labels.contains(&root.id);
                    if selected {
                        region_collected = region_collected.saturating_add(col.min(tot));
                        region_total = region_total.saturating_add(tot);
                    }
                    if label_counts.is_some() && tot == 0 && (map_id != 2 || !selected) {
                        continue;
                    }
                    let loc = labels_snapshot
                        .as_ref()
                        .and_then(|m| m.get(&(root.id as i32)).cloned())
                        .unwrap_or_else(|| root.name.clone());
                    items.push(PinCategoryItem {
                        label_id: root.id,
                        name: loc,
                        alt_name: root.name.clone(),
                        total_count: tot,
                        collected_count: col,
                        selected,
                    });
                } else {
                    for child in &root.children {
                        let tot = label_counts
                            .as_ref()
                            .and_then(|m| m.get(&child.id).copied())
                            .unwrap_or(0);
                        let col = collected_by_label.get(&child.id).copied().unwrap_or(0);
                        let selected = active_labels.contains(&child.id);
                        if selected {
                            region_collected = region_collected.saturating_add(col.min(tot));
                            region_total = region_total.saturating_add(tot);
                        }
                        if label_counts.is_some() && tot == 0 && (map_id != 2 || !selected) {
                            continue;
                        }
                        let loc = labels_snapshot
                            .as_ref()
                            .and_then(|m| m.get(&(child.id as i32)).cloned())
                            .unwrap_or_else(|| child.name.clone());
                        items.push(PinCategoryItem {
                            label_id: child.id,
                            name: loc,
                            alt_name: child.name.clone(),
                            total_count: tot,
                            collected_count: col,
                            selected,
                        });
                    }
                }
                if !items.is_empty() {
                    groups.push(PinCategoryGroup {
                        group_id: root.id,
                        name: root_name,
                        items,
                    });
                }
            }
        }

        let areas: Vec<AreaChoice> = {
            let db = self.maps_db();
            let mut out = Vec::new();
            if let Some(m2) = db.map(2) {
                for a in &m2.areas {
                    if a.id <= 0 {
                        continue;
                    }
                    let mut sx = 0.0f64;
                    let mut sy = 0.0f64;
                    let mut cnt = 0usize;
                    for wp in m2.waypoints.iter().filter(|w| w.area_id == a.id) {
                        if wp.x_pos.is_finite() && wp.y_pos.is_finite() {
                            sx += wp.x_pos;
                            sy += wp.y_pos;
                            cnt += 1;
                        }
                    }
                    if cnt == 0 {
                        continue;
                    }
                    let raw_lbl = if !a.name.trim().is_empty() {
                        a.name.as_str()
                    } else {
                        a.name_en
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_default()
                    };
                    let label = self
                        .localize_area(2, Some(a.id), (!raw_lbl.is_empty()).then_some(raw_lbl), &lang)
                        .or_else(|| (!raw_lbl.is_empty()).then(|| raw_lbl.to_owned()))
                        .unwrap_or_else(|| format!("Area {}", a.id));
                    let aid_u16 = a.id.clamp(0, i32::from(u16::MAX)) as u16;
                    out.push(AreaChoice {
                        area_id: a.id,
                        label,
                        center_wx: sx / cnt as f64,
                        center_wy: sy / cnt as f64,
                        collected_count: collected_by_area.get(&aid_u16).copied().unwrap_or(0),
                        total_count: total_by_area.get(&aid_u16).copied().unwrap_or(0),
                    });
                }
                out.sort_by_key(|a| a.area_id);
            }
            out
        };
        let current_region_label = if map_id == 2 && viewed_area_id > 0 {
            areas
                .iter()
                .find(|a| a.area_id == viewed_area_id)
                .map(|a| a.label.clone())
                .unwrap_or_else(|| current_map_name.clone())
        } else {
            current_map_name.clone()
        };
        let (overlay, locked_id) = {
            let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            let ov = build_radar_route_overlay(&mut nav, map_id, &pins_arc);
            let lid = nav.locked_target_pin().map(|p| p.id.clone());
            (ov, lid)
        };
        let focused_label_ids: std::collections::BTreeSet<u32> = overlay
            .focus_keys
            .iter()
            .filter_map(|k| k.strip_prefix("id:").and_then(|s| s.parse::<u32>().ok()))
            .collect();
        let target_display_name = overlay.target.as_ref().map(|tgt| {
            let nav_name = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_pin(&tgt.id)
                .map(|p| self.resolve_pin_display_name(p, &lang));
            if let Some(n) = nav_name {
                return n;
            }
            let (lid_opt, cat_fb) = pins_arc
                .iter()
                .find(|p| p.id == tgt.id)
                .map(|p| (Some(p.label_id), p.category.clone()))
                .or_else(|| {
                    loaded_idx.as_ref().and_then(|idx| {
                        tgt.id
                            .parse::<u64>()
                            .ok()
                            .and_then(|id| idx.get_by_id(id))
                            .map(|cp| (Some(cp.label_id as i32), String::new()))
                    })
                })
                .unwrap_or((None, String::new()));
            let cat = self
                .label_catalog
                .get_label(map_id, lid_opt, Some(&lang))
                .or_else(|| {
                    lid_opt.and_then(|lid| {
                        loaded_tree
                            .as_ref()
                            .and_then(|t| t.lookup_name(lid as u32).map(str::to_owned))
                    })
                })
                .unwrap_or(cat_fb);
            if cat.is_empty() {
                format!("#{}", tgt.id)
            } else {
                format!("{cat} #{}", tgt.id)
            }
        });
        let (has_tracker, tracker_locked) = match self.tracker.try_lock() {
            Ok(guard) => match guard.as_ref() {
                Some((tr, _)) => {
                    let locked = tr.manual_floor_locked();
                    self.wm_last_manual_floor_locked
                        .store(locked, Ordering::Relaxed);
                    (true, locked)
                }
                None => (false, false),
            },
            Err(std::sync::TryLockError::WouldBlock) => {
                (true, self.wm_last_manual_floor_locked.load(Ordering::Relaxed))
            }
            Err(std::sync::TryLockError::Poisoned(e)) => match e.into_inner().as_ref() {
                Some((tr, _)) => {
                    let locked = tr.manual_floor_locked();
                    self.wm_last_manual_floor_locked
                        .store(locked, Ordering::Relaxed);
                    (true, locked)
                }
                None => (false, false),
            },
        };
        let manual_floor_locked = tracker_locked
            || (!has_tracker
                && self
                    .floor_cycle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some());
        let manual_floor_label = if manual_floor_locked {
            player_fshort.clone()
        } else {
            String::new()
        };
        let route_legs = Arc::new(overlay.route_legs.unwrap_or_default());

        let selected_pin_detail = selected_pin_id.and_then(|pid| {
            let cp = loaded_idx
                .as_ref()
                .and_then(|i| pid.parse::<u64>().ok().and_then(|id| i.get_by_id(id)));
            let rp = overlay.pins.iter().find(|p| p.id == pid).or_else(|| pins_arc.iter().find(|p| p.id == pid));
            let nav_pin_fb = if cp.is_none() && rp.is_none() {
                self.nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_pin(pid)
                    .cloned()
            } else {
                None
            };
            let (lat, lng, label_id, is_ug, fid_str, marked, cat, direct_note, direct_video) = if let Some(c) = cp {
                let name = labels_snapshot
                    .as_ref()
                    .and_then(|m| m.get(&(c.label_id as i32)).cloned())
                    .or_else(|| loaded_tree.as_ref().and_then(|t| t.lookup_name(c.label_id).map(str::to_owned)))
                    .unwrap_or_default();
                (
                    f64::from(c.lat),
                    f64::from(c.lng),
                    c.label_id as i32,
                    c.is_underground(),
                    if c.floor_id != 0 { c.floor_id.to_string() } else { String::new() },
                    effective_marked.contains(pid),
                    name,
                    String::new(),
                    None,
                )
            } else if let Some(r) = rp {
                (
                    r.lat,
                    r.lng,
                    r.label_id,
                    r.is_underground,
                    r.floor_id.clone().unwrap_or_default(),
                    r.marked,
                    r.category.clone(),
                    String::new(),
                    None,
                )
            } else {
                let np = nav_pin_fb?;
                (
                    np.lat,
                    np.lng,
                    np.label_id.unwrap_or(0) as i32,
                    np.is_underground,
                    np.floor_id.clone().unwrap_or_default(),
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .collected_ids
                        .contains(&np.id),
                    np.category.clone(),
                    np.description.clone(),
                    (!np.video_url.trim().is_empty()).then(|| np.video_url.clone()),
                )
            };
            let title = if cat.is_empty() {
                format!("#{pid}")
            } else {
                format!("{cat} #{pid}")
            };
            let fid_num = fid_str.parse::<i32>().ok();
            let floor_name = if is_ug || fid_num.is_some() {
                let loc = self.localize_floor(
                    map_id,
                    fid_num,
                    "",
                    (!fid_str.is_empty()).then_some(fid_str.as_str()),
                    false,
                    &lang,
                );
                loc.full.filter(|s| !s.is_empty()).unwrap_or(loc.short)
            } else {
                String::new()
            };
            let cached_guide = if cfg.nav_hud_guide_source == "community" {
                if self.guide_fetcher.has_community_source(pid) {
                    self.guide_fetcher.get_cached(pid, Some(&lang))
                } else {
                    self.resolve_world_map_nav_pin(map_id, pid)
                        .and_then(|np| self.find_nearby_appsample_guide_pin(&np))
                        .and_then(|(as_id, _, _)| self.guide_fetcher.get_cached(&as_id, Some(&lang)))
                        .or_else(|| self.guide_fetcher.get_cached(pid, Some(&lang)))
                }
            } else {
                self.guide_fetcher.get_cached(pid, Some(&lang))
            };
            let loading = self.guide_fetcher.is_loading(pid, Some(&lang));
            let guide_text = cached_guide
                .as_ref()
                .map(|g| g.description.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(direct_note);
            let guide_video_url = cached_guide
                .as_ref()
                .and_then(|g| g.video_url.clone())
                .or(direct_video);
            Some(WorldMapPinDetail {
                pin_id: pid.to_owned(),
                map_id,
                label_id,
                title,
                category: cat,
                lat,
                lng,
                is_underground: is_ug,
                floor_name,
                marked,
                locked: locked_id.as_deref() == Some(pid),
                guide_loading: loading && cached_guide.is_none(),
                guide_text,
                guide_image_bytes: cached_guide.as_ref().and_then(|g| g.image_bytes.clone()),
                guide_video_url,
                guide_suggestion: cached_guide.as_ref().and_then(|g| g.suggestion),
            })
        });

        let (mut raw_saved_routes, last_diag_folder, map_file_cached) = self.cached_wm_disk_meta();
        let maps: Vec<MapChoice> = WORLD_MAP_IDS
            .into_iter()
            .enumerate()
            .map(|(idx, id)| MapChoice {
                map_id: id,
                label: Self::localized_short_map_name(id, &lang).to_owned(),
                cached: self.local_catalog.get_loaded_index(id).is_some()
                    || map_file_cached[idx],
            })
            .collect();

        let hk_actions = [
            ("world_map_toggle", "ui.wm.hk.world_map_toggle"),
            ("nav_mark", "ui.wm.hk.nav_mark"),
            ("nav_undo", "ui.wm.hk.nav_undo"),
            ("nav_next", "ui.wm.hk.nav_next"),
            ("nav_guide", "ui.wm.hk.nav_guide"),
            ("nav_guide_next", "ui.wm.hk.nav_guide_next"),
            ("nav_toggle", "ui.wm.hk.nav_toggle"),
            ("radar_toggle", "ui.wm.hk.radar_toggle"),
            ("nav_unlock", "ui.wm.hk.nav_unlock"),
            ("nav_layout", "ui.wm.hk.nav_layout"),
            ("route_prev", "ui.wm.hk.route_prev"),
            ("route_next", "ui.wm.hk.route_next"),
            ("route_stop", "ui.wm.hk.route_stop"),
            ("nav_detour", "ui.wm.hk.nav_detour"),
            ("nav_floor", "ui.wm.hk.nav_floor"),
            ("switch", "ui.wm.hk.switch"),
            ("debug", "ui.wm.hk.debug"),
        ];
        let mut bindings_map = std::collections::BTreeMap::new();
        for (act, _) in &hk_actions {
            bindings_map.insert((*act).to_owned(), self.hotkey_mgr.get_hotkey_str(act));
        }
        let hk_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bindings_map.hash(&mut h);
            lang.hash(&mut h);
            cfg.hotkey_suppress_conflicts.hash(&mut h);
            h.finish()
        };
        let cached_hk = {
            let wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
            wr.cached_hotkeys
                .as_ref()
                .filter(|c| c.key_hash == hk_hash && c.at.elapsed() < std::time::Duration::from_secs(30))
                .map(|c| c.rows.clone())
        };
        let hotkeys: Vec<HotkeyRow> = if let Some(rows) = cached_hk {
            rows
        } else {
            let conflict_report = self
                .conflict_advisor
                .analyze_all(&bindings_map, &lang, cfg.hotkey_suppress_conflicts);
            let actions_json = conflict_report.get("actions").and_then(Value::as_object);
            let rows: Vec<HotkeyRow> = hk_actions
                .iter()
                .map(|(act, key)| {
                    let binding = bindings_map.get(*act).cloned().unwrap_or_default();
                    let entry = actions_json.and_then(|m| m.get(*act));
                    let sev = entry
                        .and_then(|v| v.get("severity"))
                        .and_then(Value::as_str)
                        .unwrap_or("ok");
                    let conflict_hint = entry
                        .and_then(|v| v.get("conflicts"))
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    HotkeyRow {
                        action: (*act).to_owned(),
                        label: t_lang(key, Some(&lang), &[]),
                        binding,
                        severity: sev.to_owned(),
                        conflict_hint,
                    }
                })
                .collect();
            self.wm_routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cached_hotkeys = Some(WmHotkeysCache {
                at: Instant::now(),
                key_hash: hk_hash,
                rows: rows.clone(),
            });
            rows
        };

        let (
            active_route_title,
            route_section_idx,
            route_section_count,
            route_section_color,
            route_section_done,
            route_section_total,
            route_done,
            route_total,
            route_sections,
            route_active_stops,
            route_overview_badges,
            route_teleport_leg,
        ) = {
            let now_ms = Self::current_epoch_ms();
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((doc, sec_idx)) = nav.active_route_doc().map(|(d, i)| (d.clone(), i)) {
                let sec_cnt = doc.sections.len();
                let mut total = 0usize;
                let mut done = 0usize;
                let mut sec_rows = Vec::with_capacity(sec_cnt);
                let mut overview_badges = Vec::new();
                let mut active_stops = Vec::new();
                let mut sec_color = [0x38, 0xBD, 0xF8, 0xFF];
                let mut sec_done = 0usize;
                let mut sec_total = 0usize;
                let mut tp_leg = None;
                let status_val = nav.route_status_json();
                let is_repeatable = status_val
                    .get("is_repeatable_farm")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let respawn_ms = status_val
                    .get("respawn_hours")
                    .and_then(Value::as_u64)
                    .unwrap_or(48)
                    .saturating_mul(3_600_000);
                let completed_map: std::collections::HashMap<usize, u64> = status_val
                    .get("sections_summary")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| {
                                let i = v.get("index").and_then(Value::as_u64)? as usize;
                                let ts = v.get("last_completed_at_ms").and_then(Value::as_u64).unwrap_or(0);
                                Some((i, ts))
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                for (si, sec) in doc.sections.iter().enumerate() {
                    let s_col = parse_hex_rgba(&sec.color, 255);
                    let mut st_total = 0usize;
                    let mut st_done = 0usize;
                    let mut collect_stops = Vec::new();
                    for stop in &sec.stops {
                        if stop.kind == RouteStopKind::Collectible {
                            st_total += 1;
                            let is_d = nav.is_route_stop_done_in_section(si, &stop.id);
                            if is_d {
                                st_done += 1;
                            }
                            collect_stops.push((stop, is_d));
                        }
                    }
                    total += st_total;
                    done += st_done;
                    let last_ms = completed_map.get(&si).copied().unwrap_or(0);
                    let is_resp = is_repeatable && last_ms > 0 && now_ms.saturating_sub(last_ms) >= respawn_ms;
                    sec_rows.push(RouteSectionRow {
                        index: si,
                        name: if sec.name.trim().is_empty() {
                            format!("Section {}", si + 1)
                        } else {
                            sec.name.clone()
                        },
                        color_rgba: s_col,
                        done: st_done,
                        total: st_total,
                        enabled: !sec.disabled,
                        last_completed_at_ms: last_ms,
                        is_respawned: is_resp,
                    });
                    if si == sec_idx {
                        sec_color = s_col;
                        sec_done = st_done;
                        sec_total = st_total;
                        if doc.map_id == map_id {
                            for (idx_s, (stop, is_d)) in collect_stops.iter().enumerate() {
                                active_stops.push(RouteStopMarker {
                                    step: idx_s + 1,
                                    pin_id: stop.id.clone(),
                                    lat: stop.lat,
                                    lng: stop.lng,
                                    done: *is_d,
                                });
                            }
                            if let Some(ref anchor) = sec.anchor_teleport
                                && let Some((first, _)) = collect_stops.first()
                                && (anchor.lat - first.lat).hypot(anchor.lng - first.lng) > 12.0
                            {
                                tp_leg = Some(((anchor.lng, anchor.lat), (first.lng, first.lat)));
                            }
                        }
                    } else if doc.map_id == map_id
                        && let Some((mid_stop, _)) = collect_stops.get(collect_stops.len() / 2)
                    {
                        overview_badges.push(RouteOverviewBadge {
                            section_index: si,
                            lat: mid_stop.lat,
                            lng: mid_stop.lng,
                            color_rgba: s_col,
                            enabled: !sec.disabled,
                        });
                    }
                }
                (
                    Some(doc.title.clone()),
                    sec_idx,
                    sec_cnt,
                    sec_color,
                    sec_done,
                    sec_total,
                    done,
                    total,
                    sec_rows,
                    active_stops,
                    overview_badges,
                    tp_leg,
                )
            } else {
                (
                    None,
                    0,
                    0,
                    [0x38, 0xBD, 0xF8, 0xFF],
                    0,
                    0,
                    0,
                    0,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    None,
                )
            }
        };
        {
            let (active_fname, active_key, progress_map) = {
                let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                (
                    rs.active_library_filename.clone(),
                    rs.active_route_key.clone(),
                    rs.persisted_state.progress_by_key.clone(),
                )
            };
            for r in &mut raw_saved_routes {
                r.is_active = active_fname.as_deref() == Some(r.filename.as_str())
                    || active_key.as_deref() == Some(r.filename.as_str());
                if let Some(entry) = progress_map.get(&r.filename) {
                    r.done_count = entry.collected_ids.len().min(r.collectible_count);
                    r.last_used_ms = entry.updated_at_ms;
                }
            }
            raw_saved_routes.sort_by_key(|r| std::cmp::Reverse((r.is_active, r.last_used_ms)));
        }
        let saved_route_rows: Vec<gh_hud::world_map::SavedRouteRow> = raw_saved_routes
            .into_iter()
            .map(|r| gh_hud::world_map::SavedRouteRow {
                filename: r.filename,
                title: r.title,
                map_id: r.map_id,
                section_count: r.section_count,
                done_count: r.done_count,
                collectible_count: r.collectible_count,
                is_active: r.is_active,
            })
            .collect();
        let saved_routes: Vec<(String, String)> = saved_route_rows
            .iter()
            .take(6)
            .map(|r| (r.filename.clone(), r.title.clone()))
            .collect();
        let wr_snap = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner()).clone();

        let available_floors: Vec<(i32, String)> = {
            let db = self.maps_db();
            let mut records = if player_map_id == map_id
                && let Some((px, py)) = player_pos
            {
                db.find_overlapping_floors(map_id, px, py, 220.0)
            } else {
                db.floor_overlays_for_map(map_id)
            };
            records.sort_by_key(|r| (r.group_id, r.floor_id));
            let mut seen = std::collections::BTreeMap::new();
            for rec in records {
                if rec.floor_id != 0 && !seen.contains_key(&rec.floor_id) {
                    let hoyo_raw = (!rec.floor_name.trim().is_empty())
                        .then_some(rec.floor_name.as_str());
                    let lbl = self
                        .localize_floor(map_id, Some(rec.floor_id), "", hoyo_raw, true, &lang)
                        .short;
                    seen.insert(rec.floor_id, lbl);
                    if seen.len() >= 6 {
                        break;
                    }
                }
            }
            seen.into_iter().collect()
        };

        let snapshot_rev = self.wm_snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
        let uipi_mismatch = self
            .game_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .uipi_status
            .as_ref()
            .is_some_and(|u| u.mismatch);
        let autostart = self.autostart_status_nonblocking();
        let upd_snap = self.updater.status_summary_json(&cfg.app_update_mode);
        let app_update_available = upd_snap
            .get("has_update")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let app_update_label = app_update_available
            .then(|| {
                upd_snap
                    .get("latest_version")
                    .and_then(Value::as_str)
                    .map(|v| format!("↑ v{}", v.trim_start_matches(['v', 'V'])))
            })
            .flatten();
        let lan_info = self.lan_companion.get_connection_info();
        let lan_url = lan_info.url;

        let active_web_provider = if pin_source_mode == "browser_live" {
            active_provider.clone()
        } else {
            String::new()
        };
        let web_filter_overridden = live_web_overridden;
        WorldMapSnapshot {
            snapshot_rev,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            lang,
            engine_active,
            pin_source_mode: pin_source_mode.to_owned(),
            active_web_provider,
            web_filter_overridden,
            viewed_map_id: map_id,
            viewed_area_id,
            current_region_label,
            region_collected,
            region_total,
            current_map_name,
            player_map_name,
            map_default_center,
            maps,
            areas,
            show_waypoints: self.wm_show_waypoints.load(Ordering::Acquire),
            catalog_loading: self.local_catalog.is_loading(map_id),
            catalog_available,
            pin_index_bytes,
            groups,
            presets,
            show_marked,
            player_map_id,
            player_pos,
            player_body_deg,
            player_cam_deg,
            player_is_underground: player_ug,
            player_floor_id: player_fid,
            player_floor_short: player_fshort,
            available_floors,
            pins: overlay.pins,
            excluded_ids: overlay.excluded_ids,
            focus_keys: overlay.focus_keys,
            target: overlay.target,
            target_display_name,
            route_anchor: overlay.route_anchor,
            route_legs,
            streamer: self.active_video_follow_streamer(),
            selected_pin_detail,
            manual_floor_locked,
            manual_floor_label,
            focused_label_ids,
            sync_provider,
            sync_account_badge,
            sync_baseline_count,
            sync_pending_ops,
            sync_mismatch,
            no_browser_fallback_enabled: cfg.no_browser_fallback_enabled,
            auto_sync_m: cfg.auto_sync_m,
            minimap_tracking_enabled: cfg.minimap_tracking,
            nav_hud_enabled: cfg.nav_hud_enabled,
            nav_hud_position: cfg.nav_hud_position,
            guide_enabled: cfg.nav_hud_guide_video_enabled,
            guide_zoom_mode: cfg.nav_hud_guide_zoom_mode,
            guide_source: cfg.nav_hud_guide_source,
            mmap_overlay_mode: cfg.mmap_overlay_mode,
            capture_visible: cfg.nav_hud_capture_visible,
            combat_auto_fade: cfg.combat_auto_fade,
            video_follow_enabled: cfg.video_follow_enabled,
            radar_enabled: cfg.radar_enabled,
            radar_zoom: cfg.radar_zoom,
            radar_opacity: (cfg.radar_opacity.clamp(0.2, 1.0) * 100.0).round() as i32,
            uipi_mismatch,
            autostart_enabled: autostart.enabled,
            autostart_supported: autostart.supported,
            app_update_label,
            app_update_available,
            lan_running: lan_info.is_running,
            lan_url,
            lan_pin: lan_info.pin,
            lan_clients: lan_info.client_count,
            comm_skip_marked: self.wm_comm_skip_marked.load(Ordering::Acquire),
            audio_enabled: cfg.audio_enabled,
            audio_volume: cfg.audio_volume,
            cue_success: cfg.audio_cues.pin_mark,
            cue_info: cfg.audio_cues.map_sync,
            cue_warning: cfg.audio_cues.alerts,
            cue_arrive: cfg.audio_cues.nav,
            hotkeys,
            active_route_title,
            route_section_idx,
            route_section_count,
            route_section_color,
            route_section_done,
            route_section_total,
            route_done,
            route_total,
            route_sections,
            route_active_stops,
            route_overview_badges,
            route_teleport_leg,
            route_export_status: wr_snap.route_export_status,
            route_auto_pass_farm: cfg.route_auto_pass_farm,
            route_auto_detour_nearby: cfg.route_auto_detour_nearby,
            saved_routes,
            saved_route_rows,
            comm_packs: wr_snap.comm_packs,
            comm_total_count: wr_snap.comm_total_count,
            comm_has_more: wr_snap.comm_has_more,
            comm_loading: wr_snap.comm_loading,
            comm_error: wr_snap.comm_error,
            comm_search_hint: wr_snap.comm_search_hint,
            comm_preview_loading: wr_snap.comm_preview_loading,
            comm_preview: wr_snap.comm_preview,
            comm_preview_error: wr_snap.comm_preview_error,
            comm_download_title: wr_snap.comm_download_title,
            comm_download_done: wr_snap.comm_download_done,
            comm_download_total: wr_snap.comm_download_total,
            comm_download_error: wr_snap.comm_download_error,
            last_diag_folder,
        }
    }

    fn switch_world_map_to_active_route_map(self: &Arc<Self>) {
        let route_mid = {
            let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
            nav.active_route_doc().map(|(doc, _)| doc.map_id)
        };
        if let Some(mid) = route_mid
            && LocalCatalogManager::is_allowed_map_id(mid)
            && self.wm_selected_map_id.load(Ordering::Acquire) != mid
        {
            self.wm_selected_map_id.store(mid, Ordering::Release);
            *self
                .wm_selected_pin_id
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            self.ensure_world_map_catalog_async(mid);
            let lang = get_language();
            self.label_catalog.prefetch_map_locale(mid, Some(&lang));
            let (pwx, pwy) = self.player_world_xy_for_map(mid);
            self.prefetch_viewport_tiles_async(mid, pwx, pwy);
        }
    }

    fn resolve_world_map_nav_pin(&self, map_id: i32, pin_id: &str) -> Option<NavPin> {
        if let Some(p) = self
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_pin(pin_id)
            .cloned()
        {
            return Some(p);
        }
        if let Some((rmid, ref rpins)) = *self.radar_pins.lock().unwrap_or_else(|e| e.into_inner())
            && rmid == map_id
            && let Some(rp) = rpins.iter().find(|p| p.id == pin_id)
        {
            return Some(NavPin {
                id: rp.id.clone(),
                map_id,
                lat: rp.lat,
                lng: rp.lng,
                name: if rp.category.is_empty() {
                    format!("#{}", rp.id)
                } else {
                    rp.category.clone()
                },
                label_id: Some(i64::from(rp.label_id)),
                floor_id: rp.floor_id.clone(),
                is_underground: rp.is_underground,
                category: rp.category.clone(),
                ..Default::default()
            });
        }
        if let Some(rp) = self
            .foreign_pins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .find_pin(map_id, pin_id)
        {
            return Some(NavPin {
                id: rp.id.clone(),
                map_id,
                lat: rp.lat,
                lng: rp.lng,
                name: if rp.category.is_empty() {
                    format!("#{}", rp.id)
                } else {
                    rp.category.clone()
                },
                label_id: Some(i64::from(rp.label_id)),
                floor_id: rp.floor_id,
                is_underground: rp.is_underground,
                category: rp.category,
                icon_url: rp.icon_url,
                ..Default::default()
            });
        }
        let loaded_idx = self.local_catalog.get_loaded_index(map_id)?;
        let loaded_tree = self.local_catalog.get_loaded_tree(map_id);
        let cp = pin_id.parse::<u64>().ok().and_then(|id| loaded_idx.get_by_id(id))?;
        let cat = loaded_tree
            .as_ref()
            .and_then(|t| t.lookup_name(cp.label_id))
            .unwrap_or("")
            .to_owned();
        Some(NavPin {
            id: pin_id.to_owned(),
            map_id,
            lat: f64::from(cp.lat),
            lng: f64::from(cp.lng),
            name: if cat.is_empty() {
                format!("#{pin_id}")
            } else {
                cat.clone()
            },
            label_id: Some(i64::from(cp.label_id)),
            floor_id: (cp.floor_id != 0).then(|| cp.floor_id.to_string()),
            is_underground: cp.is_underground(),
            category: cat,
            ..Default::default()
        })
    }

    fn dispatch_heavy_wm_action(
        self: &Arc<Self>,
        action: gh_hud::world_map::WorldMapAction,
    ) {
        if cfg!(test) || gh_win32::virtual_desktop::active().is_some() {
            self.handle_world_map_action_inner(action);
            return;
        }
        let queued_epoch = self.wm_open_epoch.load(Ordering::Acquire);
        let tx = {
            let mut g = self.wm_action_tx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref existing) = *g {
                existing.clone()
            } else {
                let (tx, rx) = std::sync::mpsc::sync_channel::<(
                    u64,
                    gh_hud::world_map::WorldMapAction,
                )>(128);
                let weak = Arc::downgrade(self);
                if let Ok(handle) = std::thread::Builder::new()
                    .name("gh-wm-action".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        while let Ok((epoch, act)) = rx.recv() {
                            let Some(st) = weak.upgrade() else {
                                break;
                            };
                            if st.wm_open_epoch.load(Ordering::Acquire) != epoch
                                && matches!(
                                    act,
                                    gh_hud::world_map::WorldMapAction::SelectMap(_)
                                        | gh_hud::world_map::WorldMapAction::SelectArea(_)
                                        | gh_hud::world_map::WorldMapAction::SelectPin { .. }
                                        | gh_hud::world_map::WorldMapAction::ClearSelection
                                        | gh_hud::world_map::WorldMapAction::FetchCommunityCatalog { .. }
                                        | gh_hud::world_map::WorldMapAction::PreviewCommunityPack { .. }
                                        | gh_hud::world_map::WorldMapAction::CloseCommunityPreview
                                        | gh_hud::world_map::WorldMapAction::DownloadCommunityPack { .. }
                                )
                            {
                                continue;
                            }
                            st.handle_world_map_action_inner(act);
                        }
                    })
                {
                    *self
                        .wm_action_handle
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                }
                *g = Some(tx.clone());
                tx
            }
        };
        if tx.try_send((queued_epoch, action)).is_err() {
            self.audio.play_cue(AudioCue::Alerts, "warning", false);
        }
    }

    /// Closes the `gh-wm-action` queue and waits up to `timeout` for in-flight actions (such as
    /// pending pin marks or filter edits) to finish before flushing journals on shutdown.
    pub fn drain_wm_action_worker_bounded(&self, timeout: std::time::Duration) {
        let tx_opt = self
            .wm_action_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(tx_opt);
        let handle_opt = self
            .wm_action_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(handle) = handle_opt else {
            return;
        };
        let deadline = Instant::now() + timeout;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }

    fn broadcast_audio_updated(&self, cfg: &AppConfig) {
        self.server.broadcast(
            json!({
                "type": "AUDIO_UPDATED",
                "audio_enabled": cfg.audio_enabled,
                "audio_volume": cfg.audio_volume,
                "audio_cues": cfg.audio_cues.to_json_value(),
            }),
            false,
            false,
        );
    }

    fn broadcast_hotkey_results(&self, res: &Value) {
        let Some(res_obj) = res
            .get("results")
            .and_then(Value::as_object)
            .or_else(|| res.as_object())
        else {
            return;
        };
        for (act, entry) in res_obj {
            if entry.is_object() && entry.get("ok").and_then(Value::as_bool) == Some(true) {
                self.server.broadcast(
                    json!({
                        "type": "HOTKEY_UPDATED",
                        "action": act,
                        "hotkey": entry.get("hotkey").and_then(Value::as_str).unwrap_or(""),
                        "display_name": entry.get("display_name").and_then(Value::as_str).unwrap_or(""),
                    }),
                    false,
                    false,
                );
            }
        }
    }

    pub fn handle_world_map_action(
        self: &Arc<Self>,
        action: gh_hud::world_map::WorldMapAction,
    ) {
        use gh_hud::world_map::WorldMapAction;
        // Keep only lock-free / sub-millisecond UI actions synchronous on `wm_wnd_proc`.
        // Every other action (settings saves, hook reloads, sync resets, route/filter ops,
        // snapshot rebuilds) runs FIFO on `gh-wm-action` so the Win32 UI thread can never hang
        // or report "Not Responding" (tests & virtual desktop still execute synchronously).
        if !matches!(
            action,
            WorldMapAction::Closed
                | WorldMapAction::PreviewAudioVolume(_)
                | WorldMapAction::SetRecordingHotkey(_)
        ) {
            self.dispatch_heavy_wm_action(action);
            return;
        }
        self.handle_world_map_action_inner(action);
    }

    fn handle_world_map_action_inner(
        self: &Arc<Self>,
        action: gh_hud::world_map::WorldMapAction,
    ) {
        use gh_hud::world_map::WorldMapAction;
        let ui_lang = get_language();
        match action {
            WorldMapAction::SelectMap(mid) => {
                if LocalCatalogManager::is_allowed_map_id(mid) {
                    self.wm_selected_map_id.store(mid, Ordering::Release);
                    if mid != 2 {
                        self.wm_selected_area_id.store(0, Ordering::Release);
                    }
                    *self
                        .wm_selected_pin_id
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    self.ensure_world_map_catalog_async(mid);
                    let lang = get_language();
                    self.label_catalog.prefetch_map_locale(mid, Some(&lang));
                    let (pwx, pwy) = self.player_world_xy_for_map(mid);
                    self.prefetch_viewport_tiles_async(mid, pwx, pwy);
                }
            }
            WorldMapAction::SelectArea(aid) => {
                let eff_aid = aid.max(0);
                self.wm_selected_map_id.store(2, Ordering::Release);
                self.wm_selected_area_id.store(eff_aid, Ordering::Release);
                *self
                    .wm_selected_pin_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                self.ensure_world_map_catalog_async(2);
                let lang = get_language();
                self.label_catalog.prefetch_map_locale(2, Some(&lang));
                let center_opt = if eff_aid > 0 {
                    let db = self.maps_db();
                    db.map(2).and_then(|m2| {
                        let mut sx = 0.0f64;
                        let mut sy = 0.0f64;
                        let mut cnt = 0usize;
                        for wp in m2.waypoints.iter().filter(|w| w.area_id == eff_aid) {
                            if wp.x_pos.is_finite() && wp.y_pos.is_finite() {
                                sx += wp.x_pos;
                                sy += wp.y_pos;
                                cnt += 1;
                            }
                        }
                        if cnt > 0 {
                            Some((sx / cnt as f64, sy / cnt as f64))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                if let Some((cx, cy)) = center_opt {
                    self.prefetch_viewport_tiles_async(2, Some(cx), Some(cy));
                } else {
                    let (pwx, pwy) = self.player_world_xy_for_map(2);
                    self.prefetch_viewport_tiles_async(2, pwx, pwy);
                }
            }
            WorldMapAction::ToggleWaypoints => {
                let prev = self.wm_show_waypoints.load(Ordering::Acquire);
                self.wm_show_waypoints.store(!prev, Ordering::Release);
            }
            WorldMapAction::SelectPin { map_id, pin_id } => {
                if !LocalCatalogManager::is_allowed_map_id(map_id) || validate_pin_id(&pin_id).is_err() {
                    return;
                }
                *self
                    .wm_selected_pin_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(pin_id.clone());
                if let Some(np) = self.resolve_world_map_nav_pin(map_id, &pin_id) {
                    self.ensure_guide_for_display(&np, &np, None);
                    self.prefetch_upcoming_guides(&np.id);
                } else if self.guide_fetcher.get_cached(&pin_id, Some(&ui_lang)).is_none()
                    && PinGuideFetcher::is_fetchable_id(&pin_id)
                {
                    let st = Arc::clone(self);
                    let _ = self.guide_fetcher.request(
                        &pin_id,
                        map_id,
                        move |_guide| {
                            st.refresh_world_map_if_open();
                        },
                        Some(&ui_lang),
                    );
                }
            }
            WorldMapAction::ClearSelection => {
                *self
                    .wm_selected_pin_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
            WorldMapAction::TogglePinMark { map_id, pin_id } => {
                if !LocalCatalogManager::is_allowed_map_id(map_id) || validate_pin_id(&pin_id).is_err() {
                    return;
                }
                let pin_mode = self.pin_source_mode();
                let is_browser_live = pin_mode == "browser_live";
                let nav_pin_opt = self.resolve_world_map_nav_pin(map_id, &pin_id);
                let is_wp_or_tp = nav_pin_opt.as_ref().is_some_and(|np| {
                    matches!(np.stop_kind.as_deref(), Some("waypoint" | "teleport"))
                });
                let currently_marked = {
                    let mut j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
                    let acct = j.account_for_pin_id(&pin_id);
                    let pend = j.pending_pin_overrides(&acct, map_id);
                    if let Some(&ov) = pend.get(&pin_id) {
                        ov
                    } else if j.has_baseline_for(&acct, map_id) {
                        j.is_effectively_marked_for(&acct, map_id, &pin_id)
                    } else {
                        let in_journal = j.is_effectively_marked_for(&acct, map_id, &pin_id);
                        drop(j);
                        let radar_marked = self
                            .radar_pins
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                            .filter(|(rmid, _)| *rmid == map_id)
                            .and_then(|(_, list)| list.iter().find(|p| p.id == pin_id))
                            .map(|p| p.marked);
                        let cache_marked = self
                            .foreign_pins_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .find_pin(map_id, &pin_id)
                            .map(|p| p.marked);
                        in_journal
                            || radar_marked.unwrap_or(false)
                            || cache_marked.unwrap_or(false)
                            || (is_browser_live
                                && self
                                    .nav_controller
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .collected_ids
                                    .contains(&pin_id))
                    }
                };
                let op = if currently_marked {
                    PinOpAction::Unmark
                } else {
                    PinOpAction::Mark
                };
                let action_str = if op == PinOpAction::Mark {
                    "mark"
                } else {
                    "unmark"
                };
                let (lock_changed, new_target_opt) = {
                    let mut nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    let had_lock = nav.locked_target_pin().is_some();
                    if op == PinOpAction::Mark {
                        nav.mark_collected(Some(&pin_id));
                        // World Map clicks can mark pins >250 m away from player position.
                        if !nav.collected_ids.contains(&pin_id) {
                            nav.collected_ids.insert(pin_id.clone());
                        }
                    } else {
                        nav.rollback_collected(&pin_id);
                        nav.collected_ids.remove(&pin_id);
                    }
                    let nt = nav.current_target().cloned();
                    (had_lock != nav.locked_target_pin().is_some(), nt)
                };
                if !is_wp_or_tp {
                    let web_sent = is_browser_live
                        && nav_pin_opt
                            .as_ref()
                            .is_some_and(|np| self.broadcast_nav_mark(np, action_str));
                    if web_sent {
                        self.mirror_live_pin_mark(map_id, &pin_id, op == PinOpAction::Mark);
                    } else if pin_mode != "browser_disconnected" {
                        self.record_local_journal_op(map_id, &pin_id, op);
                    }
                }
                if lock_changed {
                    self.broadcast_target_lock_state();
                }
                let section_pushed = self.maybe_notify_route_section_completion();
                if !section_pushed {
                    self.persist_active_route_state();
                    if !self.sync_active_route_progress_update() {
                        self.push_lan_snapshot(true);
                        self.broadcast_active_target_state(false);
                    }
                }
                if let Some(nt) = new_target_opt {
                    self.ensure_guide_for_display(&nt, &nt, None);
                }
                self.audio.play(if op == PinOpAction::Mark { "success" } else { "info" }, false);
            }
            WorldMapAction::TogglePinLock { map_id, pin_id } => {
                if !LocalCatalogManager::is_allowed_map_id(map_id) || validate_pin_id(&pin_id).is_err() {
                    return;
                }
                let already_locked = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .locked_target_pin()
                    .is_some_and(|p| p.id == pin_id);
                let mut changed = false;
                if already_locked {
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear_target_lock();
                    self.nav_flash("hud.flash.unlocked", HudPalette::Info, 2.0, &[]);
                    changed = true;
                } else if let Some(np) = self.resolve_world_map_nav_pin(map_id, &pin_id) {
                    let disp = self.resolve_pin_display_name(&np, &ui_lang);
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .lock_target_pin(np.clone());
                    self.ensure_guide_for_display(&np, &np, None);
                    self.nav_flash(
                        "hud.flash.locked",
                        HudPalette::Info,
                        2.4,
                        &[("name", &disp)],
                    );
                    changed = true;
                }
                if changed {
                    self.broadcast_target_lock_state();
                    self.broadcast_active_target_state(false);
                    self.push_lan_snapshot(true);
                }
            }
            WorldMapAction::NextPinSuggestion { map_id: _, pin_id } => {
                if validate_pin_id(&pin_id).is_err() {
                    return;
                }
                let lang = self.config.read().unwrap_or_else(|e| e.into_inner()).language.clone();
                let st = Arc::clone(self);
                let _ = self.guide_fetcher.next_community_suggestion(
                    &pin_id,
                    move |_guide| {
                        st.refresh_world_map_if_open();
                    },
                    Some(&lang),
                );
            }
            WorldMapAction::OpenGuideVideo(url) => {
                if let Some(safe_url) = safe_verified_guide_video_url(&url) {
                    crate::app_main::open_shell_target(&safe_url);
                }
                return;
            }
            WorldMapAction::ToggleLabel { map_id, label_id } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) && label_id > 0 {
                    let is_live = self.pin_source_mode() == "browser_live";
                    let leaving_foreign = if is_live {
                        !is_official_web_provider(&self.server.active_provider())
                            && !self.is_live_web_filter_overridden(map_id)
                    } else {
                        self.resolve_offline_foreign_provider(map_id).is_some()
                    };
                    let base = if leaving_foreign {
                        Some(std::collections::BTreeSet::new())
                    } else {
                        self.active_hoyolab_live_filters(map_id)
                    };
                    let updated = {
                        let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                        let mut cur = base.unwrap_or_else(|| f.effective_active_labels(map_id));
                        let removed = cur.remove(&label_id);
                        if !removed {
                            cur.insert(label_id);
                        } else {
                            let fk_key = format!("id:{label_id}");
                            let mut fk = f.focus_keys(map_id);
                            if fk.remove(&fk_key) {
                                f.set_focus_keys(map_id, fk.clone());
                                self.nav_controller
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .set_focus_keys(fk);
                            }
                        }
                        let _ = f.set_active_labels(map_id, cur.clone());
                        let _ = f.save_atomic(&self.paths.local_filters_path());
                        cur
                    };
                    if is_live {
                        self.set_live_web_filter_override(map_id, updated);
                    } else {
                        self.local_filters_edited_offline
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(map_id);
                    }
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                    let (lat, lng, cur_mid) = {
                        let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                        gs.last_pos
                            .as_ref()
                            .map(|p| {
                                (
                                    p.get("world_y").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("world_x").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32,
                                )
                            })
                            .unwrap_or((0.0, 0.0, 2))
                    };
                    if cur_mid == map_id && (lat != 0.0 || lng != 0.0) {
                        self.refresh_local_pins_if_needed(map_id, lat, lng);
                    }
                }
            }
            WorldMapAction::ClearFilters { map_id } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) {
                    let is_live = self.pin_source_mode() == "browser_live";
                    let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = f.set_active_labels(map_id, std::collections::BTreeSet::new());
                    f.set_focus_keys(map_id, std::collections::BTreeSet::new());
                    let _ = f.save_atomic(&self.paths.local_filters_path());
                    drop(f);
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_focus_keys(Vec::<String>::new());
                    if is_live {
                        self.set_live_web_filter_override(map_id, std::collections::BTreeSet::new());
                    } else {
                        self.local_filters_edited_offline
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(map_id);
                    }
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                }
            }
            WorldMapAction::SyncFiltersFromWeb { map_id } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) {
                    self.local_filters_edited_offline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&map_id);
                    let (web_labels_opt, web_area_opt) = {
                        let mut guard = self
                            .live_web_filters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if let Some(ref mut st) = *guard {
                            st.local_override_by_map.remove(&map_id);
                            st.updated_at = Instant::now();
                            if is_official_web_provider(&st.provider) {
                                (
                                    st.filters_by_map.get(&map_id).cloned(),
                                    (map_id == 2).then_some(st.active_area_id).flatten(),
                                )
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        }
                    };
                    if let Some(web_labels) = web_labels_opt {
                        let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = f.set_web_synced_labels(map_id, web_labels);
                        let _ = f.save_atomic(&self.paths.local_filters_path());
                    } else {
                        let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                        if f.explicitly_cleared_maps.remove(&map_id) {
                            let _ = f.save_atomic(&self.paths.local_filters_path());
                        }
                    }
                    if let Some(aid) = web_area_opt
                        && map_id == 2
                    {
                        self.wm_selected_area_id.store(aid, Ordering::Release);
                    }
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                    let (lat, lng, cur_mid) = {
                        let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                        gs.last_pos
                            .as_ref()
                            .map(|p| {
                                (
                                    p.get("world_y").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("world_x").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32,
                                )
                            })
                            .unwrap_or((0.0, 0.0, 2))
                    };
                    if cur_mid == map_id && (lat != 0.0 || lng != 0.0) {
                        self.refresh_local_pins_if_needed(map_id, lat, lng);
                    }
                    self.refresh_world_map_if_open();
                }
            }
            WorldMapAction::ToggleShowMarked => {
                let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                f.show_marked_on_radar = !f.show_marked_on_radar;
                let _ = f.save_atomic(&self.paths.local_filters_path());
                drop(f);
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .filter_gen += 1;
            }
            WorldMapAction::SavePreset { map_id, name } => {
                let live_override = self.active_hoyolab_live_filters(map_id);
                let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                let labels = live_override.unwrap_or_else(|| f.effective_active_labels(map_id));
                f.presets.push(gh_core::local_pins::FilterPreset {
                    name,
                    map_id,
                    label_ids: labels,
                });
                f.sanitize();
                let _ = f.save_atomic(&self.paths.local_filters_path());
            }
            WorldMapAction::ApplyPreset { map_id, name } => {
                let is_live = self.pin_source_mode() == "browser_live";
                let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(p) = f
                    .presets
                    .iter()
                    .find(|p| p.map_id == map_id && p.name == name)
                    .cloned()
                {
                    let preset_labels = p.label_ids.clone();
                    let _ = f.set_active_labels(map_id, p.label_ids);
                    let _ = f.save_atomic(&self.paths.local_filters_path());
                    drop(f);
                    if is_live {
                        self.set_live_web_filter_override(map_id, preset_labels);
                    } else {
                        self.local_filters_edited_offline
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(map_id);
                    }
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                }
            }
            WorldMapAction::DeletePreset { map_id, name } => {
                let mut f = self.local_filters.lock().unwrap_or_else(|e| e.into_inner());
                let before = f.presets.len();
                f.presets.retain(|p| !(p.map_id == map_id && p.name == name));
                if f.presets.len() != before {
                    let _ = f.save_atomic(&self.paths.local_filters_path());
                }
            }
            WorldMapAction::DownloadCatalog { map_id } => {
                self.ensure_world_map_catalog_async(map_id);
            }
            WorldMapAction::SetLanguage(lang) => {
                let _ = self.set_language(&lang);
            }
            WorldMapAction::SetEngineActive(on) => {
                self.set_engine_active(on);
                self.server.broadcast(
                    json!({"type": "ENGINE_STATE_UPDATED", "engine_active": on}),
                    false,
                    false,
                );
            }
            WorldMapAction::QuitApp => {
                self.close_world_map();
                let _ = self.stop_tx.send(true);
                return;
            }
            WorldMapAction::OpenWebMap => {
                let url = match self.server.active_provider().as_str() {
                    "miyoushe" => {
                        "https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2"
                    }
                    "kongying" => "https://v3.yuanshen.site/",
                    "appsample" => "https://genshin-impact-map.appsample.com/",
                    _ => "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2",
                };
                crate::app_main::open_shell_target(url);
            }
            WorldMapAction::SwitchToGame => {
                if !gh_win32::runtime::is_desktop_sandbox_env()
                    && gh_win32::virtual_desktop::active().is_none()
                {
                    if let Some(game_hwnd) = WindowFinder::find_game_window_any_state(&WINDOW_TITLES)
                    {
                        let _ = WindowFinder::focus_window(game_hwnd);
                    } else {
                        self.audio.play("warning", false);
                    }
                }
                return;
            }
            WorldMapAction::ToggleNoBrowserFallback => {
                let (cfg, _, _) = self.mutate_and_save_config(|c| {
                    c.no_browser_fallback_enabled = !c.no_browser_fallback_enabled;
                });
                if cfg.no_browser_fallback_enabled {
                    let (lat, lng, cur_mid) = {
                        let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                        gs.last_pos
                            .as_ref()
                            .map(|p| {
                                (
                                    p.get("world_y").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("world_x").and_then(Value::as_f64).unwrap_or(0.0),
                                    p.get("map_id").and_then(Value::as_i64).unwrap_or(2) as i32,
                                )
                            })
                            .unwrap_or((0.0, 0.0, 2))
                    };
                    self.local_pin_feed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .filter_gen += 1;
                    if lat != 0.0 || lng != 0.0 {
                        self.refresh_local_pins_if_needed(cur_mid, lat, lng);
                    }
                } else if self.pin_source_mode() == "browser_disconnected" {
                    self.nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_pins(Vec::new(), true, None);
                }
            }
            WorldMapAction::ToggleAutoSync => {
                let (cfg, _, _) = self.mutate_and_save_config(|c| {
                    c.auto_sync_m = !c.auto_sync_m;
                });
                if !cfg.auto_sync_m {
                    self.state_machine
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reset();
                }
                self.server.broadcast(
                    json!({
                        "type": "AUTO_SYNC_UPDATED",
                        "enabled": cfg.auto_sync_m,
                        "auto_sync_m": cfg.auto_sync_m,
                    }),
                    false,
                    false,
                );
            }
            WorldMapAction::ToggleMinimap360 => {
                let (cfg, _, _) = self.mutate_and_save_config(|c| {
                    c.minimap_tracking = !c.minimap_tracking;
                });
                if !cfg.minimap_tracking {
                    self.stop_guide_video(true, true);
                    self.pause_minimap_tracker("disabled");
                    self.nav_hud.hide();
                    self.hide_radar();
                }
                self.server.broadcast(
                    json!({
                        "type": "MINIMAP_TRACKING_UPDATED",
                        "enabled": cfg.minimap_tracking,
                        "minimap_tracking": cfg.minimap_tracking,
                    }),
                    false,
                    false,
                );
            }
            WorldMapAction::ToggleMiniHud => {
                let next = !self.config.read().unwrap_or_else(|e| e.into_inner()).nav_hud_enabled;
                if let Ok(res) = self.set_nav_hud(&json!({ "enabled": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
                self.refresh_tray_state();
            }
            WorldMapAction::CycleHudPosition => {
                let cur = self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .nav_hud_position
                    .clone();
                let modes = gh_hud::POSITION_MODES;
                let idx = modes.iter().position(|m| *m == cur.as_str()).unwrap_or(0);
                let next = modes[(idx + 1) % modes.len()];
                if let Ok(res) = self.set_nav_hud(&json!({ "position": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::EditHudLayout => {
                if let Ok(res) = self.set_nav_hud(&json!({ "edit_mode": "toggle" })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::ToggleGuideCard => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .nav_hud_guide_video_enabled;
                if let Ok(res) = self.set_nav_hud(&json!({ "guide_video_enabled": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
                if next {
                    self.on_guide_video_switched_on();
                } else {
                    self.stop_guide_video(true, true);
                }
            }
            WorldMapAction::CycleGuideZoom => {
                let cur = self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .nav_hud_guide_zoom_mode
                    .clone();
                let next = match cur.as_str() {
                    "cycle" => "compact",
                    "compact" => "large",
                    _ => "cycle",
                };
                if let Ok(res) = self.set_nav_hud(&json!({ "guide_zoom_mode": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::SetGuideSource(src) => {
                let norm = src.trim().to_ascii_lowercase();
                if !VALID_GUIDE_SOURCES.contains(&norm.as_str()) {
                    return;
                }
                if let Ok(res) = self.set_nav_hud(&json!({ "guide_source": norm })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
                if self.nav_hud.is_guide_open() {
                    let cur_pin = self
                        .nav_controller
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .current_target()
                        .cloned();
                    self.ensure_guide(cur_pin.as_ref());
                }
                if let Some(sel_id) = self
                    .wm_selected_pin_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    let sel_mid = self.wm_selected_map_id.load(Ordering::Acquire);
                    if let Some(np) = self.resolve_world_map_nav_pin(sel_mid, &sel_id) {
                        self.ensure_guide_for_display(&np, &np, None);
                    }
                }
                self.refresh_world_map_if_open();
            }
            WorldMapAction::CycleMmapMode => {
                let cur = self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .mmap_overlay_mode
                    .clone();
                let next = match cur.as_str() {
                    "full" => "minimal",
                    "minimal" => "off",
                    _ => "full",
                };
                if let Ok(res) = self.set_nav_hud(&json!({ "mmap_overlay_mode": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::ToggleCaptureVisible => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .nav_hud_capture_visible;
                if let Ok(res) = self.set_nav_hud(&json!({ "capture_visible": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::ToggleCombatAutoFade => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .combat_auto_fade;
                if let Ok(res) = self.set_nav_hud(&json!({ "combat_auto_fade": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::ToggleVideoFollow => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .video_follow_enabled;
                if let Ok(res) = self.set_nav_hud(&json!({ "video_follow_enabled": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::ToggleLiveRadar => {
                self.handle_radar_toggle_hotkey();
                self.refresh_tray_state();
            }
            WorldMapAction::RadarZoomStep(delta) => {
                let cur = self.config.read().unwrap_or_else(|e| e.into_inner()).radar_zoom;
                let next = (cur + f64::from(delta) * 0.2).clamp(-2.5, 1.5);
                if let Ok(res) = self.set_radar(&json!({ "radar_zoom": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("RADAR_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::RadarOpacityStep(delta) => {
                let cur = self.config.read().unwrap_or_else(|e| e.into_inner()).radar_opacity;
                let next = (cur + f64::from(delta) * 0.05).clamp(0.2, 1.0);
                if let Ok(res) = self.set_radar(&json!({ "radar_opacity": next })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("RADAR_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
            }
            WorldMapAction::LaunchBorderless => {
                let _ = crate::callbacks::AppServerCallbacks::new(Arc::clone(self))
                    .on_launch_borderless(&json!({}));
                return;
            }
            WorldMapAction::CheckAppUpdate => {
                let phase = self.updater.phase();
                if matches!(
                    phase,
                    crate::updater::UpdatePhase::Idle
                        | crate::updater::UpdatePhase::UpToDate
                        | crate::updater::UpdatePhase::Error
                ) {
                    self.world_map.push_toast(
                        t_lang("ui.wm.toast.update_checking", Some(&ui_lang), &[]),
                        [0x38, 0xBD, 0xF8, 0xFF],
                    );
                }
                self.handle_update_action_click();
            }
            WorldMapAction::ToggleAutostart => {
                let cur = self.autostart_status();
                if !cur.supported {
                    self.world_map.push_toast(
                        t_lang("ui.wm.toast.autostart_unsupported", Some(&ui_lang), &[]),
                        [0x38, 0xBD, 0xF8, 0xFF],
                    );
                } else {
                    match self.set_autostart(!cur.enabled) {
                        Ok(st) if st.supported => {
                            let key = if st.enabled {
                                "ui.wm.toast.autostart_on"
                            } else {
                                "ui.wm.toast.autostart_off"
                            };
                            self.world_map.push_toast(
                                t_lang(key, Some(&ui_lang), &[]),
                                [0x4D, 0xE2, 0x8F, 0xFF],
                            );
                        }
                        Ok(_) => {
                            self.world_map.push_toast(
                                t_lang("ui.wm.toast.autostart_unsupported", Some(&ui_lang), &[]),
                                [0x38, 0xBD, 0xF8, 0xFF],
                            );
                        }
                        Err(e) => {
                            self.world_map
                                .push_toast(e.to_string(), [0xF5, 0x9E, 0x0B, 0xFF]);
                        }
                    }
                }
            }
            WorldMapAction::SyncMapData => {
                self.world_map
                    .push_toast(t_lang("ui.wm.toast.map_syncing", Some(&ui_lang), &[]), [0x38, 0xBD, 0xF8, 0xFF]);
                let _ = self.handle_app_update_command(&json!({ "action": "sync_map_data" }));
            }
            WorldMapAction::ToggleLanCompanion => {
                let _ = crate::callbacks::AppServerCallbacks::new(Arc::clone(self))
                    .on_lan_companion(&json!({ "action": "toggle" }));
            }
            WorldMapAction::ResetLayout => {
                if let Ok(res) = self.set_nav_hud(&json!({ "position": "under_minimap", "custom_pos": Value::Null })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
                if let Ok(res) = self.set_radar(&json!({
                    "radar_rect": Value::Null,
                    "radar_zoom": gh_core::config::DEFAULT_RADAR_ZOOM,
                    "radar_opacity": gh_core::config::DEFAULT_RADAR_OPACITY,
                })) {
                    let mut m = res.as_object().cloned().unwrap_or_default();
                    m.insert("type".to_owned(), Value::String("RADAR_UPDATED".to_owned()));
                    self.server.broadcast(Value::Object(m), false, false);
                }
                self.world_map
                    .push_toast(t_lang("ui.wm.toast.layout_reset", Some(&ui_lang), &[]), [0x4D, 0xE2, 0x8F, 0xFF]);
            }
            WorldMapAction::ToggleAudioMaster => {
                let (cfg, _, _) = self.mutate_and_save_config(|c| {
                    c.audio_enabled = !c.audio_enabled;
                });
                self.audio.set_enabled(cfg.audio_enabled);
                self.audio.set_volume(cfg.audio_volume);
                self.broadcast_audio_updated(&cfg);
            }
            WorldMapAction::PreviewAudioVolume(vol) => {
                let clamped = vol.clamp(0, 100);
                {
                    let mut cfg = self.config.write().unwrap_or_else(|e| e.into_inner());
                    cfg.audio_volume = clamped;
                }
                self.audio.set_volume(clamped);
                if self.world_map.is_open() {
                    let patched = {
                        let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                        wr.last_snapshot.as_mut().map(|snap| {
                            snap.audio_volume = clamped;
                            snap.snapshot_rev =
                                self.wm_snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
                            snap.clone()
                        })
                    };
                    if let Some(snap) = patched {
                        self.world_map.update_snapshot(snap);
                    } else {
                        self.refresh_world_map_if_open();
                    }
                }
                return;
            }
            WorldMapAction::SetAudioVolume(vol) => {
                let clamped = vol.clamp(0, 100);
                let (cfg, _, _) = self.mutate_and_save_config(|c| {
                    c.audio_volume = clamped;
                });
                self.audio.set_volume(clamped);
                self.broadcast_audio_updated(&cfg);
            }
            WorldMapAction::TestSound => {
                self.audio.play("success", true);
            }
            WorldMapAction::ToggleAudioCue(cue) => {
                let (cfg, _, _) = self.mutate_and_save_config(|c| match cue {
                    "success" => c.audio_cues.pin_mark = !c.audio_cues.pin_mark,
                    "info" => c.audio_cues.map_sync = !c.audio_cues.map_sync,
                    "warning" => c.audio_cues.alerts = !c.audio_cues.alerts,
                    "arrive" => c.audio_cues.nav = !c.audio_cues.nav,
                    _ => {}
                });
                self.audio.set_cues(cfg.audio_cues);
                self.broadcast_audio_updated(&cfg);
            }
            WorldMapAction::SetRecordingHotkey(active) => {
                self.hotkey_mgr.set_recording_bypass(active);
                return;
            }
            WorldMapAction::SetHotkey { action, binding } => {
                if let Ok(res) = self.set_hotkeys(&json!({ "action": action, "hotkey": binding })) {
                    self.broadcast_hotkey_results(&res);
                }
            }
            WorldMapAction::ResetHotkeys => {
                let defaults = AppConfig::default();
                let mut obj = serde_json::Map::new();
                for act in gh_net::sync_server::HOTKEY_ACTIONS {
                    obj.insert(
                        format!("hotkey_{act}"),
                        Value::String(get_hotkey_field(&defaults, act)),
                    );
                }
                if let Ok(res) = self.set_hotkeys(&Value::Object(obj)) {
                    self.broadcast_hotkey_results(&res);
                }
            }
            WorldMapAction::SaveActiveRoute => {
                let doc_opt = {
                    let nav = self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                    nav.active_route_doc().map(|(d, _)| d.clone())
                };
                if let Some(doc) = doc_opt
                    && save_route_to_library(&self.paths.routes_dir(), &doc).is_ok()
                {
                    let fname = doc.suggested_filename();
                    {
                        let mut rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                        rs.active_library_filename = Some(fname.clone());
                        rs.active_route_key = Some(fname);
                    }
                    self.invalidate_wm_disk_meta_cache();
                    self.world_map
                        .push_toast(t_lang("ui.wm.routes.save_ok", Some(&ui_lang), &[]), [0x4D, 0xE2, 0x8F, 0xFF]);
                    self.audio.play_cue(AudioCue::PinMark, "success", false);
                }
            }
            WorldMapAction::ToggleCommSkipMarked => {
                let prev = self.wm_comm_skip_marked.load(Ordering::Acquire);
                self.wm_comm_skip_marked.store(!prev, Ordering::Release);
            }
            WorldMapAction::RoutePrev => {
                self.handle_route_prev_hotkey();
            }
            WorldMapAction::RouteNext => {
                self.handle_route_next_hotkey();
            }
            WorldMapAction::RouteClear => {
                self.handle_route_stop_hotkey();
            }
            WorldMapAction::ResetActiveRoute => {
                let _ = self.handle_route_command(&json!({ "action": "reset" }));
                self.invalidate_wm_disk_meta_cache();
            }
            WorldMapAction::ResetRouteSection(idx) => {
                let _ = self.handle_route_command(&json!({
                    "action": "reset_section",
                    "section_index": idx,
                }));
                self.invalidate_wm_disk_meta_cache();
            }
            WorldMapAction::SelectRouteSection(idx) => {
                let _ = self.handle_route_command(&json!({
                    "action": "section",
                    "section_index": idx,
                }));
            }
            WorldMapAction::SetRouteSectionsEnabled(disabled) => {
                let _ = self.handle_route_command(&json!({
                    "action": "set_sections_enabled",
                    "disabled_indices": disabled,
                }));
            }
            WorldMapAction::ExportActiveRoute { only_enabled } => {
                if let Ok(resp) = self.handle_route_command(&json!({
                    "action": "export",
                    "only_enabled": only_enabled,
                })) {
                    let fname = resp
                        .get("filename")
                        .and_then(Value::as_str)
                        .unwrap_or("route.ghroute.json")
                        .to_owned();
                    let doc_val = resp.get("doc").cloned().unwrap_or(Value::Null);
                    let st = Arc::clone(self);
                    let hwnd_owner = self.world_map.hwnd_raw();
                    let title = t_lang("ui.wm.routes.export_btn", Some(&get_language()), &[]);
                    let _ = std::thread::Builder::new()
                        .name("gh-wm-route-export".to_owned())
                        .spawn(move || {
                            gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                            let target_opt = gh_win32::file_dialog::save_route_json_dialog(
                                &fname,
                                &title,
                                hwnd_owner,
                            );
                            let Some(out_path) = target_opt else {
                                return;
                            };
                            match serde_json::to_vec_pretty(&doc_val)
                                .map_err(|e| e.to_string())
                                .and_then(|bytes| {
                                    gh_core::atomic_io::write_bytes_atomic(&out_path, &bytes)
                                        .map_err(|e| e.to_string())
                                }) {
                                Ok(()) => {
                                    let shown = out_path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or(fname);
                                    let msg = t_lang(
                                        "ui.wm.routes.export_ok",
                                        Some(&get_language()),
                                        &[("file", &shown)],
                                    );
                                    st.wm_routes
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .route_export_status = Some(msg.clone());
                                    st.world_map.push_toast(msg, [0x4D, 0xE2, 0x8F, 0xFF]);
                                    st.audio.play_cue(AudioCue::PinMark, "success", false);
                                }
                                Err(err) => {
                                    st.wm_routes
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .comm_download_error = Some(err);
                                    st.audio.play_cue(AudioCue::Alerts, "warning", false);
                                }
                            }
                            st.refresh_world_map_if_open();
                        });
                }
            }
            WorldMapAction::ImportRouteFiles => {
                let st = Arc::clone(self);
                let hwnd_owner = self.world_map.hwnd_raw();
                let title = t_lang("ui.wm.routes.import_files_btn", Some(&get_language()), &[]);
                let _ = std::thread::Builder::new()
                    .name("gh-wm-route-import".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        let Some(paths) =
                            gh_win32::file_dialog::open_route_json_files_dialog(&title, hwnd_owner)
                        else {
                            return;
                        };
                        const MAX_CUMULATIVE_IMPORT_BYTES: usize = 64 * 1024 * 1024;
                        let mut total_bytes = 0usize;
                        let mut truncated = false;
                        let mut items = Vec::new();
                        for p in paths.into_iter().take(200) {
                            let remaining = MAX_CUMULATIVE_IMPORT_BYTES.saturating_sub(total_bytes);
                            if remaining == 0 {
                                truncated = true;
                                break;
                            }
                            let per_file_cap = remaining.min(16 * 1024 * 1024);
                            if let Ok(bytes) =
                                gh_core::atomic_io::read_bytes_no_follow_bounded(&p, per_file_cap)
                            {
                                total_bytes = total_bytes.saturating_add(bytes.len());
                                if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                                    items.push(val);
                                }
                            } else {
                                truncated = true;
                            }
                        }
                        if items.is_empty() {
                            let msg = t_lang("ui.wm.routes.import_empty", Some(&get_language()), &[]);
                            st.wm_routes
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .comm_download_error = Some(msg);
                            st.audio.play_cue(AudioCue::Alerts, "warning", false);
                            st.refresh_world_map_if_open();
                            return;
                        }
                        if truncated {
                            let msg = t_lang("ui.wm.routes.import_limit", Some(&get_language()), &[]);
                            st.wm_routes
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .comm_download_error = Some(msg);
                        }
                        match st.handle_route_command(&json!({
                            "action": "import_multi",
                            "items": items,
                            "save": true,
                            "activate": true,
                        })) {
                            Ok(_) => {
                                st.invalidate_wm_disk_meta_cache();
                                st.switch_world_map_to_active_route_map();
                                st.wm_routes
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .comm_download_error = None;
                                st.audio.play_cue(AudioCue::PinMark, "success", false);
                            }
                            Err(err) => {
                                st.wm_routes
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .comm_download_error = Some(err.to_string());
                                st.audio.play_cue(AudioCue::Alerts, "warning", false);
                            }
                        }
                        st.refresh_world_map_if_open();
                    });
            }
            WorldMapAction::ImportRouteShareUrl(url) => {
                let trimmed = url.trim().to_owned();
                if trimmed.is_empty() {
                    return;
                }
                match parse_hoyolab_route_share_url(&trimmed) {
                    Some((parsed_mid, share_id)) => {
                        self.handle_world_map_action_inner(WorldMapAction::DownloadCommunityPack {
                            source: "hoyolab".to_owned(),
                            pack_id: share_id.clone(),
                            map_id: (parsed_mid > 0).then_some(parsed_mid),
                            title: format!("HoYoLAB {share_id}"),
                            share_url: Some(trimmed),
                            selected_paths: Vec::new(),
                        });
                    }
                    None => {
                        self.wm_routes
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .comm_download_error = Some("Invalid HoYoLAB share URL".to_owned());
                        self.audio.play_cue(AudioCue::Alerts, "warning", false);
                    }
                }
            }
            WorldMapAction::LoadSavedRoute(filename) => {
                if !filename.trim().is_empty() {
                    match self.handle_route_command(&json!({
                        "action": "load_saved",
                        "filename": filename,
                    })) {
                        Ok(_) => {
                            self.switch_world_map_to_active_route_map();
                        }
                        Err(_) => {
                            self.audio.play_cue(AudioCue::Alerts, "warning", false);
                        }
                    }
                }
            }
            WorldMapAction::ResetSavedRoute(filename) => {
                if !filename.trim().is_empty() {
                    let _ = self.handle_route_command(&json!({
                        "action": "reset_saved",
                        "filename": filename,
                    }));
                    self.invalidate_wm_disk_meta_cache();
                }
            }
            WorldMapAction::DeleteSavedRoute(filename) => {
                if !filename.trim().is_empty() {
                    let _ = self.handle_route_command(&json!({
                        "action": "delete_saved",
                        "filename": filename,
                    }));
                    self.invalidate_wm_disk_meta_cache();
                }
            }
            WorldMapAction::OpenRoutesFolder => {
                let _ = self.handle_route_command(&json!({ "action": "open_routes_dir" }));
            }
            WorldMapAction::RefreshSavedRoutes => {
                self.invalidate_wm_disk_meta_cache();
            }
            WorldMapAction::ToggleRouteAutoPass => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .route_auto_pass_farm;
                let _ = self.handle_route_command(&json!({
                    "action": "set_auto_pass",
                    "enabled": next,
                }));
            }
            WorldMapAction::ToggleRouteAutoDetour => {
                let next = !self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .route_auto_detour_nearby;
                let _ = self.handle_route_command(&json!({
                    "action": "set_auto_detour",
                    "enabled": next,
                }));
            }
            WorldMapAction::BuildTspFromVisiblePins { map_id } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) {
                    let snap = self.build_world_map_snapshot(map_id, None);
                    let mut pin_inputs: Vec<RoutePinInput> = Vec::new();
                    let mut first_cat = String::new();
                    let mut multi_cat = false;
                    for p in snap.pins.iter() {
                        if p.marked || snap.excluded_ids.contains(&p.id) {
                            continue;
                        }
                        if first_cat.is_empty() && !p.category.is_empty() {
                            first_cat = p.category.clone();
                        } else if !p.category.is_empty() && p.category != first_cat {
                            multi_cat = true;
                        }
                        pin_inputs.push(RoutePinInput {
                            id: p.id.clone(),
                            lat: p.lat,
                            lng: p.lng,
                            name: if p.category.is_empty() {
                                format!("#{}", p.id)
                            } else {
                                p.category.clone()
                            },
                            note: String::new(),
                            label_id: p.label_id,
                            floor_id: p.floor_id.clone(),
                            floor_name: String::new(),
                            is_underground: p.is_underground,
                            img_url: String::new(),
                            icon_url: String::new(),
                            is_custom: false,
                        });
                        if pin_inputs.len() >= 250 {
                            break;
                        }
                    }
                    if pin_inputs.is_empty() {
                        self.audio.play_cue(AudioCue::Alerts, "warning", false);
                    } else {
                        let title = if !first_cat.is_empty() && !multi_cat {
                            format!("{} ({})", first_cat, pin_inputs.len())
                        } else {
                            format!("{} ({})", snap.current_map_name, pin_inputs.len())
                        };
                        match self.handle_route_command(&json!({
                            "action": "build_from_pins",
                            "title": title,
                            "map_id": map_id,
                            "provider": "hoyolab",
                            "pins": pin_inputs,
                            "optimize": true,
                            "cluster_by_teleport": true,
                            "max_stops_per_section": 18,
                            "save": true,
                            "activate": true,
                        })) {
                            Ok(_) => {
                                self.invalidate_wm_disk_meta_cache();
                                self.audio.play_cue(AudioCue::PinMark, "success", false);
                            }
                            Err(_) => {
                                self.audio.play_cue(AudioCue::Alerts, "warning", false);
                            }
                        }
                    }
                }
            }
            WorldMapAction::FetchCommunityCatalog {
                category,
                map_id,
                query,
                offset,
                refresh,
            } => {
                let seq = {
                    let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                    wr.catalog_seq = wr.catalog_seq.wrapping_add(1);
                    wr.comm_loading = true;
                    wr.comm_error = None;
                    if offset == 0 {
                        wr.comm_packs.clear();
                        wr.comm_total_count = 0;
                        wr.comm_has_more = false;
                        wr.comm_search_hint = None;
                    }
                    wr.catalog_seq
                };
                let st = Arc::clone(self);
                let lang = get_language();
                let _ = std::thread::Builder::new()
                    .name("gh-wm-comm-cat".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        let res = fetch_community_catalog(
                            &st.paths.cache_dir,
                            &CommunityCatalogRequest {
                                source: String::new(),
                                category,
                                map_id,
                                lang,
                                query,
                                refresh,
                                offset,
                                limit: 20,
                            },
                        );
                        {
                            let mut wr = st.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                            if wr.catalog_seq != seq {
                                return;
                            }
                            wr.comm_loading = false;
                            match res {
                                Ok(resp) => {
                                    let rows: Vec<gh_hud::world_map::CommunityPackRow> = resp
                                        .packs
                                        .into_iter()
                                        .map(|p| gh_hud::world_map::CommunityPackRow {
                                            pack_id: p.pack_id,
                                            source: p.source,
                                            category: p.category,
                                            title: p.title,
                                            subtitle: p.subtitle,
                                            map_id: p.map_id,
                                            section_hint: p.section_hint,
                                            share_url: p.share_url,
                                            cached: p.cached,
                                            has_branches: p.has_branches,
                                        })
                                        .collect();
                                    if offset == 0 {
                                        wr.comm_packs = rows;
                                    } else {
                                        for row in rows {
                                            if !wr.comm_packs.iter().any(|x| {
                                                x.source == row.source && x.pack_id == row.pack_id
                                            }) {
                                                wr.comm_packs.push(row);
                                            }
                                        }
                                    }
                                    wr.comm_total_count = resp.total_count;
                                    wr.comm_has_more = resp.has_more;
                                    wr.comm_search_hint = resp.search_hint;
                                    if wr.comm_packs.is_empty() {
                                        let errs: Vec<String> = [resp.hoyolab_error, resp.repo_error]
                                            .into_iter()
                                            .flatten()
                                            .filter(|s| !s.trim().is_empty())
                                            .collect();
                                        if !errs.is_empty() {
                                            wr.comm_error = Some(errs.join(" · "));
                                        }
                                    }
                                }
                                Err(err) => {
                                    wr.comm_error = Some(err.to_string());
                                }
                            }
                        }
                        st.refresh_world_map_if_open();
                    });
            }
            WorldMapAction::PreviewCommunityPack {
                source,
                pack_id,
                map_id,
            } => {
                let seq = {
                    let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                    wr.preview_seq = wr.preview_seq.wrapping_add(1);
                    wr.comm_preview_loading = true;
                    wr.comm_preview = None;
        wr.cached_hotkeys = None;
                    wr.comm_preview_error = None;
                    wr.preview_seq
                };
                let st = Arc::clone(self);
                let lang = get_language();
                let _ = std::thread::Builder::new()
                    .name("gh-wm-comm-prev".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        let maps_db = st.maps_db();
                        let res = preview_community_pack_with_db(
                            &st.paths.cache_dir,
                            &CommunityPreviewRequest {
                                source,
                                pack_id,
                                map_id,
                                lang,
                                refresh: false,
                            },
                            Some(&maps_db),
                        );
                        {
                            let mut wr = st.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                            if wr.preview_seq != seq {
                                return;
                            }
                            wr.comm_preview_loading = false;
                            match res {
                                Ok(prev) => {
                                    wr.comm_preview =
                                        Some(gh_hud::world_map::CommunityPreviewUiData {
                                            pack_id: prev.pack_id,
                                            source: prev.source,
                                            title: prev.title,
                                            map_id: prev.map_id,
                                            branches: prev
                                                .branches
                                                .into_iter()
                                                .map(|b| {
                                                    gh_hud::world_map::CommunityPreviewBranchRow {
                                                        label: b.label,
                                                        segments: b
                                                            .segments
                                                            .into_iter()
                                                            .map(|s| {
                                                                gh_hud::world_map::CommunityPreviewSegRow {
                                                                    rel_path: s.rel_path,
                                                                    label: s.label,
                                                                    spot_count_hint: s
                                                                        .spot_count_hint,
                                                                    default_selected: s
                                                                        .default_selected,
                                                                }
                                                            })
                                                            .collect(),
                                                    }
                                                })
                                                .collect(),
                                        });
                                }
                                Err(err) => {
                                    wr.comm_preview_error = Some(err.to_string());
                                }
                            }
                        }
                        st.refresh_world_map_if_open();
                    });
            }
            WorldMapAction::CloseCommunityPreview => {
                let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                wr.preview_seq = wr.preview_seq.wrapping_add(1);
                wr.comm_preview_loading = false;
                wr.comm_preview = None;
        wr.cached_hotkeys = None;
                wr.comm_preview_error = None;
            }
            WorldMapAction::DownloadCommunityPack {
                source,
                pack_id,
                map_id,
                title,
                share_url,
                selected_paths,
            } => {
                {
                    let mut wr = self.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                    if wr.comm_download_title.is_some() {
                        return;
                    }
                    wr.comm_download_title = Some(title.clone());
                    wr.comm_download_done = 0;
                    wr.comm_download_total = selected_paths.len().max(1);
                    wr.comm_download_error = None;
                }
                let skip_marked = self.wm_comm_skip_marked.load(Ordering::Acquire);
                let exclude_pin_ids: Vec<i64> = if source == "hoyolab" && skip_marked {
                    let eff_mid = map_id.unwrap_or_else(|| {
                        self.wm_selected_map_id.load(Ordering::Acquire).max(2)
                    });
                    let mut j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
                    let acct = j.active_account().clone();
                    j.effective_marked_arcs(&acct, eff_mid)
                        .1
                        .iter()
                        .filter_map(|&id| i64::try_from(id).ok())
                        .filter(|&id| id > 0)
                        .collect()
                } else {
                    Vec::new()
                };
                let job_id = format!("wm_dl_{}", Self::current_epoch_ms());
                let done_flag = Arc::new(AtomicBool::new(false));
                let st_prog = Arc::clone(self);
                let job_id_prog = job_id.clone();
                let done_prog = Arc::clone(&done_flag);
                let _ = std::thread::Builder::new()
                    .name("gh-wm-comm-prog".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        let mut last_pair = (usize::MAX, usize::MAX);
                        while !done_prog.load(Ordering::Acquire) {
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            if done_prog.load(Ordering::Acquire) {
                                break;
                            }
                            let reg = {
                                let rs = st_prog
                                    .route_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                Arc::clone(&rs.download_progress)
                            };
                            let prog = reg
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .get(&job_id_prog)
                                .cloned();
                            if let Some(p) = prog {
                                let pair = (p.done, p.total.max(1));
                                if pair != last_pair {
                                    last_pair = pair;
                                    {
                                        let mut wr = st_prog
                                            .wm_routes
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        if wr.comm_download_title.is_some() {
                                            wr.comm_download_done = pair.0;
                                            wr.comm_download_total = pair.1;
                                        }
                                    }
                                    st_prog.refresh_world_map_if_open();
                                }
                            }
                        }
                    });
                let st = Arc::clone(self);
                let lang = get_language();
                let _ = std::thread::Builder::new()
                    .name("gh-wm-comm-dl".to_owned())
                    .spawn(move || {
                        gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                        let res = st.handle_route_command(&json!({
                            "action": "community_download",
                            "source": source,
                            "pack_id": pack_id,
                            "map_id": map_id,
                            "lang": lang,
                            "title": title,
                            "share_url": share_url,
                            "selected_paths": selected_paths,
                            "exclude_pin_ids": exclude_pin_ids,
                            "job_id": job_id,
                            "save": true,
                            "activate": true,
                        }));
                        done_flag.store(true, Ordering::Release);
                        let ok = res.is_ok();
                        {
                            let mut wr = st.wm_routes.lock().unwrap_or_else(|e| e.into_inner());
                            wr.comm_download_title = None;
                            wr.comm_download_done = 0;
                            wr.comm_download_total = 0;
                            match res {
                                Ok(_) => {
                                    wr.comm_download_error = None;
                                    wr.comm_preview = None;
        wr.cached_hotkeys = None;
                                    wr.comm_preview_error = None;
                                    for p in &mut wr.comm_packs {
                                        if p.source == source && p.pack_id == pack_id {
                                            p.cached = true;
                                        }
                                    }
                                }
                                Err(err) => {
                                    wr.comm_download_error = Some(err.to_string());
                                }
                            }
                        }
                        if ok {
                            st.invalidate_wm_disk_meta_cache();
                            st.switch_world_map_to_active_route_map();
                            st.audio.play_cue(AudioCue::PinMark, "success", false);
                        } else {
                            st.audio.play_cue(AudioCue::Alerts, "warning", false);
                        }
                        st.refresh_world_map_if_open();
                    });
            }
            WorldMapAction::ClearPendingSync => {
                let encoded = {
                    let mut j = self.sync_journal.lock().unwrap_or_else(|e| e.into_inner());
                    j.clear_pending_ops();
                    j.serialize_disk_bytes().ok()
                };
                if let Some(bytes) = encoded {
                    let _ = self.persist_sync_journal_bytes_sync(bytes);
                }
                self.local_pin_feed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .journal_gen += 1;
            }
            WorldMapAction::UnlockTarget => {
                self.handle_nav_unlock_hotkey();
            }
            WorldMapAction::ToggleFocusLabel { map_id, label_id } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) && label_id > 0 {
                    let is_live = self.pin_source_mode() == "browser_live";
                    let leaving_foreign = if is_live {
                        !is_official_web_provider(&self.server.active_provider())
                            && !self.is_live_web_filter_overridden(map_id)
                    } else {
                        self.resolve_offline_foreign_provider(map_id).is_some()
                    };
                    let key = format!("id:{label_id}");
                    let (added, next_focus_set) = {
                        let mut nav =
                            self.nav_controller.lock().unwrap_or_else(|e| e.into_inner());
                        let mut next: HashSet<String> = (*nav.focus_keys_arc()).clone();
                        let did_add = if next.contains(&key) {
                            next.remove(&key);
                            false
                        } else {
                            next.insert(key);
                            true
                        };
                        let _ = nav.set_focus_keys(next.clone());
                        let bset: std::collections::BTreeSet<String> = next.into_iter().collect();
                        (did_add, bset)
                    };
                    let live_base = if leaving_foreign {
                        Some(std::collections::BTreeSet::new())
                    } else {
                        self.active_hoyolab_live_filters(map_id)
                    };
                    {
                        let mut f = self
                            .local_filters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        f.set_focus_keys(map_id, next_focus_set);
                        let mut dirty_filter = false;
                        let mut updated_labels: Option<std::collections::BTreeSet<u32>> = None;
                        if added {
                            let mut cur = live_base
                                .unwrap_or_else(|| f.effective_active_labels(map_id));
                            if cur.insert(label_id) || leaving_foreign {
                                let _ = f.set_active_labels(map_id, cur.clone());
                                updated_labels = Some(cur);
                                dirty_filter = true;
                            }
                        }
                        let _ = f.save_atomic(&self.paths.local_filters_path());
                        drop(f);
                        if let Some(updated) = updated_labels {
                            if is_live {
                                self.set_live_web_filter_override(map_id, updated);
                            } else {
                                self.local_filters_edited_offline
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(map_id);
                            }
                        }
                        if dirty_filter {
                            self.local_pin_feed
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .filter_gen += 1;
                            let (lat, lng, cur_mid) = {
                                let gs = self.game_state.lock().unwrap_or_else(|e| e.into_inner());
                                gs.last_pos
                                    .as_ref()
                                    .map(|p| {
                                        (
                                            p.get("world_y").and_then(Value::as_f64).unwrap_or(0.0),
                                            p.get("world_x").and_then(Value::as_f64).unwrap_or(0.0),
                                            p.get("map_id").and_then(Value::as_i64).unwrap_or(2)
                                                as i32,
                                        )
                                    })
                                    .unwrap_or((0.0, 0.0, 2))
                            };
                            if cur_mid == map_id && (lat != 0.0 || lng != 0.0) {
                                self.refresh_local_pins_if_needed(map_id, lat, lng);
                            }
                        }
                    }
                    self.broadcast_active_target_state(false);
                    self.push_lan_snapshot(true);
                }
            }
            WorldMapAction::ClearFocusKeys => {
                let changed = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_focus_keys(Vec::<String>::new());
                let mid = self.wm_selected_map_id.load(Ordering::Acquire).max(2);
                {
                    let mut f = self
                        .local_filters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    f.set_focus_keys(mid, std::collections::BTreeSet::new());
                    let _ = f.save_atomic(&self.paths.local_filters_path());
                }
                if changed {
                    self.broadcast_active_target_state(false);
                    self.push_lan_snapshot(true);
                }
            }
            WorldMapAction::SetManualLocation {
                map_id,
                lat,
                lng,
                is_underground,
                floor_id,
                lock_floor,
            } => {
                if LocalCatalogManager::is_allowed_map_id(map_id) {
                    let gid = floor_id
                        .and_then(|fid| self.maps_db().resolve_floor_group_id(map_id, fid));
                    self.clear_floor_cycle();
                    let _ = self.apply_manual_anchor(
                        map_id,
                        lng,
                        lat,
                        is_underground,
                        gid,
                        floor_id,
                        None,
                        lock_floor,
                    );
                }
            }
            WorldMapAction::UnlockManualFloor => {
                let _ = self.clear_manual_floor_lock();
            }
            WorldMapAction::DiagCapture { note } => {
                let res = self.diagnostics.capture_and_create_bundle_with_zip(
                    None,
                    None,
                    "world_map",
                    &note,
                    true,
                    None,
                    "no_browser_ui",
                    None,
                    None,
                    false,
                );
                let ok = matches!(
                    res,
                    Ok(ref b) if b.get("success").and_then(Value::as_bool) != Some(false)
                );
                self.invalidate_wm_disk_meta_cache();
                if ok {
                    self.world_map.push_toast(
                        t_lang("ui.wm.toast.diag_done", Some(&ui_lang), &[]),
                        [0x4D, 0xE2, 0x8F, 0xFF],
                    );
                } else {
                    let err_txt = match res {
                        Ok(ref b) => b
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        Err(ref e) => e.to_string(),
                    };
                    self.world_map.push_toast(
                        t_lang("toast.diagnostic_failed", Some(&ui_lang), &[("error", &err_txt)]),
                        [0xF0, 0x62, 0x62, 0xFF],
                    );
                    self.audio.play_cue(AudioCue::Alerts, "warning", false);
                }
            }
            WorldMapAction::DiagSaveZip { note } => {
                // If the user recently triggered `Alt+F12` in-game (lazy un-zipped folder <10 min),
                // package THAT capture with their note instead of capturing a new desktop frame.
                let recent_unzipped = self.last_diag_bundle_name().filter(|folder| {
                    let dir = self.paths.diagnostics_dir.join(folder);
                    let zip = self.paths.diagnostics_dir.join(format!("{folder}.zip"));
                    !zip.is_file()
                        && std::fs::metadata(&dir)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|mt| mt.elapsed().ok())
                            .is_some_and(|age| age < std::time::Duration::from_secs(600))
                });
                let res = if let Some(ref folder) = recent_unzipped {
                    self.diagnostics.save_user_note_ex(folder, &note, true)
                } else {
                    self.diagnostics.capture_and_create_bundle_with_zip(
                        None,
                        None,
                        "world_map",
                        &note,
                        true,
                        None,
                        "no_browser_ui",
                        None,
                        None,
                        true,
                    )
                };
                let ok = matches!(
                    res,
                    Ok(ref b)
                        if b.get("success").and_then(Value::as_bool) != Some(false)
                            && b.get("ok").and_then(Value::as_bool) != Some(false)
                );
                if ok
                    && let Ok(ref bundle) = res
                    && !cfg!(test)
                    && gh_win32::virtual_desktop::active().is_none()
                {
                    let folder = bundle
                        .get("folder_name")
                        .and_then(Value::as_str)
                        .or(recent_unzipped.as_deref());
                    let _ = self.diagnostics.open_diagnostics_folder(folder);
                }
                self.invalidate_wm_disk_meta_cache();
                if ok {
                    self.world_map.push_toast(
                        t_lang("ui.wm.toast.diag_done", Some(&ui_lang), &[]),
                        [0x4D, 0xE2, 0x8F, 0xFF],
                    );
                } else {
                    let err_txt = match res {
                        Ok(ref b) => b
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        Err(ref e) => e.to_string(),
                    };
                    self.world_map.push_toast(
                        t_lang("toast.diagnostic_failed", Some(&ui_lang), &[("error", &err_txt)]),
                        [0xF0, 0x62, 0x62, 0xFF],
                    );
                    self.audio.play_cue(AudioCue::Alerts, "warning", false);
                }
            }
            WorldMapAction::DiagOpenFolder => {
                let latest = self.last_diag_bundle_name();
                let _ = self.diagnostics.open_diagnostics_folder(latest.as_deref());
            }
            WorldMapAction::Closed => {
                self.close_world_map_and_return_to_game();
                return;
            }
        }
        let needs_meta = self
            .wm_disk_meta_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|(at, _, _, _)| at.elapsed() >= std::time::Duration::from_secs(5));
        if needs_meta && !cfg!(test) && gh_win32::virtual_desktop::active().is_none() {
            self.refresh_wm_disk_meta_async();
        }
        self.refresh_world_map_if_open();
    }

    /// Pre-warms overlapping underground floor PNGs asynchronously around `(world_x, world_y)`
    /// regardless of whether Radar is active so post-M-Map/manual floor checks have overlays ready.
    pub fn prefetch_underground_overlays_around(&self, map_id: i32, world_x: f64, world_y: f64) {
        if !world_x.is_finite() || !world_y.is_finite() {
            return;
        }
        let assets = self.live_assets();
        for rec in assets
            .maps_db
            .find_overlapping_floors(map_id, world_x, world_y, 120.0)
        {
            assets
                .ug_provider
                .prefetch_overlay_async(map_id, Some(rec.group_id), rec.floor_id);
        }
    }

    pub fn prefetch_radar_tiles_around(&self, map_id: i32, world_x: f64, world_y: f64) {
        if !self.radar_active.load(Ordering::Acquire) {
            return;
        }
        let assets = self.live_assets();
        let Some(d2) = assets
            .maps_db
            .map(map_id)
            .and_then(|m| m.detail_v2.as_ref())
        else {
            return;
        };
        let zoom = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .radar_zoom;
        let tz = (zoom.ceil() as i32).clamp(d2.min_zoom, d2.max_zoom);
        let tile_world = 256.0 / 2f64.powi(tz);
        let (tx0, tx1, ty0, ty1) = d2.tile_range_for_world_rect(
            world_x - tile_world,
            world_x + tile_world,
            world_y - tile_world,
            world_y + tile_world,
            tz,
        );
        let mut tiles = Vec::with_capacity(9);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                tiles.push((tz, tx, ty));
            }
        }
        assets.hd_provider.prefetch_color_tiles_async(map_id, &tiles);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_radar_frame(
        &self,
        game_rect: RectI32,
        map_id: i32,
        world_x: f64,
        world_y: f64,
        body_heading: Option<f64>,
        camera_heading: Option<f64>,
        is_underground: bool,
        floor_id: Option<i32>,
        floor_short: String,
        capture_visible: bool,
    ) {
        if !self.radar_active.load(Ordering::Acquire) {
            return;
        }
        let pins_gen = self.radar_pins_gen.load(Ordering::Acquire);
        let legs_gen = self.radar_legs_gen.load(Ordering::Acquire);
        let nav_sig = {
            let nav = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (
                nav.state_generation(),
                nav.collected_ids.len(),
                nav.skipped_ids.len(),
                nav.blacklisted_ids.len(),
            )
        };
        let cached = self
            .radar_overlay_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|c| {
                c.map_id == map_id
                    && c.nav_sig == nav_sig
                    && c.radar_pins_gen == pins_gen
                    && c.legs_gen == legs_gen
            })
            .cloned();

        let (pins, excluded_ids, focus_keys, target, route_anchor, route_legs) =
            if let Some(hit) = cached {
                (
                    hit.pins,
                    hit.excluded_ids,
                    hit.focus_keys,
                    hit.target,
                    hit.route_anchor,
                    hit.route_legs,
                )
            } else {
            let filter_pins = {
                let g = self.radar_pins.lock().unwrap_or_else(|e| e.into_inner());
                match g.as_ref() {
                    Some((mid, list)) if *mid == map_id => Arc::clone(list),
                    _ => Arc::new(Vec::new()),
                }
            };
            let (overlay, nav_sig_after) = {
                let mut nav = self
                    .nav_controller
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let ov = build_radar_route_overlay(&mut nav, map_id, &filter_pins);
                let sig = (
                    nav.state_generation(),
                    nav.collected_ids.len(),
                    nav.skipped_ids.len(),
                    nav.blacklisted_ids.len(),
                );
                (ov, sig)
            };
            let pins = overlay.pins;
            let excluded_ids = overlay.excluded_ids;
            let focus_keys = overlay.focus_keys;
            let target = overlay.target;
            let route_anchor = overlay.route_anchor;
            let (route_legs, legs_gen_used) = match overlay.route_legs {
                Some(legs) => (Arc::new(legs), legs_gen),
                None => {
                    let rs = self.route_state.lock().unwrap_or_else(|e| e.into_inner());
                    let mut legs_out = Vec::with_capacity(rs.legs.len());
                    for (idx, leg) in rs.legs.iter().enumerate() {
                        if let (Some(fl), Some(fg), Some(tl), Some(tg)) = (
                            json_f64(leg.get("from_lat")),
                            json_f64(leg.get("from_lng")),
                            json_f64(leg.get("to_lat")),
                            json_f64(leg.get("to_lng")),
                        ) {
                            legs_out.push(RadarRouteLeg {
                                from_lat: fl,
                                from_lng: fg,
                                to_lat: tl,
                                to_lng: tg,
                                done: json_truthy(leg.get("done"), false),
                                step_index: idx,
                                color: DEFAULT_RADAR_ROUTE_COLOR,
                                emphasized: true,
                            });
                        }
                    }
                    (Arc::new(legs_out), rs.legs_gen)
                }
            };
            *self
                .radar_overlay_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(CachedRadarOverlay {
                map_id,
                nav_sig: nav_sig_after,
                radar_pins_gen: pins_gen,
                legs_gen: legs_gen_used,
                pins: Arc::clone(&pins),
                excluded_ids: Arc::clone(&excluded_ids),
                focus_keys: Arc::clone(&focus_keys),
                target: target.clone(),
                route_anchor: route_anchor.clone(),
                route_legs: Arc::clone(&route_legs),
            });
            (
                pins,
                excluded_ids,
                focus_keys,
                target,
                route_anchor,
                route_legs,
            )
        };
        let edit_hint = self.cached_radar_edit_hint();
        let streamer = self.active_video_follow_streamer();

        if let Ok(guard) = self.radar_map.lock()
            && let Some(ref ctrl) = *guard
        {
            let view_generation = ctrl.active_generation();
            ctrl.update(RadarScene {
                game_rect,
                map_id,
                view_generation,
                world_x,
                world_y,
                vx: 0.0,
                vy: 0.0,
                body_heading,
                camera_heading,
                is_underground,
                group_id: None,
                floor_id,
                floor_short,
                pins,
                excluded_ids,
                focus_keys,
                target,
                route_anchor,
                route_legs,
                streamer,
                capture_visible,
                edit_hint,
            });
        }
    }

    pub fn handle_nav_toggle_hotkey(&self) {
        if !self.engine_active.load(Ordering::Acquire) {
            return;
        }
        let next_enabled = !self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .nav_hud_enabled;
        let Ok(res) = self.set_nav_hud(&json!({"enabled": next_enabled})) else {
            return;
        };
        let final_enabled = res
            .get("nav_hud_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(next_enabled);

        let mut bcast = match res {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        bcast.insert(
            "type".to_owned(),
            Value::String("NAV_HUD_UPDATED".to_owned()),
        );
        self.server.broadcast(Value::Object(bcast), false, false);

        let tracking_off = !self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .minimap_tracking;
        if tracking_off {
            // The Mini-HUD stays hidden either way, and with it the notice it would show itself.
            let rect = self
                .game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rect;
            let title = if final_enabled {
                "toast.hud_shown"
            } else {
                "toast.hud_hidden"
            };
            self.hud_toast.show_toast(
                &t(title, &[]),
                &t("toast.hud_tracking_off.body", &[]),
                ToastKind::Info,
                3500,
                rect,
            );
            self.audio.play_cue(AudioCue::Nav, "info", false);
            return;
        }

        if final_enabled {
            let has_guidance = self
                .nav_controller
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_guidance()
                .is_some();
            if has_guidance && self.nav_hud.hwnd().is_some() {
                self.nav_hud.invalidate_render();
            }
            self.nav_flash("toast.hud_shown", HudPalette::Info, 1.8, &[]);
            self.audio.play_cue(AudioCue::Nav, "info", false);
        } else {
            let rect = self
                .game_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rect;
            self.hud_toast.show_toast(
                &t("toast.hud_hidden", &[]),
                &self.hotkey_mgr.get_display_name("nav_toggle"),
                ToastKind::Info,
                1400,
                rect,
            );
            self.audio.play_cue(AudioCue::Nav, "info", false);
        }
    }

    pub fn on_hud_position_changed(&self, mode: PositionMode, custom_pos: Option<[f64; 2]>) {
        let (cfg_clone, _, _) = self.mutate_and_save_config(|cfg| {
            cfg.nav_hud_position = mode.as_str().to_owned();
            cfg.nav_hud_custom_pos = custom_pos;
        });
        let enabled = cfg_clone.nav_hud_enabled;
        let pos_str = cfg_clone.nav_hud_position;
        self.server.broadcast(
            json!({
                "type": "NAV_HUD_UPDATED",
                "enabled": enabled,
                "position": pos_str,
                "custom_pos": custom_pos,
                "nav_hud_enabled": enabled,
                "nav_hud_position": pos_str,
            }),
            false,
            false,
        );
    }

    pub fn on_hud_scale_changed(&self, scale: f64) {
        let _ = self.mutate_and_save_config(|cfg| cfg.nav_hud_scale = scale);
        self.sync_toast_top_clearance();
    }

    pub fn current_sync_url(&self) -> String {
        format!("http://{}:{}", DEFAULT_SYNC_HOST, self.server.port())
    }
}

#[cfg(test)]
pub fn make_test_state(root: &std::path::Path) -> Arc<AppState> {
    make_test_state_with_cli_ports(root, None, None)
}

#[cfg(test)]
pub fn make_test_state_with_cli_ports(
    root: &std::path::Path,
    cli_port: Option<u16>,
    cli_lan_port: Option<u16>,
) -> Arc<AppState> {
    make_test_state_with_db(root, cli_port, cli_lan_port, None)
}

#[cfg(test)]
pub fn make_test_state_with_db(
    root: &std::path::Path,
    cli_port: Option<u16>,
    cli_lan_port: Option<u16>,
    custom_maps_db: Option<Arc<MultimapDb>>,
) -> Arc<AppState> {
    make_test_state_full(root, cli_port, cli_lan_port, custom_maps_db, None, None, None)
}

#[cfg(test)]
pub fn make_test_state_with_capturer(
    root: &std::path::Path,
    capturer: Arc<dyn FrameCapturer>,
) -> Arc<AppState> {
    make_test_state_full(root, None, None, None, Some(capturer), None, None)
}

/// Test state whose `guide_fetcher` is supplied by the test (e.g. with mocked `fetch_json` /
/// `fetch_bytes` hooks), so Guide-card flows run without network access.
#[cfg(test)]
pub fn make_test_state_with_guide_fetcher(
    root: &std::path::Path,
    guide_fetcher: PinGuideFetcher,
) -> Arc<AppState> {
    make_test_state_full(root, None, None, None, None, Some(guide_fetcher), None)
}

#[cfg(test)]
pub fn make_test_state_with_audio(
    root: &std::path::Path,
    audio: Arc<AudioFeedback>,
) -> Arc<AppState> {
    make_test_state_full(root, None, None, None, None, None, Some(audio))
}

#[cfg(test)]
fn make_test_state_full(
    root: &std::path::Path,
    cli_port: Option<u16>,
    cli_lan_port: Option<u16>,
    custom_maps_db: Option<Arc<MultimapDb>>,
    custom_capturer: Option<Arc<dyn FrameCapturer>>,
    custom_guide_fetcher: Option<PinGuideFetcher>,
    custom_audio: Option<Arc<AudioFeedback>>,
) -> Arc<AppState> {
    use gh_core::paths::RuntimeMode;
    use gh_net::sync_server::SyncServerConfig;
    use std::time::Duration;

    let config_path = root.join("config.json");
    let mut cfg = if config_path.exists() {
        AppConfig::load_or_create(&config_path)
    } else {
        let mut c = AppConfig::default();
        c.hoyolab_sync.auto_check_on_startup = false;
        c.hoyolab_sync.auto_update_mode = "off".to_owned();
        let _ = c.save_to_file(&config_path);
        c
    };
    let disk_ports = (cfg.ws_port, cfg.lan_companion_port);
    if let Some(p) = cli_port
        && p > 0
    {
        cfg.ws_port = p;
    }
    if let Some(lp) = cli_lan_port
        && lp > 0
    {
        cfg.lan_companion_port = lp;
    }

    let paths = AppPaths {
        mode: RuntimeMode::Installed,
        config_path: config_path.clone(),
        diagnostics_dir: root.join("diagnostics"),
        data_dir: root.join("data"),
        tiles_dir: root.join("tiles"),
        ug_overlays_dir: root.join("ug_overlays"),
        cache_dir: root.join("cache"),
        dev_data_dir: None,
    };

    let config = Arc::new(RwLock::new(cfg.clone()));
    let capturer: Arc<dyn FrameCapturer> = custom_capturer
        .unwrap_or_else(|| Arc::new(gh_win32::capture::ScreenCapturer::new(2)));
    let maps_db = custom_maps_db.unwrap_or_else(|| Arc::new(MultimapDb::default()));
    let hd_provider = Arc::new(
        HoyolabHdTileProvider::new(
            Some(paths.tiles_dir.clone()),
            Some(Arc::clone(&maps_db)),
            Duration::from_secs(1),
            true,
            true,
            1,
        )
        .unwrap(),
    );
    let ug_provider = Arc::new(
        UndergroundOverlayProvider::new(
            Some(paths.ug_overlays_dir.clone()),
            Some(Arc::clone(&maps_db)),
            Duration::from_secs(1),
            true,
            true,
            1,
        )
        .unwrap(),
    );

    let lan_companion = Arc::new(LanCompanionServer::new(gh_net::lan_companion::LanCompanionConfig {
        host: "127.0.0.1".to_owned(),
        port: cfg.lan_companion_port,
        advertised_host: Some("127.0.0.1".to_owned()),
        ..Default::default()
    }));
    let server = SyncServer::new(SyncServerConfig {
        port: 0,
        config: cfg.clone(),
        config_path: Some(config_path.clone()),
        diagnostics_dir: Some(paths.diagnostics_dir.clone()),
        lan_companion: Some(Arc::clone(&lan_companion)),
        ..Default::default()
    });

    let game_state = Mutex::new(GameState::default());
    let nav_diag_state = Mutex::new(None);

    let srv_for_bs = server.clone();
    let test_log_buf = crate::log_buffer::LogRingBuffer::default();
    let test_mm_ring = MinimapPreLostRingBuffer::default();
    let test_event_ring = RuntimeEventRing::default();
    let diagnostics = Arc::new(
        DiagnosticManager::new(
            paths.clone(),
            Arc::clone(&capturer),
            None,
            Arc::clone(&config),
            Arc::new(move || srv_for_bs.last_browser_state()),
            Arc::new(|| None),
            Arc::new(|| None),
        )
        .with_log_buffer(test_log_buf)
        .with_minimap_ring(test_mm_ring.clone())
        .with_event_ring(test_event_ring.clone()),
    );

    let test_icons_dir = paths.cache_dir.join("lan_icons");
    let (stop_tx, _stop_rx) = watch::channel(false);

    let test_label_catalog = HoYoLABLabelCatalog::new_offline();

    Arc::new(AppState {
        paths: paths.clone(),
        config_path,
        config,
        config_gen: AtomicU64::new(0),
        cli_port: cli_port.filter(|&p| p > 0),
        cli_lan_port: cli_lan_port.filter(|&lp| lp > 0),
        disk_ports: Mutex::new(disk_ports),
        config_io_lock: Mutex::new(()),
        last_self_saved_mtime: Mutex::new(None),
        engine_active: AtomicBool::new(true),
        engine_wake: tokio::sync::Notify::new(),
        anchor_seq: AtomicU64::new(0),
        engine_sync_chimed_seqs: Mutex::default(),
        game_state,
        game_display_prefs: None,
        nav_diag_state,
        cached_hud_labels: Mutex::new(None),
        nav_controller: Mutex::new(NavigationController::new().with_space_debounce_frames(4)),
        route_state: Mutex::new(RouteState::default()),
        route_publish: Mutex::new(()),
        radar_legs_gen: AtomicU64::new(0),
        nav_mark_confirm: Mutex::new(NavMarkConfirm::default()),
        floor_cycle: Mutex::new(None),
        last_bcast_active_target_sig: Mutex::new(String::new()),
        community_download_active: std::sync::atomic::AtomicUsize::new(0),
        tracker: Mutex::new(None),
        state_machine: Mutex::new(MapScreenStateMachine::with_anchors_path(None)),
        capturer,
        server,
        lan_companion,
        nav_hud: Arc::new(NavMiniHud::new(gh_hud::nav_hud::NavHudConfig {
            screen_offset: gh_hud::layered::OFFSCREEN_TEST_OFFSET,
            ..Default::default()
        })),
        mmap_overlay: Arc::new(MMapOverlayController::new_with_offset(
            gh_hud::layered::OFFSCREEN_TEST_OFFSET,
        )),
        mmap_view: None,
        mmap_registrar: None,
        teleport_intent: crate::teleport_intent::TeleportIntent::new_inline(),
        radar_map: Mutex::new(None),
        radar_active: AtomicBool::new(false),
        radar_pins: Mutex::new(None),
        radar_pins_gen: AtomicU64::new(0),
        foreign_pins_cache: Mutex::new(CachedWebPinsSnapshot::load_from_disk(
            &paths.cache_dir.join(FOREIGN_PINS_CACHE_FILENAME),
        )),
        foreign_pins_cache_gen: AtomicU64::new(0),
        foreign_pins_writer: Mutex::new(None),
        radar_overlay_cache: Mutex::new(None),
        radar_nearby_coverage: Mutex::new(None),
        radar_screen_offset: gh_hud::layered::OFFSCREEN_TEST_OFFSET,
        pin_icon_cache: PinIconCache::new_offline(
            test_icons_dir,
            Arc::new(test_label_catalog.clone()),
            std::time::Duration::from_secs(2),
        ),
        hud_toast: Arc::new(HudToastOverlay::with_screen_offset(
            gh_hud::layered::OFFSCREEN_TEST_OFFSET,
        )),
        audio: custom_audio
            .unwrap_or_else(|| Arc::new(AudioFeedback::with_sink(false, 50, Arc::new(|_| {})))),
        tray: Mutex::new(None),
        hotkey_mgr: Arc::new(UnifiedHotkeyManager::new(false, None)),
        gamepad_mgr: GamepadManager::new(
            gh_core::gamepad::GamepadConfig::default(),
            Arc::new(|_| {}),
        ),
        suppress_ctx: Arc::new(HotkeySuppressContext::new(false)),
        conflict_advisor: Arc::new(HotkeyConflictAdvisor::new()),
        guide_fetcher: custom_guide_fetcher
            .unwrap_or_else(|| PinGuideFetcher::new(Arc::new(get_language))),
        guide_video_state: Mutex::new(GuideVideoRuntimeState::default()),
        video_follow: Mutex::new(VideoFollowRuntime::default()),
        video_overlay: Mutex::new(None),
        video_overlay_active: AtomicBool::new(false),
        video_follow_cmd_seq: AtomicU64::new(initial_video_follow_cmd_seq()),
        kongying_video_index: Arc::new(KongyingVideoIndex::new()),
        label_catalog: test_label_catalog,
        local_catalog: Arc::new(LocalCatalogManager::new(
            paths.cache_dir.clone(),
            true,
        )),
        local_filters: Mutex::new(LocalFilterState::load_or_default(&paths.local_filters_path())),
        local_filters_edited_offline: Mutex::new(std::collections::BTreeSet::new()),
        live_web_filters: Mutex::new(None),
        sync_journal: Mutex::new(
            SyncJournalStore::load_with_backup(&paths.sync_journal_path())
                .map(|(s, _)| s)
                .unwrap_or_else(|_| SyncJournalStore::new()),
        ),
        local_pin_feed: Mutex::new(LocalPinFeedCache::default()),
        world_map: Arc::new(gh_hud::world_map::WorldMapHandle::new()),
        wm_selected_map_id: std::sync::atomic::AtomicI32::new(2),
        wm_selected_area_id: std::sync::atomic::AtomicI32::new(0),
        wm_show_waypoints: AtomicBool::new(true),
        wm_selected_pin_id: Mutex::new(None),
        wm_disk_meta_cache: Mutex::new(None),
        wm_disk_meta_refreshing: AtomicBool::new(false),
        wm_pins_cache: Mutex::new(None),
        wm_snapshot_rev: AtomicU64::new(0),
        wm_refresh_pending: AtomicBool::new(false),
        wm_comm_skip_marked: AtomicBool::new(true),
        wm_open_epoch: AtomicU64::new(0),
        wm_action_tx: Mutex::new(None),
        wm_action_handle: Mutex::new(None),
        autostart_cache: Mutex::new(None),
        wm_last_manual_floor_locked: AtomicBool::new(false),
        sync_journal_writer: Mutex::new(None),
        restored_route_notice_pending: Mutex::new(None),
        wm_routes: Mutex::new(WmRoutesRuntimeState::default()),
        live_assets: Arc::new(RwLock::new(LiveMapAssets {
            locator: None,
            maps_db,
            hd_provider,
            ug_provider,
        })),
        affine_registry: PerMapAffineRegistry::new(),
        minimap_recorder: Mutex::new(None),
        session_recorder: Mutex::new(None),
        minimap_ring: test_mm_ring,
        event_ring: test_event_ring,
        diag_perf: TrackingPerfCounters::default(),
        previous_session: None,
        diagnostics,
        updater: Arc::new(AppUpdater::default()),
        stop_tx,
        start_instant: Instant::now(),
    })
}

pub struct AppRadarAssetSource {
    pub live_assets: Arc<RwLock<LiveMapAssets>>,
    pub icon_cache: PinIconCache,
}

impl RadarAssetSource for AppRadarAssetSource {
    fn maps_db(&self) -> Arc<MultimapDb> {
        Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .maps_db,
        )
    }

    fn tile_generation(&self) -> u64 {
        self.live_assets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .hd_provider
            .tile_generation()
    }

    fn icon_generation(&self) -> u64 {
        self.icon_cache.generation()
    }

    fn get_color_tile_bytes(&self, map_id: i32, zoom: i32, tx: i32, ty: i32) -> Option<Vec<u8>> {
        let hd = Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .hd_provider,
        );
        hd.get_color_tile_bytes(map_id, zoom, tx, ty, Some(true))
    }

    fn prefetch_color_tiles_async(&self, map_id: i32, tiles: &[(i32, i32, i32)]) {
        let hd = Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .hd_provider,
        );
        hd.prefetch_color_tiles_async(map_id, tiles);
    }

    fn get_ug_overlay_bytes(&self, map_id: i32, group_id: i32, floor_id: i32) -> Option<Vec<u8>> {
        use gh_core::traits::UndergroundOverlaySource;
        let ug = Arc::clone(
            &self
                .live_assets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .ug_provider,
        );
        let spec = format!("{group_id}:{floor_id}");
        ug.get_overlay_bytes(map_id, &spec, true)
    }

    fn get_icon_bytes_or_request(&self, map_id: i32, label_id: i32) -> Option<Vec<u8>> {
        if let Some(bytes) = self.icon_cache.get_cached_bytes(map_id, label_id) {
            return Some(bytes);
        }
        self.icon_cache.request_icon_async(map_id, label_id);
        None
    }

    fn get_icon_url_bytes_or_request(&self, url: &str) -> Option<Vec<u8>> {
        if let Some(bytes) = self.icon_cache.get_cached_url_bytes(url) {
            return Some(bytes);
        }
        self.icon_cache.request_url_icon_async(url);
        None
    }

    fn get_marker_ui_asset_or_request(&self, key: &str) -> Option<Vec<u8>> {
        let asset = gh_net::pin_guide::MarkerUiAsset::from_key(key)?;
        if let Some(bytes) = self.icon_cache.get_ui_asset_bytes(asset) {
            return Some(bytes);
        }
        self.icon_cache.request_ui_asset_async(asset);
        None
    }
}

pub(crate) struct RadarRouteOverlayData {
    pub pins: Arc<Vec<RadarPin>>,
    pub excluded_ids: Arc<HashSet<String>>,
    pub focus_keys: Arc<HashSet<String>>,
    pub target: Option<RadarTargetHint>,
    pub route_anchor: Option<RadarTargetHint>,
    pub route_legs: Option<Vec<RadarRouteLeg>>,
}

/// Single-source-of-truth Radar overlay projection built directly from `NavigationController`
/// (shared with Mini-HUD and M-Map Overlay):
/// - Preserves existing sidebar filter pins (`filter_pins`) intact (Mode A).
/// - When an active `RouteDocument` matches `map_id`, emits section-colored `RadarRouteLeg`s
///   (identical edges & colors to M-Map), merges missing uncollected `Collectible` stops into
///   the pin list, and surfaces the active section's suggested `anchor_teleport` waypoint highlight.
///
/// Validates and canonicalizes a guide video URL before handing it to the OS shell.
/// Rejects `javascript:`, `file://`, `http://`, credentials, custom ports, and untrusted hosts.
pub(crate) fn safe_verified_guide_video_url(raw: &str) -> Option<String> {
    gh_net::guide_video::parse_verified_video_url(raw).map(|v| v.canonical_url)
}

pub(crate) fn build_radar_route_overlay(
    nav: &mut NavigationController,
    map_id: i32,
    filter_pins: &Arc<Vec<RadarPin>>,
) -> RadarRouteOverlayData {
    let excluded = nav.excluded_ids_arc();
    let focus_keys = nav.focus_keys_arc();
    let locked_id = nav.locked_target_pin().map(|p| p.id.clone());
    let active_accent = nav
        .active_route_doc()
        .filter(|(doc, _)| doc.map_id == map_id)
        .and_then(|(doc, sec_idx)| doc.sections.get(sec_idx))
        .map(|sec| parse_hex_rgba(&sec.color, 235));

    let target = nav.current_target().map(|p| RadarTargetHint {
        id: p.id.clone(),
        lat: p.lat,
        lng: p.lng,
        is_locked: locked_id.as_deref() == Some(p.id.as_str()),
        is_underground: p.is_underground,
        floor_id: p.floor_id.clone(),
        is_route_stop: p.stop_kind.is_some(),
        accent: p.stop_kind.as_ref().and(active_accent),
    });

    let Some((doc, active_sec_idx)) = nav
        .active_route_doc()
        .filter(|(doc, _)| doc.map_id == map_id)
    else {
        return RadarRouteOverlayData {
            pins: Arc::clone(filter_pins),
            excluded_ids: excluded,
            focus_keys,
            target,
            route_anchor: None,
            route_legs: None,
        };
    };

    let mut legs: Vec<RadarRouteLeg> = Vec::new();
    let mut seen_ids: HashSet<&str> = filter_pins
        .iter()
        .filter(|p| !p.marked)
        .map(|p| p.id.as_str())
        .collect();
    let mut extra_pins: Vec<RadarPin> = Vec::new();
    let mut step_counter = 0usize;
    let continuous_sections = doc.source.provider.eq_ignore_ascii_case("appsample");

    for (si, sec) in doc.sections.iter().enumerate() {
        let emphasized = si == active_sec_idx;
        if sec.disabled && !emphasized {
            continue;
        }
        let color = parse_hex_rgba(&sec.color, if emphasized { 235 } else { 125 });

        if emphasized
            && let Some(ref anchor) = sec.anchor_teleport
            && let Some(first) = sec.stops.first()
            && (anchor.lat - first.lat).hypot(anchor.lng - first.lng) > 12.0
        {
            legs.push(RadarRouteLeg {
                from_lat: anchor.lat,
                from_lng: anchor.lng,
                to_lat: first.lat,
                to_lng: first.lng,
                done: nav.is_route_stop_done_in_section(si, &first.id),
                step_index: step_counter,
                color,
                emphasized: true,
            });
            step_counter += 1;
        }

        if sec.edges.is_empty() {
            for pair in sec.stops.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                legs.push(RadarRouteLeg {
                    from_lat: a.lat,
                    from_lng: a.lng,
                    to_lat: b.lat,
                    to_lng: b.lng,
                    done: nav.is_route_stop_done_in_section(si, &a.id)
                        && nav.is_route_stop_done_in_section(si, &b.id),
                    step_index: step_counter,
                    color,
                    emphasized,
                });
                step_counter += 1;
            }
        } else {
            for &(ai, bi) in &sec.edges {
                if let (Some(a), Some(b)) = (sec.stops.get(ai), sec.stops.get(bi)) {
                    legs.push(RadarRouteLeg {
                        from_lat: a.lat,
                        from_lng: a.lng,
                        to_lat: b.lat,
                        to_lng: b.lng,
                        done: nav.is_route_stop_done_in_section(si, &a.id)
                            && nav.is_route_stop_done_in_section(si, &b.id),
                        step_index: step_counter,
                        color,
                        emphasized,
                    });
                    step_counter += 1;
                }
            }
        }

        if continuous_sections
            && let Some(next_sec) = doc.sections.get(si + 1)
            && let (Some(last_cur), Some(first_next)) =
                (sec.stops.last(), next_sec.stops.first())
            && (last_cur.lat - first_next.lat).hypot(last_cur.lng - first_next.lng) > 1.0
        {
            legs.push(RadarRouteLeg {
                from_lat: last_cur.lat,
                from_lng: last_cur.lng,
                to_lat: first_next.lat,
                to_lng: first_next.lng,
                done: nav.is_route_stop_done_in_section(si, &last_cur.id)
                    && nav.is_route_stop_done_in_section(si + 1, &first_next.id),
                step_index: step_counter,
                color,
                emphasized,
            });
            step_counter += 1;
        }

        for stop in &sec.stops {
            if stop.kind != RouteStopKind::Collectible
                || nav.is_route_stop_done_in_section(si, &stop.id)
                || !seen_ids.insert(stop.id.as_str())
            {
                continue;
            }
            extra_pins.push(RadarPin {
                id: stop.id.clone(),
                lat: stop.lat,
                lng: stop.lng,
                label_id: stop.label_id,
                icon_url: (!stop.icon_url.trim().is_empty()).then(|| stop.icon_url.trim().to_owned()),
                floor_id: stop.floor_id.clone(),
                marked: false,
                is_underground: stop.is_underground,
                icon_sign: if stop.is_underground { 1 } else { 0 },
                z_level: 0,
                category: String::new(),
            });
        }
    }

    let route_anchor = doc.sections.get(active_sec_idx).and_then(|sec| {
        let has_remaining = sec
            .stops
            .iter()
            .any(|s| s.kind == RouteStopKind::Collectible && !nav.is_route_stop_done_in_section(active_sec_idx, &s.id));
        if !has_remaining {
            return None;
        }
        let anchor = sec.anchor_teleport.as_ref()?;
        let already_targeted = target
            .as_ref()
            .is_some_and(|t| (t.lat - anchor.lat).hypot(t.lng - anchor.lng) <= 14.0);
        if already_targeted {
            return None;
        }
        Some(RadarTargetHint {
            id: anchor
                .point_id
                .clone()
                .unwrap_or_else(|| "__route_anchor__".to_owned()),
            lat: anchor.lat,
            lng: anchor.lng,
            is_locked: false,
            is_underground: anchor.is_underground,
            floor_id: anchor.floor_id.clone(),
            is_route_stop: true,
            accent: active_accent,
        })
    });

    let merged_pins = if extra_pins.is_empty() {
        Arc::clone(filter_pins)
    } else {
        let mut combined = Vec::with_capacity(filter_pins.len() + extra_pins.len());
        combined.extend(filter_pins.iter().cloned());
        combined.extend(extra_pins);
        Arc::new(combined)
    };

    RadarRouteOverlayData {
        pins: merged_pins,
        excluded_ids: excluded,
        focus_keys,
        target,
        route_anchor,
        route_legs: Some(legs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    static STATE_TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn set_hotkeys_rebinding_kb_to_mouse_under_read_contention_does_not_deadlock() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_hk_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let state_weak = Arc::downgrade(&state);
        state.hotkey_mgr.set_should_suppress(Some(Arc::new(move |_| {
            state_weak
                .upgrade()
                .map(|st| st.config.read().unwrap_or_else(|e| e.into_inner()).hotkey_suppress_conflicts)
                .unwrap_or(false)
        })));

        {
            let cfg = state.config.read().unwrap().clone();
            for act in HOTKEY_ACTIONS {
                let hk = get_hotkey_field(&cfg, act);
                state
                    .hotkey_mgr
                    .register(act, &hk, Arc::new(|| {}), true, None);
            }
        }
        assert!(state.hotkey_mgr.start());

        let stop_reader = Arc::new(AtomicBool::new(false));
        let reader_ready = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop_reader);
        let reader_ready_tx = Arc::clone(&reader_ready);
        let reader_state = Arc::clone(&state);
        let reader_handle = std::thread::spawn(move || {
            let mut reads = 0usize;
            while !reader_stop.load(Ordering::Acquire) {
                let _suppress = reader_state
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .hotkey_suppress_conflicts;
                let _disp = reader_state.hotkey_mgr.get_display_name("switch");
                reads += 1;
                if reads == 1 {
                    reader_ready_tx.store(true, Ordering::Release);
                }
                if reads.is_multiple_of(64) {
                    std::thread::yield_now();
                }
            }
            reads
        });

        let wait_start = Instant::now();
        while !reader_ready.load(Ordering::Acquire) {
            assert!(
                wait_start.elapsed() < Duration::from_secs(15),
                "reader_handle did not enter read loop within 15s"
            );
            std::thread::yield_now();
        }

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker_handle = std::thread::spawn(move || {
            // Transition all hotkey actions from keyboard -> mouse4 so `need_kb` becomes false
            // and `UnifiedHotkeyManager::update_binding` runs `join_hook_thread` on `gh-kb-hook`.
            let mut to_mouse = Map::new();
            for act in HOTKEY_ACTIONS {
                to_mouse.insert(format!("hotkey_{act}"), json!("mouse4"));
            }
            let r1 = worker_state.set_hotkeys(&Value::Object(to_mouse)).unwrap();
            assert_eq!(r1["ok"], json!(true));

            // Transition back to keyboard (`f9`) and then back to mouse (`mouse5`) under contention.
            let r2 = worker_state
                .set_hotkeys(&json!({"action": "switch", "hotkey": "f9"}))
                .unwrap();
            assert_eq!(r2["ok"], json!(true));
            assert_eq!(r2["results"]["switch"]["hotkey"], json!("f9"));

            let r3 = worker_state
                .set_hotkeys(&json!({"action": "switch", "hotkey": "mouse5"}))
                .unwrap();
            assert_eq!(r3["ok"], json!(true));
            assert_eq!(r3["results"]["switch"]["hotkey"], json!("mouse5"));

            // Partial batch failure: valid `nav_mark` updates, invalid `debug` stays at prior binding.
            let r4 = worker_state
                .set_hotkeys(&json!({
                    "hotkey_nav_mark": "f10",
                    "hotkey_debug": "not_a_valid_key_xyz",
                }))
                .unwrap();
            assert_eq!(r4["ok"], json!(false));
            assert_eq!(r4["results"]["nav_mark"]["ok"], json!(true));
            assert_eq!(r4["results"]["nav_mark"]["hotkey"], json!("f10"));
            assert_eq!(r4["results"]["debug"]["ok"], json!(false));

            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("set_hotkeys deadlocked during kb <-> mouse rebinding under config.read contention");
        worker_handle.join().unwrap();

        stop_reader.store(true, Ordering::Release);
        let read_iters = reader_handle.join().unwrap();
        assert!(read_iters > 0);

        {
            let cfg = state.config.read().unwrap();
            assert_eq!(cfg.hotkey_switch, "mouse5");
            assert_eq!(cfg.hotkey_nav_mark, "f10");
            assert_eq!(cfg.hotkey_debug, "mouse4");
        }
        let disk_cfg = AppConfig::load_from_file(&state.config_path).unwrap();
        assert_eq!(disk_cfg.hotkey_switch, "mouse5");
        assert_eq!(disk_cfg.hotkey_nav_mark, "f10");
        assert_eq!(disk_cfg.hotkey_debug, "mouse4");

        state.hotkey_mgr.stop();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn http_get_json(port: u16, path: &str) -> Value {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect test sync_server");
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.expect("write GET");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read response");
        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP header separator");
        serde_json::from_slice(&raw[sep + 4..]).expect("JSON response body")
    }

    #[tokio::test]
    async fn handle_nav_undo_hotkey_warns_when_web_offline_and_broadcasts_unmark_when_online() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_undo_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        state
            .nav_hud
            .update(Default::default(), None, None, None, None, None, None, 0.0, None, None);

        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(vec![NavPin::new("201", "Test Chest", 15.0, 25.0)], true, None);
            nav.mark_collected(Some("201"));
            assert!(nav.collected_ids.contains("201"));
        }

        // Offline web map -> local undo succeeds, HUD flashes web_unmark_failed warning.
        state.handle_nav_undo_hotkey();
        assert!(
            !state
                .nav_controller
                .lock()
                .unwrap()
                .collected_ids
                .contains("201")
        );
        let want_offline = t("hud.flash.web_unmark_failed", &[]);
        let dl1 = Instant::now() + Duration::from_secs(15);
        while Instant::now() < dl1 {
            if state.nav_hud.last_render_meta().subtitle == want_offline {
                break;
            }
            let rem = dl1.saturating_duration_since(Instant::now());
            state.nav_hud.wait_for_render_meta(rem, |m| m.subtitle == want_offline);
        }
        assert_eq!(state.nav_hud.last_render_meta().subtitle, want_offline);
        assert_eq!(state.nav_hud.last_render_meta().palette, HudPalette::Warning);

        // Online web map -> broadcasts NAV_MARK_PIN { action: "unmark" } and flashes undone.
        let port = state.server.start().await.unwrap();
        let hb_resp = http_get_json(port, "/poll?since=-1").await;
        let start_seq = hb_resp["_seq"].as_u64().unwrap_or(0);

        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.mark_collected(Some("201"));
            assert!(nav.collected_ids.contains("201"));
        }
        state.handle_nav_undo_hotkey();
        assert!(
            !state
                .nav_controller
                .lock()
                .unwrap()
                .collected_ids
                .contains("201")
        );

        let ev = http_get_json(port, &format!("/poll?since={start_seq}")).await;
        assert_eq!(ev["type"], json!("NAV_MARK_PIN"));
        assert_eq!(ev["action"], json!("unmark"));
        assert_eq!(ev["pin_id"], json!("201"));

        let want_online = t("hud.flash.undone", &[("name", "Test Chest")]);
        let dl2 = Instant::now() + Duration::from_secs(15);
        while Instant::now() < dl2 {
            if state.nav_hud.last_render_meta().subtitle == want_online {
                break;
            }
            let rem = dl2.saturating_duration_since(Instant::now());
            state.nav_hud.wait_for_render_meta(rem, |m| m.subtitle == want_online);
        }
        assert_eq!(state.nav_hud.last_render_meta().subtitle, want_online);

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn handle_lan_client_message_handles_mark_select_target_and_floor_sync() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_lan_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let port = state.server.start().await.unwrap();
        let hb = http_get_json(port, "/poll?since=-1").await;
        let seq0 = hb["_seq"].as_u64().unwrap_or(0);

        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "lat": 100.0,
                "lng": 200.0,
                "floor_id": "372",
                "floor_name": "B1",
                "is_underground": true
            }));
        }
        let payload = state.build_lan_state_payload();
        assert_eq!(payload["floor_id"], json!("372"));
        assert!(payload.get("mirror").is_none());

        // SELECT_TARGET outside nearby window merges & locks target
        state.handle_lan_client_message(json!({
            "type": "SELECT_TARGET",
            "pin_id": "555",
            "map_id": 2,
            "lat": 300.0,
            "lng": 400.0,
            "name": "Distant Luxurious Chest",
            "floor_id": "372",
            "is_underground": true
        }));
        {
            let mut nav = state.nav_controller.lock().unwrap();
            assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("555"));
        }

        // MARK_PIN mark & unmark broadcasts NAV_MARK_PIN and toggles collected_ids
        state.handle_lan_client_message(json!({
            "type": "MARK_PIN",
            "action": "mark",
            "pin_id": "555",
            "map_id": 2,
            "lat": 300.0,
            "lng": 400.0,
            "name": "Distant Luxurious Chest"
        }));
        assert!(state.nav_controller.lock().unwrap().collected_ids.contains("555"));

        state.handle_lan_client_message(json!({
            "type": "MARK_PIN",
            "action": "unmark",
            "pin_id": "555",
            "map_id": 2,
            "lat": 300.0,
            "lng": 400.0,
            "name": "Distant Luxurious Chest"
        }));
        assert!(!state.nav_controller.lock().unwrap().collected_ids.contains("555"));

        // SET_FLOOR_PC relays LAN_SET_FLOOR
        state.handle_lan_client_message(json!({
            "type": "SET_FLOOR_PC",
            "floor_id": "372",
            "floor_name": "B1"
        }));

        let mut saw_mark = false;
        let mut saw_unmark = false;
        let mut saw_set_floor = false;
        let mut cur_seq = seq0;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            match ev["type"].as_str() {
                Some("NAV_MARK_PIN") => {
                    if ev["action"] == "mark" {
                        saw_mark = true;
                    } else if ev["action"] == "unmark" {
                        saw_unmark = true;
                    }
                }
                Some("LAN_SET_FLOOR") if ev["floor_id"] == json!("372") => {
                    saw_set_floor = true;
                }
                _ => {}
            }
            if saw_mark && saw_unmark && saw_set_floor {
                break;
            }
        }
        assert!(saw_mark && saw_unmark && saw_set_floor);

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn build_mmap_guide_scene_follows_the_registered_view_not_the_player() {
        use gh_hud::mmap_overlay::MMapGuideStage;

        let root = std::env::temp_dir().join(format!(
            "gh_state_mmap_guide_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        let route_payload = json!({
            "format": "genshin-helper-route",
            "version": 1,
            "title": "Nod-Krai Farm",
            "map_id": 2,
            "sections": [{
                "index": 0,
                "name": "S1",
                "anchor_teleport": { "lat": -3301.0, "lng": -10804.0, "label_id": 3 },
                "stops": [
                    { "id": "s1", "kind": "collectible", "lat": -3250.0, "lng": -10760.0, "label_id": 17 },
                    { "id": "s2", "kind": "collectible", "lat": -3150.0, "lng": -10600.0, "label_id": 17 }
                ]
            }]
        });
        let _ = state
            .handle_route_command(&route_payload)
            .expect("load test route");
        let rect = RectI32 { x: 0, y: 0, width: 2560, height: 1440 };
        let centred = |cx: f64, cy: f64, scale: f64, map_id: i32| ViewTransform {
            map_id,
            scale,
            tx: cx - scale * 1280.0,
            ty: cy - scale * 720.0,
        };
        // The player position is irrelevant: put it right at the target.
        state.game_state.lock().unwrap().last_pos =
            Some(json!({ "map_id": 2, "lat": -3301.0, "lng": -10804.0 }));

        // View far away on Teyvat -> edge arrow toward the route.
        let s1 = state
            .build_mmap_guide_scene(rect, centred(0.0, 0.0, 1.9, 2), MMapOverlayMode::Full, "vi")
            .expect("route arrow");
        assert_eq!(s1.stage, MMapGuideStage::Route);
        assert!(s1.arrow.expect("arrow").label.contains("Nod-Krai Farm"));

        // Zoomed into the section -> teleport ring + card.
        let s2 = state
            .build_mmap_guide_scene(rect, centred(-10700.0, -3220.0, 0.5, 2), MMapOverlayMode::Full, "vi")
            .expect("teleport");
        assert_eq!(s2.stage, MMapGuideStage::Teleport);
        assert_eq!(s2.teleport.expect("teleport").title, "Dịch chuyển tại đây");

        // Viewing Enkanomiya -> wrong-map banner naming Teyvat's localised name.
        let s3 = state
            .build_mmap_guide_scene(rect, centred(0.0, 0.0, 1.0, 7), MMapOverlayMode::Full, "vi")
            .expect("wrong map");
        assert_eq!(s3.stage, MMapGuideStage::WrongMap);

        assert!(
            state
                .build_mmap_guide_scene(rect, centred(0.0, 0.0, 1.0, 2), MMapOverlayMode::Off, "vi")
                .is_none()
        );

        // No registered view -> text banner; drawer open -> which map to pick.
        let fb = state
            .build_mmap_fallback_scene(rect, MMapOverlayMode::Full, "vi", false)
            .expect("fallback");
        assert_eq!(fb.stage, MMapGuideStage::Locating);
        let (title, _) = fb.banner.expect("banner");
        assert!(title.contains("Nod-Krai Farm") && title.contains("S1/1"), "{title}");
        let (_, sub) = state
            .build_mmap_fallback_scene(rect, MMapOverlayMode::Full, "vi", true)
            .and_then(|s| s.banner)
            .expect("drawer banner");
        assert!(sub.starts_with("Chọn bản đồ:"), "{sub}");

        state.mmap_overlay.close();
        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn target_lock_can_be_cleared_via_hotkey_and_lan_message() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_unlock_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);

        // 1. Lock via LAN message, then clear via in-game hotkey (`nav_unlock`).
        state.handle_lan_client_message(json!({
            "type": "LOCK_TARGET",
            "pin_id": "pin_9001",
            "map_id": 2,
            "lat": -100.0,
            "lng": 200.0,
            "name": "Exquisite Chest",
        }));
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .locked_target_pin()
                .map(|p| p.id.as_str()),
            Some("pin_9001")
        );
        state.handle_nav_unlock_hotkey();
        assert!(state.nav_controller.lock().unwrap().locked_target_pin().is_none());

        // 2. Lock again, then clear via LAN `UNLOCK_TARGET` message.
        state.handle_lan_client_message(json!({
            "type": "LOCK_TARGET",
            "pin_id": "pin_9002",
            "map_id": 2,
            "lat": -50.0,
            "lng": 75.0,
            "name": "Precious Chest",
        }));
        assert!(state.nav_controller.lock().unwrap().locked_target_pin().is_some());
        state.handle_lan_client_message(json!({ "type": "UNLOCK_TARGET" }));
        assert!(state.nav_controller.lock().unwrap().locked_target_pin().is_none());

        state.mmap_overlay.close();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn alt_e_locks_then_cycles_lock_and_unlock_or_mark_returns_to_nearest() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_cycle_unlock_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let locked_id = |s: &AppState| {
            s.nav_controller
                .lock()
                .unwrap()
                .locked_target_pin()
                .map(|p| p.id.clone())
        };
        let current_id = |s: &AppState| {
            s.nav_controller
                .lock()
                .unwrap()
                .current_target()
                .map(|p| p.id.clone())
        };
        let guide_at = |s: &AppState, lat: f64, lng: f64| {
            s.nav_controller
                .lock()
                .unwrap()
                .compute_guidance(lat, lng, None, 2, None, false, "TRACKING", "")
                .target
                .map(|p| p.id)
        };
        state.nav_controller.lock().unwrap().set_pins(
            vec![
                NavPin::new("pin_near", "Near Chest", 0.0, 0.0),
                NavPin::new("pin_mid", "Mid Chest", -30.0, 0.0),
                NavPin::new("pin_far", "Far Chest", -60.0, 0.0),
            ],
            true,
            None,
        );
        assert_eq!(guide_at(&state, -5.0, 0.0).as_deref(), Some("pin_near"));

        // 1. Alt+E locks the pin already shown, like Navigate on the web map.
        state.handle_nav_next_hotkey();
        assert_eq!(locked_id(&state).as_deref(), Some("pin_near"));
        assert_eq!(
            state.nav_hud.flash_text(),
            Some(t("hud.flash.locked_target", &[("name", "Near Chest")]))
        );

        // 2. Further presses move the lock along the pins.
        state.handle_nav_next_hotkey();
        assert_eq!(locked_id(&state).as_deref(), Some("pin_mid"));
        state.handle_nav_next_hotkey();
        assert_eq!(locked_id(&state).as_deref(), Some("pin_far"));
        assert_eq!(state.nav_controller.lock().unwrap().user_locked_id(), Some("pin_far"));

        // 3. Walking right past the other pins keeps the lock.
        for (lat, lng) in [(0.0, 0.5), (-30.0, 0.5)] {
            assert_eq!(guide_at(&state, lat, lng).as_deref(), Some("pin_far"));
        }

        // 4. Cancel lock (Alt+F2) points guidance straight at the nearest pin, without waiting for a takeover.
        state.handle_nav_unlock_hotkey();
        assert!(locked_id(&state).is_none());
        assert!(state.nav_controller.lock().unwrap().user_locked_id().is_none());
        assert_eq!(current_id(&state).as_deref(), Some("pin_mid"));

        // 5. Lock the far pin again, walk to it and mark it with Alt+F: the lock goes and
        //    guidance returns to the nearest pin left.
        state.handle_nav_next_hotkey();
        state.handle_nav_next_hotkey();
        assert_eq!(locked_id(&state).as_deref(), Some("pin_far"));
        assert_eq!(guide_at(&state, -60.0, 0.5).as_deref(), Some("pin_far"));
        state.handle_nav_mark_hotkey();
        assert!(state.nav_controller.lock().unwrap().collected_ids.contains("pin_far"));
        assert!(locked_id(&state).is_none());
        assert_eq!(guide_at(&state, -60.0, 0.5).as_deref(), Some("pin_mid"));

        // 6. A LAN `UNLOCK_TARGET` clears an Alt+E lock the same way.
        state.handle_nav_next_hotkey();
        assert_eq!(locked_id(&state).as_deref(), Some("pin_mid"));
        state.handle_lan_client_message(json!({ "type": "UNLOCK_TARGET" }));
        assert!(locked_id(&state).is_none());

        state.mmap_overlay.close();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_radar_enforces_default_off_and_strict_zero_overhead_teardown() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_radar_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);

        // 1. Default OFF: zero threads/HWND/pins allocated.
        assert!(!state.config.read().unwrap().radar_enabled);
        assert_eq!(state.config.read().unwrap().hotkey_radar_toggle, "alt+`");
        assert!(!state.is_radar_active());
        assert!(state.radar_map.lock().unwrap().is_none());
        assert!(state.radar_pins.lock().unwrap().is_none());

        let sample_pins = json!({
            "map_id": 2,
            "names": ["Chest"],
            "pins": [["7001", -12.0, 34.0, 17, null, 0, 0, 0]]
        });
        // While OFF, incoming `/lan_pins` must be a zero-cost no-op.
        state.on_lan_pins_received(&sample_pins);
        assert!(state.radar_pins.lock().unwrap().is_none());

        // 2. Turn ON via `set_radar`: spawns controller + hydrates pins.
        let r_on = state
            .set_radar(&json!({"enabled": true, "radar_zoom": -0.3, "radar_opacity": 0.88}))
            .expect("enable radar");
        assert_eq!(r_on["radar_enabled"], json!(true));
        assert!(state.is_radar_active());
        assert!(state.radar_map.lock().unwrap().is_some());
        state.on_lan_pins_received(&sample_pins);
        {
            let pins_guard = state.radar_pins.lock().unwrap();
            let (mid, list) = pins_guard.as_ref().expect("radar pins cached while ON");
            assert_eq!(*mid, 2);
            assert_eq!(list.len(), 1);
        }

        // 3. Turn OFF via `set_radar`: tears down controller, threads, HWND, and pin cache.
        let r_off = state
            .set_radar(&json!({"enabled": false}))
            .expect("disable radar");
        assert_eq!(r_off["radar_enabled"], json!(false));
        assert!(!state.is_radar_active());
        assert!(state.radar_map.lock().unwrap().is_none());
        assert!(state.radar_pins.lock().unwrap().is_none());

        // Incoming `/lan_pins` is again ignored while OFF.
        state.on_lan_pins_received(&sample_pins);
        assert!(state.radar_pins.lock().unwrap().is_none());

        state.shutdown_radar();
        state.mmap_overlay.close();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn radar_route_overlay_merges_filter_pins_with_route_legs_and_waypoint_anchor() {
        use gh_core::route_doc::{RouteAnchor, RouteDocument, RouteSection, RouteStop};

        let mut nav = NavigationController::new();
        let doc = RouteDocument {
            title: "Unified Radar Route".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Section 1".to_owned(),
                    color: "#fde047".to_owned(),
                    anchor_teleport: Some(RouteAnchor {
                        point_id: Some("wp_anchor_1".to_owned()),
                        lat: 10.0,
                        lng: 10.0,
                        label_id: 3,
                        ..Default::default()
                    }),
                    stops: vec![
                        RouteStop {
                            id: "route_pin_1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 50.0,
                            lng: 20.0,
                            label_id: 17,
                            name: "Chest 1".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "route_pin_2".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 90.0,
                            lng: 40.0,
                            label_id: 17,
                            name: "Chest 2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Section 2".to_owned(),
                    color: "#4ade80".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "sec2_a".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 300.0,
                            lng: 300.0,
                            label_id: 44,
                            name: "Oculus A".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "sec2_b".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 350.0,
                            lng: 320.0,
                            label_id: 44,
                            name: "Oculus B".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));

        // Sidebar filter has 1 unrelated pin + 1 overlapping route pin ("route_pin_1").
        let filter_pins = Arc::new(vec![
            RadarPin {
                id: "filter_only_99".to_owned(),
                lat: 12.0,
                lng: 15.0,
                label_id: 18,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: String::new(),
            },
            RadarPin {
                id: "route_pin_1".to_owned(),
                lat: 50.0,
                lng: 20.0,
                label_id: 17,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: String::new(),
            },
        ]);

        let ov = build_radar_route_overlay(&mut nav, 2, &filter_pins);

        // Mode A: keeps both filter pins + appends missing route collectibles without duplicating route_pin_1.
        let ids: Vec<&str> = ov.pins.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["filter_only_99", "route_pin_1", "route_pin_2", "sec2_a", "sec2_b"]
        );

        // Active target is route_pin_1 with route styling; anchor_teleport is surfaced separately for highlighting.
        let tgt = ov.target.expect("active route target");
        assert_eq!(tgt.id, "route_pin_1");
        assert!(tgt.is_route_stop);
        assert_eq!(tgt.accent, Some([0xfd, 0xe0, 0x47, 235]));

        let anc = ov.route_anchor.expect("suggested anchor teleport highlight");
        assert_eq!(anc.id, "wp_anchor_1");
        assert!(anc.is_route_stop);

        // Legs include anchor->pin1 (active), pin1->pin2 (active), and sec2_a->sec2_b (secondary).
        let legs = ov.route_legs.expect("route legs from active RouteDocument");
        assert_eq!(legs.len(), 3);
        assert!(legs[0].emphasized && !legs[0].done);
        assert!(legs[1].emphasized && !legs[1].done);
        assert!(!legs[2].emphasized && !legs[2].done);
        assert_eq!(legs[0].color, [0xfd, 0xe0, 0x47, 235]);
        assert_eq!(legs[2].color, [0x4a, 0xde, 0x80, 125]);

        // Different map_id returns filter pins unchanged and None legs.
        let other = build_radar_route_overlay(&mut nav, 9, &filter_pins);
        assert_eq!(other.pins.len(), 2);
        assert!(other.route_anchor.is_none());
        assert!(other.route_legs.is_none());
    }

    #[test]
    fn apply_map_m_anchor_at_uses_supplied_timestamp_without_wall_clock_skew() {
        use gh_cv::minimap_tracker::{HybridMinimapTracker, MinimapTrackerConfig};
        use gh_cv::tile_cache::{LruTerrainTileCache, TileCacheConfig};

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_anchor_ts_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let mut state = make_test_state(&root);
        if let Some(st) = Arc::get_mut(&mut state) {
            st.start_instant = Instant::now()
                .checked_sub(std::time::Duration::from_secs(60))
                .expect("60s monotonic offset");
        } else {
            panic!("make_test_state should return a unique Arc<AppState>");
        }

        let tile_cache = Arc::new(
            LruTerrainTileCache::from_config(TileCacheConfig {
                use_default_npz: false,
                ..Default::default()
            })
            .expect("empty tile cache"),
        );
        let tracker = HybridMinimapTracker::new(
            tile_cache,
            MinimapTrackerConfig::production_defaults(),
        )
        .expect("tracker");
        *state.tracker.lock().unwrap() = Some((tracker, 0.0));

        let res = LocateResult {
            detected: true,
            has_world_coords: true,
            map_id: Some(7),
            map_name: None,
            area_id: None,
            area_name: None,
            world_x: Some(99.4),
            world_y: Some(-47.5),
            lat: Some(-47.5),
            lng: Some(99.4),
            pixel_x: 1280.0,
            pixel_y: 720.0,
            heading: 0.0,
            scale: Some(1.0),
            inliers_count: Some(6),
            rmse: Some(1.0),
            is_underground: false,
            in_game_is_underground: None,
            floor_idx: 0,
            total_floors: 1,
            active_floor_idx: 0,
            surface_idx: 0,
            floor_name: "G".to_owned(),
            floor_short: "G".to_owned(),
            hoyolab_floor_name: None,
            group_id: None,
            group_name: None,
            floor_id: None,
            has_layers: false,
            zoom_ratio_t: None,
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

        // Simulated M-Map sync at 26.257 s must NOT be pulled forward by the 60 s wall-clock start_instant.
        state.apply_map_m_anchor_at(&res, 26.257);
        {
            let guard = state.tracker.lock().unwrap();
            let (_, last_ts) = guard.as_ref().unwrap();
            assert!(
                (*last_ts - 26.257).abs() < 1e-9 && *last_ts < 30.0,
                "expected simulated anchor timestamp 26.257, got {last_ts}"
            );
        }

        // Subsequent simulated pause at 26.414 s keeps monotonic delta (28.044 - 26.414 = 1.630 >= 1.2 s).
        state.pause_minimap_tracker_at(26.414, "map_m_open");
        {
            let guard = state.tracker.lock().unwrap();
            let (_, last_ts) = guard.as_ref().unwrap();
            assert!((*last_ts - 26.414).abs() < 1e-9);
        }

        // Contrast with live wall-clock wrapper apply_map_m_anchor(&res): uses elapsed() >= 55 s.
        state.apply_map_m_anchor(&res);
        {
            let guard = state.tracker.lock().unwrap();
            let (_, last_ts) = guard.as_ref().unwrap();
            assert!(
                *last_ts >= 55.0,
                "live apply_map_m_anchor should read wall-clock elapsed (>=55s), got {last_ts}"
            );
        }

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostic_toast_says_where_the_report_went_or_why_it_failed() {
        let (title, detail, kind, sound) =
            diagnostic_toast_content(&json!({"success": true, "folder_name": "diag_20261128_120336"}));
        assert!(title.contains("diag_20261128_120336"), "{title}");
        assert!(!detail.is_empty());
        assert_eq!(kind, ToastKind::Success);
        assert_eq!(sound, "success");

        let (title, detail, kind, sound) =
            diagnostic_toast_content(&json!({"success": false, "error": "disk full"}));
        assert!(title.contains("disk full"), "{title}");
        assert!(detail.is_empty());
        assert_eq!(kind, ToastKind::Error);
        assert_eq!(sound, "error");
    }

    #[test]
    fn alt_f12_capture_is_confirmed_in_game_but_web_captures_are_not() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh_app_state_diag_toast_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state(&root);

        let saved = json!({"success": true, "folder_name": "diag_20261128_120336"});
        let shown = state.confirm_diagnostic_in_game("hotkey_debug", &saved);
        assert!(shown.is_some_and(|t| t.contains("diag_20261128_120336")));
        // Captures started from the web page or tray are confirmed there.
        assert!(state.confirm_diagnostic_in_game("web_popup", &saved).is_none());
        assert!(state.confirm_diagnostic_in_game("tray", &saved).is_none());

        state.nav_hud.close();
        state.hud_toast.close();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn community_guides_replace_pin_media_other_guides_fill_gaps() {
        let mut pin = NavPin { id: "appsample:1".into(), image_url: "https://a/official.jpg".into(), ..Default::default() };
        let mut guide = PinGuide {
            pin_id: "appsample:1".into(),
            description: "under the snow".into(),
            image_url: "https://a/shot2.jpg".into(),
            image_bytes: None,
            ok: true,
            lang: "vi-vn".into(),
            suggestion: Some((2, 3)),
            video_url: None,
        };
        merge_guide_into_pin(&mut pin, &guide);
        assert_eq!(pin.image_url, "https://a/shot2.jpg");
        assert_eq!(pin.description, "under the snow");

        let mut hoyolab = NavPin { id: "1".into(), image_url: "https://a/map.jpg".into(), ..Default::default() };
        guide.suggestion = None;
        merge_guide_into_pin(&mut hoyolab, &guide);
        assert_eq!(hoyolab.image_url, "https://a/map.jpg", "the map's own image is kept");
        assert_eq!(hoyolab.description, "under the snow");
    }

    /// Capturer that never returns pixels: hotkey tests must not read the real screen even when
    /// the game happens to be running on the test machine.
    struct NoPixelsCapturer;

    impl FrameCapturer for NoPixelsCapturer {
        fn capture_region(&self, _: i32, _: i32, _: i32, _: i32) -> Option<gh_core::frame::FrameBuf> {
            None
        }
        fn capture_region_bgra(&self, _: i32, _: i32, _: i32, _: i32) -> Option<gh_core::frame::FrameBuf> {
            None
        }
        fn capture_window_client_outcome(
            &self,
            _: isize,
            _: i32,
            _: i32,
            _: i32,
            _: i32,
        ) -> gh_win32::wgc_hdr::WgcWindowCaptureOutcome {
            gh_win32::wgc_hdr::WgcWindowCaptureOutcome::Failed
        }
        fn window_capture_status(&self) -> String {
            "test".to_owned()
        }
        fn release_window_capture(&self) {}
        fn close(&self) {}
    }

    /// What the player can see or hear change after a hotkey: a toast, the HUD flash line, or a
    /// HUD / Radar state change (guide card, edit mode, HUD or Radar on/off).
    fn feedback_probe(state: &AppState) -> (u64, Option<String>, UiFrameSnapshot) {
        (state.hud_toast.last_request().0, state.nav_hud.flash_text(), state.snapshot_ui_state())
    }

    /// Hotkeys left out of the contract below, each with the reason. Keep this list short: every
    /// entry is a hotkey whose silence no test would notice.
    const HOTKEY_FEEDBACK_EXEMPT: &[(&str, &str)] = &[
        (
            "switch",
            "moves focus between the real game and browser windows; the focus change is the feedback \
             (toast only when no browser is found), and running it would move the tester's windows",
        ),
        (
            "world_map_toggle",
            "opens/focuses/closes the top-level pure-Rust Native World Map window and transfers focus; \
             covered directly by world_map_toggle_hotkey_opens_focuses_and_closes_cleanly and journey:no-browser-map",
        ),
    ];

    /// Every hotkey the app registers must answer in game, with or without a target pin. A
    /// hotkey that only talks to the web page leaves the player guessing whenever the page is
    /// on another monitor, hidden, or a provider page that ignores the event (how Alt+F12 went
    /// unnoticed). New entries in HOTKEY_ACTIONS are covered automatically.
    #[test]
    fn every_hotkey_gives_in_game_feedback() {
        for (act, why) in HOTKEY_FEEDBACK_EXEMPT {
            assert!(HOTKEY_ACTIONS.contains(act), "stale exemption {act}: {why}");
        }
        let mut silent: Vec<String> = Vec::new();
        for with_target in [false, true] {
            for act in HOTKEY_ACTIONS {
                if HOTKEY_FEEDBACK_EXEMPT.iter().any(|(a, _)| *a == act) {
                    continue;
                }
                let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
                let root = std::env::temp_dir()
                    .join(format!("gh_app_state_hk_feedback_{}_{seq}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));
                if with_target {
                    let mut nav = state.nav_controller.lock().unwrap();
                    nav.set_pins(
                        vec![NavPin {
                            id: "107596".into(),
                            name: "Chest".into(),
                            lat: 100.0,
                            lng: 200.0,
                            map_id: 2,
                            ..Default::default()
                        }],
                        true,
                        None,
                    );
                    let g = nav.compute_guidance(100.0, 200.5, Some(0.0), 2, None, false, "TRACKING", "");
                    assert!(g.target.is_some(), "scenario needs a target");
                }

                let before = feedback_probe(&state);
                dispatch_hotkey_action(&state, act);
                let after = feedback_probe(&state);
                if after == before {
                    silent.push(format!("{act} ({})", if with_target { "with target" } else { "no target" }));
                }

                state.nav_hud.close();
                state.hud_toast.close();
                state.guide_fetcher.stop();
                state.audio.close();
                state.capturer.close();
                let _ = std::fs::remove_dir_all(&root);
            }
        }
        assert!(silent.is_empty(), "hotkeys with no in-game feedback: {silent:?}");
    }

    /// Issue #8: Edit layout (Alt+F3, Alt+F7 at the time) before the tracker has a position must
    /// say why the Radar shows no map, and only then (not when leaving Edit Mode, and not with the
    /// Radar off).
    #[test]
    fn layout_hotkey_explains_radar_without_position() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir()
            .join(format!("gh_app_state_radar_edit_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));
        let radar_title = t("toast.radar_no_position.title", &[]);
        let last_title = |s: &AppState| s.hud_toast.last_request().1;

        // Radar off: Edit layout only edits the Mini-HUD, no Radar toast.
        state.handle_nav_layout_hotkey();
        assert!(state.nav_hud.is_edit_mode());
        assert_ne!(last_title(&state), Some(radar_title.clone()));
        state.handle_nav_layout_hotkey();

        // Radar on, no position yet: entering Edit Mode explains the empty card.
        state.radar_active.store(true, Ordering::Release);
        assert!(state.radar_waiting_for_position());
        state.handle_nav_layout_hotkey();
        assert!(state.nav_hud.is_edit_mode());
        assert_eq!(last_title(&state), Some(radar_title.clone()));

        // Leaving Edit Mode does not repeat it.
        let seq_before = state.hud_toast.last_request().0;
        state.handle_nav_layout_hotkey();
        assert!(!state.nav_hud.is_edit_mode());
        assert_eq!(state.hud_toast.last_request().0, seq_before);

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn radar_toggle_hotkey_omits_no_position_hint_when_position_is_known() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_radar_toggle_pos_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));
        let no_pos_body = t("toast.radar_no_position.body", &[]);
        let shown_title = t("toast.radar_shown", &[]);

        // 1. No known position yet: turning Radar ON explains it appears while playing.
        state.handle_radar_toggle_hotkey();
        let (_, title1) = state.hud_toast.last_request();
        let sub1 = state.hud_toast.last_subtitle();
        assert_eq!(title1.as_deref(), Some(shown_title.as_str()));
        assert_eq!(sub1.as_deref(), Some(no_pos_body.as_str()));

        // Toggle back OFF (tears down radar_map so no scene exists).
        state.handle_radar_toggle_hotkey();
        assert!(!state.is_radar_active());

        // 2. Position is already known while playing: turning Radar ON must NOT show the
        //    "appears when you are playing" hint before the first radar scene arrives.
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "lat": 100.0,
                "lng": -200.0,
                "world_x": -200.0,
                "world_y": 100.0,
            }));
        }
        state.handle_radar_toggle_hotkey();
        let (_, title2) = state.hud_toast.last_request();
        let sub2 = state.hud_toast.last_subtitle();
        assert_eq!(title2.as_deref(), Some(shown_title.as_str()));
        assert_ne!(
            sub2.as_deref(),
            Some(no_pos_body.as_str()),
            "should show shortcut subtitle instead of no-position hint when position is known"
        );
        assert_eq!(
            sub2.as_deref(),
            Some(state.hotkey_mgr.get_display_name("radar_toggle").as_str())
        );

        // 3. Position known, but minimap tracking is disabled: still show no-position hint.
        state.handle_radar_toggle_hotkey();
        let _ = state.mutate_and_save_config(|cfg| cfg.minimap_tracking = false);
        state.handle_radar_toggle_hotkey();
        let (_, title3) = state.hud_toast.last_request();
        let sub3 = state.hud_toast.last_subtitle();
        assert_eq!(title3.as_deref(), Some(shown_title.as_str()));
        assert_eq!(sub3.as_deref(), Some(no_pos_body.as_str()));

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn hud_toggle_hotkey_explains_tracking_off() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir()
            .join(format!("gh_app_state_hud_tracking_off_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));
        let why = t("toast.hud_tracking_off.body", &[]);
        let set = |tracking: bool, hud: bool| {
            let _ = state.mutate_and_save_config(|cfg| {
                cfg.minimap_tracking = tracking;
                cfg.nav_hud_enabled = hud;
            });
        };

        set(false, false);
        for title in ["toast.hud_shown", "toast.hud_hidden"] {
            let before = state.hud_toast.last_request().0;
            state.handle_nav_toggle_hotkey();
            let req = state.hud_toast.last_request();
            assert!(req.0 > before, "{title}: no notice");
            assert_eq!(req.1, Some(t(title, &[])));
            assert_eq!(state.hud_toast.last_subtitle(), Some(why.clone()));
        }

        // Tracking on: the usual notice, without the reason.
        set(true, true);
        state.handle_nav_toggle_hotkey();
        let req = state.hud_toast.last_request();
        assert_eq!(req.1, Some(t("toast.hud_hidden", &[])));
        assert_ne!(state.hud_toast.last_subtitle(), Some(why));

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn appsample_route_load_feeds_mmap_radar_community_guides_and_sync_marked() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir()
            .join(format!("gh_app_appsample_route_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));

        let payload = json!({
            "action": "load",
            "document": {
                "format": "genshin-helper-route",
                "version": 1,
                "title": "Aberrant Chimeric Monsters farming route",
                "map_id": 2,
                "source": {
                    "provider": "appsample",
                    "path_id": "100000076",
                    "share_url": "https://genshin-impact-map.appsample.com/?m=100000076"
                },
                "sections": [
                    {
                        "index": 0,
                        "name": "Section 1",
                        "color": "",
                        "stops": [
                            { "id": "appsample:103581", "kind": "teleport", "lat": 200.0, "lng": 200.0, "label_id": 3, "name": "Teleport" },
                            { "id": "appsample:103998", "kind": "collectible", "lat": 215.0, "lng": 210.0, "label_id": 845, "name": "Monster 1" },
                            { "id": "appsample:wp:1", "kind": "waypoint", "lat": 225.0, "lng": 215.0, "label_id": 0, "name": "Path" }
                        ],
                        "edges": [[0, 1], [1, 2]]
                    },
                    {
                        "index": 1,
                        "name": "Section 2",
                        "color": "",
                        "stops": [
                            { "id": "appsample:103580", "kind": "teleport", "lat": 300.0, "lng": 300.0, "label_id": 3, "name": "Teleport 2" },
                            { "id": "appsample:103974", "kind": "collectible", "lat": 318.0, "lng": 312.0, "label_id": 845, "name": "Monster 2" }
                        ],
                        "edges": [[0, 1]]
                    }
                ]
            },
            "marked_ids": [],
            "community_sources": [
                { "pin_id": "appsample:103998", "type_code": "o845" },
                { "pin_id": "appsample:103974", "type_code": "o845" }
            ]
        });

        let st = state.handle_route_command(&payload).expect("load appsample route");
        assert_eq!(st["active"], true);
        assert_eq!(st["provider"], "appsample");
        assert_eq!(st["section_count"], 2);
        assert!(state.has_mmap_guide_target());
        assert!(
            state
                .guide_fetcher
                .has_community_source("appsample:103998"),
            "community_sources should register appsample pin guide source"
        );

        let view = ViewTransform {
            map_id: 2,
            scale: 1.0,
            tx: 200.0 - 960.0,
            ty: 200.0 - 540.0,
        };
        let scene = state.build_mmap_guide_scene(
            RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            view,
            MMapOverlayMode::Full,
            "en",
        );
        assert!(scene.is_some(), "M-Map scene should render active AppSample route");

        let empty_pins = Arc::new(Vec::new());
        let radar_ov = {
            let mut nav = state.nav_controller.lock().unwrap();
            build_radar_route_overlay(&mut nav, 2, &empty_pins)
        };
        assert!(
            radar_ov.route_legs.as_ref().is_some_and(|l| !l.is_empty()),
            "Live Radar overlay should emit route legs for AppSample route"
        );
        assert!(
            radar_ov.pins.iter().any(|p| p.id == "appsample:103998"),
            "Live Radar should merge uncollected AppSample route stops"
        );

        // Select section 1, then silently re-load with preserve_section: true (post-calibration refresh).
        let _ = state
            .handle_route_command(&json!({ "action": "section", "section_index": 1 }))
            .unwrap();
        let mut reload = payload.clone();
        reload["preserve_section"] = Value::Bool(true);
        reload["silent"] = Value::Bool(true);
        let st_reloaded = state.handle_route_command(&reload).unwrap();
        assert_eq!(st_reloaded["active_section"], 1);

        // Mark stop via sync_marked and verify progress updates cleanly.
        let st_marked = state
            .handle_route_command(&json!({
                "action": "sync_marked",
                "marked_ids": ["appsample:103998"]
            }))
            .unwrap();
        assert_eq!(st_marked["route_done"], 1);
        assert_eq!(st_marked["route_total"], 2);

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn suppress_ctx_tracks_flags_lock_free_and_hud_radar_config_watcher_never_deadlock() {
        let ctx = HotkeySuppressContext::new(true);
        assert!(ctx.is_enabled());
        ctx.set_enabled(false);
        assert!(!ctx.should_suppress());
        ctx.set_game_hwnd(Some(0x1234));
        ctx.set_nav_hud_hwnd(Some(0x5678));
        ctx.set_radar_hwnd(Some(0x9ABC));
        assert!(!ctx.should_suppress());
        ctx.set_enabled(true);
        // Synthetic non-Win32 HWNDs are never the real OS foreground window.
        assert!(!ctx.should_suppress());

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_abba_stress_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));

        let done_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p1 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p2 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p3 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let st1 = Arc::clone(&state);
        let dc1 = Arc::clone(&done_count);
        let p1_c = Arc::clone(&p1);
        let t1 = std::thread::spawn(move || {
            for i in 0..8 {
                let _ = st1.set_nav_hud(&json!({
                    "capture_visible": i % 2 == 0,
                    "edit_mode": i % 2 == 1,
                }));
                p1_c.store(i + 1, Ordering::Release);
            }
            dc1.fetch_add(1, Ordering::AcqRel);
        });

        let st2 = Arc::clone(&state);
        let dc2 = Arc::clone(&done_count);
        let p2_c = Arc::clone(&p2);
        let t2 = std::thread::spawn(move || {
            for i in 0..8 {
                st2.apply_radar_enabled(i % 2 == 0);
                p2_c.store(i + 1, Ordering::Release);
            }
            st2.shutdown_radar();
            dc2.fetch_add(1, Ordering::AcqRel);
        });

        let st3 = Arc::clone(&state);
        let dc3 = Arc::clone(&done_count);
        let p3_c = Arc::clone(&p3);
        let t3 = std::thread::spawn(move || {
            let mut mtime = None;
            for i in 0..8 {
                let mut cfg = AppConfig {
                    ws_port: st3.config.read().unwrap().ws_port,
                    lan_companion_port: st3.config.read().unwrap().lan_companion_port,
                    radar_enabled: i % 2 == 1,
                    hotkey_suppress_conflicts: i % 2 == 0,
                    ..Default::default()
                };
                cfg.hoyolab_sync.auto_check_on_startup = false;
                cfg.hoyolab_sync.auto_update_mode = "off".to_owned();
                let _ = cfg.save_to_file(&st3.config_path);
                let _ = crate::config_watcher::check_config_file_once(&st3, &mut mtime);
                p3_c.store(i + 1, Ordering::Release);
            }
            dc3.fetch_add(1, Ordering::AcqRel);
        });

        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        while done_count.load(Ordering::Acquire) < 3 && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            done_count.load(Ordering::Acquire),
            3,
            "AB-BA stress test timed out / deadlocked after 20s (t1={}/8, t2={}/8, t3={}/8)",
            p1.load(Ordering::Acquire),
            p2.load(Ordering::Acquire),
            p3.load(Ordering::Acquire),
        );
        t1.join().unwrap();
        t2.join().unwrap();
        t3.join().unwrap();

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_diag_env_health_collects_telemetry_and_reports_contended_locks() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_diag_env_health_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_capturer(&root, Arc::new(NoPixelsCapturer));

        state.record_diag_event("test_ev", "ok");
        state.diag_perf.record_tick(4.2, 100, Some("gdi"));

        let h1 = state.build_diag_env_health();
        assert!(h1.get("hook_health").is_some());
        assert!(h1.get("process_resources").is_some());
        assert_eq!(h1["tracking_perf"]["tick_count"], json!(1));
        assert_eq!(h1["tracking_perf"]["last_capture_path"], json!("gdi"));
        assert!(h1.get("provider_and_overlays").is_some());
        assert_eq!(h1["contended_locks"], json!([]));
        let timeline = h1["runtime_timeline"].as_array().unwrap();
        assert!(timeline.iter().any(|e| e["kind"] == "test_ev" && e["detail"] == "ok"));

        let _held = state.game_state.lock().unwrap();
        let h2 = state.build_diag_env_health();
        let contended = h2["contended_locks"].as_array().unwrap();
        assert!(
            contended.iter().any(|v| v == "game_state"),
            "expected contended_locks to contain game_state, got {contended:?}"
        );
        drop(_held);

        state.shutdown_radar();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn appsample_radar_route_overlay_bridges_consecutive_sections_continuously() {
        use gh_core::route_doc::{RouteDocument, RouteSection, RouteSource, RouteStop};

        let make_doc = |provider: &str| RouteDocument {
            title: "Glaze Lily Route".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: provider.to_owned(),
                path_id: Some("100000100".to_owned()),
                ..Default::default()
            },
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Section 1".to_owned(),
                    color: "#fde047".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: format!("{provider}:s1_0"),
                            kind: RouteStopKind::Collectible,
                            lat: 100.0,
                            lng: 100.0,
                            name: "Stop 1".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: format!("{provider}:s1_1"),
                            kind: RouteStopKind::Collectible,
                            lat: 200.0,
                            lng: 150.0,
                            name: "Stop 2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1)],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Section 2".to_owned(),
                    color: "#fb923c".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: format!("{provider}:s2_tp"),
                            kind: RouteStopKind::Teleport,
                            lat: 450.0,
                            lng: 320.0,
                            name: "Teleport 2".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: format!("{provider}:s2_1"),
                            kind: RouteStopKind::Collectible,
                            lat: 520.0,
                            lng: 380.0,
                            name: "Stop 3".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let empty_pins = Arc::new(Vec::new());

        let mut nav_as = NavigationController::new();
        nav_as.load_route_document(make_doc("appsample"), Some(0), &[]);
        let ov_as = build_radar_route_overlay(&mut nav_as, 2, &empty_pins);
        let legs_as = ov_as.route_legs.expect("appsample radar route legs");
        assert_eq!(legs_as.len(), 3, "S1 leg + S1->S2 bridge + S2 leg: {legs_as:?}");
        let bridge = &legs_as[1];
        assert_eq!((bridge.from_lat, bridge.from_lng), (200.0, 150.0));
        assert_eq!((bridge.to_lat, bridge.to_lng), (450.0, 320.0));
        assert_eq!(bridge.color, [0xfd, 0xe0, 0x47, 235]);
        assert!(bridge.emphasized);

        let status_as = nav_as.route_status_json();
        assert_eq!(status_as["next_section_start"]["id"], "appsample:s2_tp");

        let mut nav_hy = NavigationController::new();
        nav_hy.load_route_document(make_doc("hoyolab"), Some(0), &[]);
        let ov_hy = build_radar_route_overlay(&mut nav_hy, 2, &empty_pins);
        let legs_hy = ov_hy.route_legs.expect("hoyolab radar route legs");
        assert_eq!(legs_hy.len(), 2, "HoYoLAB sections must NOT bridge");
        let status_hy = nav_hy.route_status_json();
        assert!(status_hy["next_section_start"].is_null());
    }

    // controller input is Windows-only for now.
    #[cfg(windows)]
    #[test]
    fn set_gamepad_record_and_conflicts_roundtrip() {
        static GP_SEQ: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        let seq = GP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_gamepad_state_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let res = state
            .set_gamepad(&json!({
                "enabled": true,
                "hud_safe_area": true,
                "glyph_style": "playstation",
                "preset": "safe",
            }))
            .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["gamepad"]["enabled"], true);
        assert_eq!(res["gamepad"]["hud_safe_area"], true);
        assert_eq!(res["gamepad"]["bindings"]["nav_mark"], "r3+x");
        assert_eq!(res["gamepad"]["display_bindings"]["nav_mark"], "R3 + □");

        // Unbind a single action cleanly.
        let res_unbind = state
            .set_gamepad(&json!({ "action": "nav_mark", "combo": "" }))
            .unwrap();
        assert_eq!(res_unbind["gamepad"]["bindings"]["nav_mark"], "");

        // Record start/cancel roundtrip without physical hardware.
        let rec_start = state
            .handle_gamepad_record("start", &json!({ "action": "nav_mark" }))
            .unwrap();
        assert_eq!(rec_start["record"]["state"], "listening");
        let rec_cancel = state
            .handle_gamepad_record("cancel", &json!({}))
            .unwrap();
        assert_eq!(rec_cancel["record"]["state"], "cancelled");

        // Conflict check catches un-anchored single button warning.
        let conf = state
            .check_gamepad_conflicts(&json!({
                "bindings": { "nav_mark": "dpad_up" },
                "lang": "vi"
            }))
            .unwrap();
        assert_eq!(conf["actions"]["nav_mark"]["ok"], false);

        // Mini-HUD labels name controller buttons while the game shows its controller HUD.
        state.nav_hud.set_gamepad_mode(true);
        state
            .set_gamepad(&json!({
                "enabled": true,
                "glyph_style": "playstation",
                "preset": "safe",
            }))
            .unwrap();
        let (gp_mark, gp_guide, _gp_layout, gp_guide_next) = state.resolve_nav_hud_labels();
        assert_eq!(gp_mark, "R3 + □");
        assert_eq!(gp_guide, "R3 + △");
        assert_eq!(gp_guide_next, "R3 + ✕");

        // Labels cached before the controller was detected switch to its button names.
        state
            .set_gamepad(&json!({ "enabled": true, "glyph_style": "xbox" }))
            .unwrap();
        assert_eq!(state.cached_nav_hud_labels().1, "R3 + Y");
        let mut detected = state.config.read().unwrap().gamepad.clone();
        detected.glyph_style = "playstation".to_owned();
        state.gamepad_mgr.update_config(detected);
        state.handle_controllers_changed();
        let (mark, guide, _, guide_next) = state.cached_nav_hud_labels();
        assert_eq!((mark.as_str(), guide.as_str()), ("R3 + □", "R3 + △"));
        assert_eq!(guide_next, "R3 + ✕");

        state.set_gamepad(&json!({ "enabled": false })).unwrap();
        let (kb_mark, _, _, _) = state.resolve_nav_hud_labels();
        assert_ne!(kb_mark, "R3 + □");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hud_size_chosen_with_the_wheel_is_saved_for_the_next_start() {
        let root = std::env::temp_dir().join(format!("gh_app_hud_scale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state(&root);
        state.on_hud_scale_changed(1.45);
        let saved = AppConfig::load_from_file(&state.config_path).unwrap();
        assert_eq!(saved.nav_hud_scale, 1.45);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gamepad_auto_enables_safe_defaults_once_and_respects_user_disable() {
        static GP_AUTO_SEQ: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        let seq = GP_AUTO_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_gamepad_auto_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        assert!(!state.config.read().unwrap().gamepad.enabled);

        // Zero connected controllers -> stays disabled.
        assert!(!state.maybe_auto_enable_gamepad_with_count(0));
        assert!(!state.config.read().unwrap().gamepad.enabled);

        // First real controller connects -> activates safe default chords cleanly.
        assert!(state.maybe_auto_enable_gamepad_with_count(1));
        {
            let gp = &state.config.read().unwrap().gamepad;
            assert!(gp.enabled);
            assert_eq!(gp.bindings.get("nav_mark").map(String::as_str), Some("r3+x"));
        }

        // User explicitly disables gamepad (and clears) -> subsequent controller connects stay off!
        state.set_gamepad(&json!({ "enabled": false, "clear": true }))
            .unwrap();
        assert!(!state.maybe_auto_enable_gamepad_with_count(1));
        assert!(!state.config.read().unwrap().gamepad.enabled);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn route_mark_and_undo_stamp_is_route_stop_and_emit_route_updated() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_route_mark_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let port = state.server.start().await.unwrap();
        let _hb = http_get_json(port, "/poll?since=-1").await;

        let route_payload = json!({
            "format": "genshin-helper-route",
            "version": 1,
            "title": "Natlan Quenepa",
            "map_id": 2,
            "sections": [{
                "index": 0,
                "name": "S1",
                "stops": [
                    { "id": "72253", "name": "Quenepa #1", "kind": "collectible", "lat": 4532.75, "lng": -9293.625, "label_id": 17 },
                    { "id": "72254", "name": "Quenepa #2", "kind": "collectible", "lat": 4535.0, "lng": -9291.0, "label_id": 17 }
                ],
                "edges": [[0, 1]]
            }]
        });
        state.handle_route_command(&route_payload).unwrap();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let _ = nav.compute_guidance(4531.2, -9294.5, Some(226.0), 2, None, false, "TRACKING", "");
        }

        // Skip initial ROUTE_UPDATED / NAV_TARGET_UPDATED from load without triggering a long-poll HEARTBEAT.
        let mut cur_seq = state.server.latest_seq();

        state.handle_nav_mark_hotkey();

        let mut saw_mark = false;
        let mut saw_route_done1 = false;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            match ev["type"].as_str() {
                Some("NAV_MARK_PIN") if ev["action"] == "mark" => {
                    assert_eq!(ev["pin_id"], json!("72253"));
                    assert_eq!(ev["is_route_stop"], json!(true));
                    saw_mark = true;
                }
                Some("ROUTE_UPDATED") if ev["section_done"] == json!(1) => {
                    saw_route_done1 = true;
                }
                _ => {}
            }
            if saw_mark && saw_route_done1 {
                break;
            }
        }
        assert!(saw_mark && saw_route_done1, "expected NAV_MARK_PIN(is_route_stop=true) & ROUTE_UPDATED(section_done=1)");

        state.handle_nav_undo_hotkey();

        let mut saw_unmark = false;
        let mut saw_route_done0 = false;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            match ev["type"].as_str() {
                Some("NAV_MARK_PIN") if ev["action"] == "unmark" => {
                    assert_eq!(ev["pin_id"], json!("72253"));
                    assert_eq!(ev["is_route_stop"], json!(true));
                    saw_unmark = true;
                }
                Some("ROUTE_UPDATED") if ev["section_done"] == json!(0) => {
                    saw_route_done0 = true;
                }
                _ => {}
            }
            if saw_unmark && saw_route_done0 {
                break;
            }
        }
        assert!(saw_unmark && saw_route_done0, "expected NAV_MARK_PIN(unmark, is_route_stop=true) & ROUTE_UPDATED(section_done=0)");

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two quick clicks reach the app on two threads. Whatever their order, the last message to the
    /// web map and the saved file must show the route as it is now, or a stopped route comes back.
    #[tokio::test]
    async fn stop_right_after_a_section_change_is_the_last_word_on_the_web_and_on_disk() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_route_order_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state(&root);
        let port = state.server.start().await.unwrap();
        let mut cur_seq = http_get_json(port, "/poll?since=-1").await["_seq"].as_u64().unwrap_or(0);
        let section = |id: &str| json!({
            "name": id, "edges": [],
            "stops": [{ "id": id, "name": id, "kind": "collectible", "lat": 0.0, "lng": 0.0 }]
        });
        let route = json!({
            "action": "import",
            "raw": { "format": "genshin-helper-route", "version": 1, "title": "Order", "map_id": 2,
                     "sections": [section("a1"), section("a2")] }
        });

        let (mut late_web, mut late_disk) = (0, 0);
        for round in 0..40 {
            state.handle_route_command(&route).unwrap();
            std::thread::scope(|s| {
                // What holds the first command back: a slow tracking tick before it announces, or
                // another user of the route state before it saves.
                let tick = (round % 2 == 0).then(|| state.tracker.lock().unwrap());
                let save = (round % 2 == 1).then(|| state.route_state.lock().unwrap());
                s.spawn(|| state.handle_route_command(&json!({"action": "section", "section_index": 1})));
                std::thread::sleep(Duration::from_millis(15));
                s.spawn(|| state.handle_route_command(&json!({"action": "clear"})));
                std::thread::sleep(Duration::from_millis(15));
                drop((tick, save));
            });
            assert!(!state.has_active_route_doc());

            let batch = http_get_json(port, &format!("/poll?since={cur_seq}&batch=1")).await;
            let events = batch["events"].as_array().cloned().unwrap_or_else(|| vec![batch.clone()]);
            cur_seq = events.iter().filter_map(|e| e["_seq"].as_u64()).max().unwrap_or(cur_seq);
            let last = events.iter().rfind(|e| e["type"] == "ROUTE_UPDATED").expect("route message");
            late_web += i32::from(last["active"] != json!(false));
            let saved = load_persisted_route_state(&state.paths.route_state_path());
            late_disk += i32::from(saved.active_inline_doc.is_some() || saved.active_filename.is_some());
        }
        assert_eq!((late_web, late_disk), (0, 0), "stopped route still announced / still saved, of 40");

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn route_prev_and_next_hotkeys_switch_sections_broadcast_and_resist_bounce() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_route_sec_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let port = state.server.start().await.unwrap();
        let _hb = http_get_json(port, "/poll?since=-1").await;

        // 1. No route -> warning HUD flash.
        state.handle_route_next_hotkey();
        assert_eq!(
            state.nav_hud.flash_text(),
            Some(t("hud.flash.route_none", &[]))
        );

        // 2. Load a 2-section route and lock a single pin beforehand.
        let route_payload = json!({
            "format": "genshin-helper-route",
            "version": 1,
            "title": "Two Section Route",
            "map_id": 2,
            "sections": [
                {
                    "index": 0,
                    "name": "Mondstadt",
                    "stops": [
                        { "id": "81001", "name": "Chest 1", "kind": "collectible", "lat": 0.0, "lng": 0.0, "label_id": 17 }
                    ],
                    "edges": []
                },
                {
                    "index": 1,
                    "name": "Liyue",
                    "stops": [
                        { "id": "81002", "name": "Chest 2", "kind": "collectible", "lat": 1200.0, "lng": 0.0, "label_id": 17 }
                    ],
                    "edges": []
                }
            ]
        });
        state.handle_route_command(&route_payload).unwrap();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
            nav.lock_target_pin(NavPin {
                id: "999999".to_owned(),
                name: "Locked".to_owned(),
                lat: -400.0,
                lng: 0.0,
                map_id: 2,
                ..Default::default()
            });
        }
        let mut cur_seq = state.server.latest_seq();

        // 3. route_next switches 0 -> 1, clears target lock, flashes S2/2, broadcasts ROUTE_UPDATED.
        state.handle_route_next_hotkey();
        assert!(state.nav_controller.lock().unwrap().locked_target_pin().is_none());
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .active_route_doc()
                .map(|(_, idx)| idx),
            Some(1)
        );
        let expected_s2 = t(
            "hud.flash.route_section_switched",
            &[("sec", "S2/2"), ("name", "Liyue"), ("progress", "0/1")],
        );
        assert_eq!(state.nav_hud.flash_text(), Some(expected_s2));

        let mut saw_sec1 = false;
        let mut saw_unlock = false;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            match ev["type"].as_str() {
                Some("ROUTE_UPDATED") if ev["active_section"] == json!(1) => {
                    saw_sec1 = true;
                }
                Some("TARGET_LOCK_UPDATED") if ev["locked_target"].is_null() => {
                    saw_unlock = true;
                }
                _ => {}
            }
            if saw_sec1 && saw_unlock {
                break;
            }
        }
        assert!(saw_sec1 && saw_unlock, "expected ROUTE_UPDATED(active_section=1) and TARGET_LOCK_UPDATED(null)");

        // 4. Even while standing at Section 1 (0, 0), tick must NOT bounce back to Section 0.
        {
            let mut nav = state.nav_controller.lock().unwrap();
            assert!(nav.advance_route_on_position(2, 5.0, 0.0).is_none());
            assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(1));
        }

        // 5. route_prev returns 1 -> 0 and emits ROUTE_UPDATED(active_section=0).
        state.handle_route_prev_hotkey();
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .active_route_doc()
                .map(|(_, idx)| idx),
            Some(0)
        );
        let mut saw_sec0 = false;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            if ev["type"].as_str() == Some("ROUTE_UPDATED") && ev["active_section"] == json!(0) {
                saw_sec0 = true;
                break;
            }
        }
        assert!(saw_sec0, "expected ROUTE_UPDATED(active_section=0)");

        // 6. route_stop clears active route, emits ROUTE_UPDATED(active=false), and handles no-route cleanly.
        state.handle_route_stop_hotkey();
        assert!(!state.has_active_route_doc());
        assert!(!state.nav_controller.lock().unwrap().is_route_mode());
        let mut saw_stopped = false;
        for _ in 0..8 {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            let next_s = ev["_seq"].as_u64().unwrap_or(cur_seq);
            if next_s > cur_seq {
                cur_seq = next_s;
            }
            if ev["type"].as_str() == Some("ROUTE_UPDATED") && ev["active"] == json!(false) {
                saw_stopped = true;
                break;
            }
        }
        assert!(saw_stopped, "expected ROUTE_UPDATED(active=false) from route_stop");
        // Calling again when no active route must stay harmless without panicking.
        state.handle_route_stop_hotkey();
        assert!(!state.has_active_route_doc());

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn manual_unmark_via_lan_pins_restores_radar_and_hud_target() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_manual_unmark_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state(&root);
        state.radar_active.store(true, Ordering::Release);
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(
                vec![NavPin {
                    id: "pin_r1".to_owned(),
                    name: "Luxurious Chest".to_owned(),
                    lat: 10.0,
                    lng: 20.0,
                    map_id: 2,
                    ..Default::default()
                }],
                true,
                None,
            );
            nav.mark_collected(Some("pin_r1"));
            assert!(nav.excluded_ids().contains("pin_r1"));
            assert!(
                nav.compute_guidance(10.0, 20.0, Some(0.0), 2, None, false, "TRACKING", "")
                    .target
                    .is_none()
            );
        }

        // 1. Confirm pin_r1 as marked on web via /lan_pins.
        state.on_lan_pins_received(&json!({
            "map_id": 2,
            "pins": [["pin_r1", 10.0, 20.0, "Luxurious Chest", "", 1, 0, ""]]
        }));
        assert!(state.nav_controller.lock().unwrap().collected_ids.contains("pin_r1"));

        // 2. Manual unmark on web sends marked=0 -> pin returns to Radar & HUD guidance.
        state.on_lan_pins_received(&json!({
            "map_id": 2,
            "pins": [["pin_r1", 10.0, 20.0, "Luxurious Chest", "", 0, 0, ""]]
        }));
        {
            let mut nav = state.nav_controller.lock().unwrap();
            assert!(!nav.collected_ids.contains("pin_r1"));
            assert!(!nav.excluded_ids().contains("pin_r1"));
            let g = nav.compute_guidance(10.0, 20.0, Some(0.0), 2, None, false, "TRACKING", "");
            assert_eq!(
                g.target
                    .as_ref()
                    .expect("restored pin must become HUD target again")
                    .id,
                "pin_r1"
            );
        }
        {
            let guard = state.radar_pins.lock().unwrap();
            let (mid, pins) = guard.as_ref().expect("radar_pins updated");
            assert_eq!(*mid, 2);
            assert_eq!(pins.len(), 1);
            assert_eq!(pins[0].id, "pin_r1");
            assert!(!pins[0].marked);
        }

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn set_language_refreshes_last_sync_info_last_pos_and_floor_resolver() {
        use gh_core::multimap::{AreaEntry, FloorEntry, MapMeta, PointGroupEntry};
        use std::collections::BTreeMap;

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_lang_refresh_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Bản Đồ Tương Tác Teyvat".to_owned(),
                areas: vec![AreaEntry {
                    id: 6,
                    name: "Vực Đá Sâu - Khu Mỏ Ngầm".to_owned(),
                    name_en: None,
                }],
                point_groups: vec![PointGroupEntry {
                    id: 242,
                    map_id: 2,
                    name: String::new(),
                    floors: vec![FloorEntry {
                        id: 362,
                        floor_name: "Cung Điện Băng Phản Chiếu".to_owned(),
                        floor_name_en: None,
                        floor_name_short: String::new(),
                        overlay: None,
                        index: 0,
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let db = Arc::new(MultimapDb {
            maps,
            ..Default::default()
        });
        let state = make_test_state_with_db(&root, None, None, Some(db));
        state.server.start().await.expect("start test sync server");
        let prev_lang = get_language();

        // Start in Vietnamese with synced Discord #1579772014506410045 coordinates.
        state.set_language("vi").unwrap();
        state.server.broadcast(
            json!({
                "type": "SYNC_POSITION_ONLY",
                "has_world_coords": true,
                "map_id": 2,
                "map_name": "Bản Đồ Tương Tác Teyvat",
                "area_id": 6,
                "area_name": "Vực Đá Sâu - Khu Mỏ Ngầm",
                "lat": -6949.0,
                "lng": -3618.0,
                "is_underground": true,
                "floor_id": 362,
                "hoyolab_floor_name": "Cung Điện Băng Phản Chiếu"
            }),
            false,
            false,
        );
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "area_id": 6,
                "area_name": "Vực Đá Sâu - Khu Mỏ Ngầm",
                "lat": -6949.0,
                "lng": -3618.0,
                "is_underground": true,
                "floor_id": 362,
                "floor_name": "Cung Điện Băng Phản Chiếu"
            }));
        }

        // Before EN catalog is seeded: switching to EN never leaves Vietnamese strings behind.
        state.set_language("en").unwrap();
        let sync_en_miss = state.server.last_sync_info().expect("last_sync_info");
        assert_eq!(sync_en_miss["map_name"], "Teyvat Interactive Map");
        assert_eq!(sync_en_miss["area_name"], "The Chasm: Underground Mines");
        assert_eq!(sync_en_miss["floor"], "Underground");
        assert_eq!(
            state.floor_resolver().resolve_floor_label(2, "362").as_deref(),
            Some("B1")
        );

        // Once EN catalog is seeded and language refreshes -> full official English name appears.
        state.label_catalog.seed_floor_names(
            2,
            "en",
            BTreeMap::from([(362, "Palace of Glacial Reflections".to_owned())]),
        );
        state.refresh_last_sync_localization("en");
        let sync_en_hit = state.server.last_sync_info().expect("last_sync_info");
        assert_eq!(sync_en_hit["floor"], "Palace of Glacial Reflections");
        {
            let gs = state.game_state.lock().unwrap();
            let lp = gs.last_pos.as_ref().unwrap();
            assert_eq!(lp["area_name"], "The Chasm: Underground Mines");
            assert_eq!(lp["floor_name"], "Palace of Glacial Reflections");
        }
        assert_eq!(
            state.floor_resolver().resolve_floor_label(2, "362").as_deref(),
            Some("Palace of Glacial Reflections")
        );

        // Switching back to Vietnamese restores Vietnamese names.
        state.set_language("vi").unwrap();
        let sync_vi = state.server.last_sync_info().expect("last_sync_info");
        assert_eq!(sync_vi["map_name"], "Bản Đồ Tương Tác Teyvat");
        assert_eq!(sync_vi["area_name"], "Vực Đá Sâu - Khu Mỏ Ngầm");
        assert_eq!(sync_vi["floor"], "Cung Điện Băng Phản Chiếu");

        let _ = set_language(Some(&prev_lang), None);
        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn route_commands_save_import_multi_and_build_from_pins_work_end_to_end() {
        use gh_core::multimap::{MapMeta, WaypointEntry};

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_route_hub_cmds_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                priority: 1,
                waypoints: vec![WaypointEntry {
                    id: 99001,
                    label_id: 3,
                    is_primary: true,
                    x_pos: 100.0,
                    y_pos: 200.0,
                    area_id: 1,
                    map_id: 2,
                    z_level: 0,
                    icon_sign: 0,
                    point_group: None,
                }],
                ..Default::default()
            },
        );
        let db = Arc::new(MultimapDb {
            maps,
            ..Default::default()
        });
        let state = make_test_state_with_db(&root, None, None, Some(db));

        // 1. import_multi merges BetterGI + HoYoLAB custom pin routes, saves, and activates
        let imp = state
            .handle_route_command(&json!({
                "action": "import_multi",
                "title": "Combined Artifact Pack",
                "save": true,
                "silent": true,
                "items": [
                    {
                        "info": { "name": "BGI Spot", "map_name": "Teyvat" },
                        "positions": [
                            { "x": -848.24, "y": 2128.02, "type": "teleport" },
                            { "x": -880.0, "y": 2100.0, "type": "target", "action": "investigate" }
                        ]
                    },
                    {
                        "title": "HL Custom",
                        "map_id": 2,
                        "raw": {
                            "retcode": 0,
                            "data": {
                                "sections": [{
                                    "name": "Custom S2",
                                    "system_points": [],
                                    "custom_points": [
                                        { "id": "c_10", "label_id": 0, "x_pos": 150.0, "y_pos": 250.0, "point_name": "Pin 10" }
                                    ]
                                }]
                            }
                        }
                    }
                ]
            }))
            .expect("import_multi");
        assert_eq!(imp["imported"], true);
        assert_eq!(imp["route"]["section_count"], 2);
        assert!(imp["saved_filename"].as_str().is_some());
        assert!(imp.get("path").is_none(), "must not leak filesystem paths");

        // 2. save accepts explicit doc + title override without leaking raw path
        let saved = state
            .handle_route_command(&json!({
                "action": "save",
                "title": "Renamed Route Copy",
                "doc": imp["document"]
            }))
            .expect("save explicit doc");
        assert_eq!(saved["saved"], true);
        assert_eq!(saved["title"], "Renamed Route Copy");
        assert!(saved.get("path").is_none());

        let listed = state
            .handle_route_command(&json!({ "action": "list_saved" }))
            .expect("list_saved");
        assert!(listed["routes"].as_array().unwrap().len() >= 2);

        // 3. build_from_pins runs TSP optimization + clusters near TP 99001
        let built = state
            .handle_route_command(&json!({
                "action": "build_from_pins",
                "title": "My Custom TSP Route",
                "map_id": 2,
                "provider": "hoyolab",
                "optimize": true,
                "cluster_by_teleport": true,
                "max_stops_per_section": 10,
                "save": true,
                "silent": true,
                "pins": [
                    { "id": "p_far", "lat": 220.0, "lng": 160.0, "name": "Far Pin", "is_custom": true },
                    { "id": "p_near", "lat": 205.0, "lng": 108.0, "name": "Near Pin", "is_custom": true }
                ]
            }))
            .expect("build_from_pins");
        assert_eq!(built["built"], true);
        assert_eq!(built["route"]["active"], true);
        let stops = built["document"]["sections"][0]["stops"].as_array().unwrap();
        assert_eq!(stops[0]["kind"], "teleport");
        assert_eq!(stops[1]["id"], "p_near");
        assert_eq!(stops[2]["id"], "p_far");

        // 4. Export by filename reads saved route WITHOUT overwriting active route
        let active_title_before = state
            .handle_route_command(&json!({ "action": "status" }))
            .unwrap()["title"]
            .as_str()
            .unwrap()
            .to_owned();
        let copy_fname = saved["filename"].as_str().unwrap().to_owned();
        let exp_copy = state
            .handle_route_command(&json!({ "action": "export", "filename": copy_fname }))
            .expect("export by filename");
        assert_eq!(exp_copy["doc"]["title"], "Renamed Route Copy");
        let active_title_after = state
            .handle_route_command(&json!({ "action": "status" }))
            .unwrap()["title"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(active_title_after, active_title_before, "export by filename must not overwrite active route");

        // 5. set_auto_pass persists config and updates route status
        let ap = state
            .handle_route_command(&json!({ "action": "set_auto_pass", "enabled": false }))
            .expect("set_auto_pass false");
        assert_eq!(ap["auto_pass_farm"], false);
        assert_eq!(
            state.handle_route_command(&json!({ "action": "status" })).unwrap()["auto_pass_farm"],
            false
        );

        // 6. Save & load_saved progress + reset_saved + init_route_persistence across restart
        let saved_tsp = built["saved_filename"].as_str().unwrap().to_owned();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.mark_collected(Some("p_near"));
        }
        state.persist_active_route_state();
        let listed_prog = state
            .handle_route_command(&json!({ "action": "list_saved" }))
            .unwrap();
        let meta = listed_prog["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["filename"] == saved_tsp)
            .expect("saved tsp in list");
        assert_eq!(meta["is_active"], true);
        assert_eq!(meta["done_count"], 1);

        // Fresh state at same root restores saved route + progress via init_route_persistence
        let state2 = make_test_state_with_db(&root, None, None, None);
        state2.init_route_persistence();
        let st2 = state2
            .handle_route_command(&json!({ "action": "status" }))
            .unwrap();
        assert_eq!(st2["active"], true);
        assert_eq!(st2["title"], "My Custom TSP Route");
        assert_eq!(st2["route_done"], 1);
        assert_eq!(st2["auto_pass_farm"], false, "persisted config auto_pass_farm");

        // A route saved later but never run lists below the one being run.
        let _ = state2
            .handle_route_command(&json!({
                "action": "save",
                "title": "Newest File Never Run",
                "doc": imp["document"]
            }))
            .expect("save newest");
        let order = state2
            .handle_route_command(&json!({ "action": "list_saved" }))
            .unwrap();
        assert_eq!(order["routes"][0]["filename"], json!(saved_tsp));
        let ad = state2
            .handle_route_command(&json!({ "action": "set_auto_detour", "enabled": true }))
            .expect("set_auto_detour true");
        assert_eq!(ad["auto_detour_nearby"], true);
        assert_eq!(
            state2.handle_route_command(&json!({ "action": "status" })).unwrap()["auto_detour_nearby"],
            true
        );

        let root_det = std::path::PathBuf::from(&root);
        let state_det = make_test_state_with_db(&root_det, None, None, None);
        state_det.init_route_persistence();
        assert_eq!(
            state_det.handle_route_command(&json!({ "action": "status" })).unwrap()["auto_detour_nearby"],
            true,
            "persisted config auto_detour_nearby"
        );
        state_det.nav_hud.close();
        state_det.hud_toast.close();
        state_det.guide_fetcher.stop();
        state_det.audio.close();
        state_det.capturer.close();

        // reset_saved zeroes active progress
        let rst = state2
            .handle_route_command(&json!({ "action": "reset_saved", "filename": saved_tsp }))
            .expect("reset_saved");
        assert_eq!(rst["reset"], true);
        let st2_after = state2
            .handle_route_command(&json!({ "action": "status" }))
            .unwrap();
        assert_eq!(st2_after["route_done"], 0);

        state2.nav_hud.close();
        state2.hud_toast.close();
        state2.guide_fetcher.stop();
        state2.audio.close();
        state2.capturer.close();

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn farm_route_restarts_once_respawned_on_reopen_and_while_the_app_stays_open() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_route_respawn_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state_with_db(&root, None, None, None);
        let run = |payload: Value| state.handle_route_command(&payload).expect("route command");

        let imported = run(json!({
            "action": "import_multi",
            "title": "Artifact Line",
            "save": true,
            "silent": true,
            "items": [{
                "info": { "name": "Artifact Line", "map_name": "Teyvat" },
                "positions": [
                    { "x": -880.0, "y": 2100.0, "type": "target", "action": "investigate" },
                    { "x": -980.0, "y": 2100.0, "type": "target", "action": "investigate" }
                ]
            }]
        }));
        let file = imported["saved_filename"].as_str().unwrap().to_owned();
        let finish_hours_ago = |hours: u64| {
            {
                let mut nav = state.nav_controller.lock().unwrap();
                while let Some(id) = nav.current_target().map(|p| p.id.clone()) {
                    nav.mark_collected(Some(&id));
                }
            }
            state.persist_active_route_state();
            let then = current_epoch_ms() - hours * 3_600_000;
            {
                let mut nav = state.nav_controller.lock().unwrap();
                nav.restore_section_completed_at(&BTreeMap::from([(0, then)]));
            }
            let mut rs = state.route_state.lock().unwrap();
            let entry = rs.persisted_state.progress_by_key.get_mut(&file).unwrap();
            entry.updated_at_ms = then;
            entry.section_completed_at_ms = BTreeMap::from([(0, then)]);
        };
        let done = || run(json!({ "action": "status" }))["route_done"].as_u64().unwrap();
        let reopen = || run(json!({ "action": "load_saved", "filename": file, "silent": true }));

        finish_hours_ago(11);
        assert_eq!(reopen()["route_done"], 2, "still on cooldown");

        finish_hours_ago(13);
        assert_eq!(reopen()["route_done"], 0, "respawned: reopened at 0 %");

        // Still loaded from yesterday, the app was never closed.
        finish_hours_ago(13);
        assert_eq!(done(), 2);
        state.restart_respawned_route_in_game();
        assert_eq!(done(), 0);
        let listed = run(json!({ "action": "list_saved" }));
        assert_eq!(listed["routes"][0]["done_count"], 0, "the restart is saved");

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ja_language_localizes_pin_names_in_mmap_fallback_and_wire_payloads() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_ja_pin_loc_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut state = make_test_state_with_db(&root, None, None, None);
        let catalog = HoYoLABLabelCatalog::with_config(gh_net::pin_guide::LabelCatalogConfig {
            fetch_json: Some(Arc::new(|url| {
                let name18 = if url.contains("lang=ja-jp") {
                    "精巧な宝箱"
                } else {
                    "Rương Cao Cấp"
                };
                Ok(json!({
                    "retcode": 0,
                    "data": {
                        "tree": [{
                            "id": 1,
                            "name": "Root",
                            "children": [{ "id": 18, "name": name18 }]
                        }]
                    }
                }))
            })),
            ..Default::default()
        });
        catalog.fetch_sync(2, Some("ja")).expect("seed ja labels");
        Arc::get_mut(&mut state).expect("unique Arc").label_catalog = catalog;
        let _ = set_language(Some("ja"), None);

        let vi_pin = NavPin {
            id: "106195".to_owned(),
            map_id: 2,
            lat: -4601.0,
            lng: -8206.0,
            name: "Rương Cao Cấp".to_owned(),
            category: "18".to_owned(),
            label_id: Some(18),
            ..Default::default()
        };
        assert_eq!(state.resolve_pin_display_name(&vi_pin, "ja"), "精巧な宝箱");

        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.lock_target_pin(vi_pin.clone());
        }

        let wire = state.active_target_wire_json();
        assert_eq!(wire["name"], "精巧な宝箱");
        assert_eq!(wire["category"], "精巧な宝箱");

        let fb = state
            .build_mmap_fallback_scene(
                RectI32 {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                MMapOverlayMode::Full,
                "ja",
                false,
            )
            .expect("mmap fallback scene");
        assert!(
            fb.banner
                .as_ref()
                .is_some_and(|(title, _)| title.contains("精巧な宝箱")),
            "expected JA banner title containing 精巧な宝箱, got {:?}",
            fb.banner
        );

        let lan = state.build_lan_state_payload();
        assert_eq!(lan["target_pin"]["name"], "精巧な宝箱");

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shrine_of_depths_wire_and_display_names_for_appsample_and_hoyolab() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_shrine_loc_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut state = make_test_state_with_db(&root, None, None, None);
        let catalog = HoYoLABLabelCatalog::with_config(gh_net::pin_guide::LabelCatalogConfig {
            fetch_json: Some(Arc::new(|url| {
                let (n8, n9) = if url.contains("lang=ru-ru") {
                    ("Мондштадт", "Ли Юэ")
                } else {
                    ("Mondstadt", "Liyue")
                };
                Ok(json!({
                    "retcode": 0,
                    "data": {
                        "tree": [{
                            "id": 186,
                            "name": "Puzzle Chest",
                            "children": [
                                { "id": 8, "name": n8 },
                                { "id": 9, "name": n9 }
                            ]
                        }]
                    }
                }))
            })),
            ..Default::default()
        });
        catalog.fetch_sync(2, Some("en")).expect("seed en labels");
        catalog.fetch_sync(2, Some("ru")).expect("seed ru labels");
        Arc::get_mut(&mut state).expect("unique Arc").label_catalog = catalog;

        let as_shrine = NavPin {
            id: "appsample:50001".to_owned(),
            map_id: 2,
            name: "Shrine of Depths".to_owned(),
            category: "Shrine of Depths".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            state.resolve_pin_display_name(&as_shrine, "en"),
            "Shrine of Depths"
        );
        let as_wire_en = state.localized_pin_for_wire(&as_shrine, "en");
        assert_eq!(as_wire_en.name, "Shrine of Depths");
        assert_eq!(as_wire_en.category, "Shrine of Depths");

        assert_eq!(
            state.resolve_pin_display_name(&as_shrine, "ru"),
            "Усыпальница глубин"
        );
        let as_wire_ru = state.localized_pin_for_wire(&as_shrine, "ru");
        assert_eq!(as_wire_ru.name, "Усыпальница глубин");
        assert_eq!(as_wire_ru.category, "Усыпальница глубин");

        let hoyo8 = NavPin {
            id: "50001".to_owned(),
            map_id: 2,
            name: "Mondstadt".to_owned(),
            category: "Mondstadt".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            state.resolve_pin_display_name(&hoyo8, "en"),
            "Mondstadt Shrine of Depths"
        );
        assert_eq!(
            state.localized_pin_for_wire(&hoyo8, "en").category,
            "Mondstadt Shrine of Depths"
        );
        assert_eq!(
            state.resolve_pin_display_name(&hoyo8, "ru"),
            "Усыпальница глубин Мондштадта"
        );
        assert_eq!(
            state.localized_pin_for_wire(&hoyo8, "ru").category,
            "Усыпальница глубин Мондштадта"
        );

        let hoyo9 = NavPin {
            id: "50002".to_owned(),
            map_id: 2,
            name: "Liyue".to_owned(),
            category: "Liyue".to_owned(),
            label_id: Some(9),
            ..Default::default()
        };
        assert_eq!(
            state.resolve_pin_display_name(&hoyo9, "en"),
            "Liyue Shrine of Depths"
        );
        assert_eq!(
            state.resolve_pin_display_name(&hoyo9, "ru"),
            "Усыпальница глубин Ли Юэ"
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn route_stop_guide_pin_id_fetches_hoyolab_and_falls_back_to_nearby_appsample() {
        use gh_net::pin_guide::{PinGuideConfig, PinGuideFetcher};
        use std::io::Cursor;

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_route_guide_2tier_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let cache_dir = root.join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();

        let pts = json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 777001, "label_id": 114, "x_pos": 100.0, "y_pos": 205.0, "point_group": null },
                    { "id": 777002, "label_id": 114, "x_pos": 300.0, "y_pos": 405.0, "point_group": null }
                ]
            }
        });
        std::fs::write(
            cache_dir.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&pts).unwrap(),
        )
        .unwrap();

        let fetcher = PinGuideFetcher::with_config(PinGuideConfig {
            lang_getter: Arc::new(|| "en".to_owned()),
            fetch_json: Some(Arc::new(|url| {
                if url.contains("point_id=777001") {
                    Ok(json!({
                        "retcode": 0,
                        "data": {
                            "info": {
                                "content": "Behind the box",
                                "img": "https://upload-os-bbs.hoyoverse.com/art1.png"
                            }
                        }
                    }))
                } else if url.contains("point_id=777002") {
                    Ok(json!({
                        "retcode": 0,
                        "data": {
                            "info": {
                                "content": "Under roof",
                                "img": ""
                            }
                        }
                    }))
                } else if url.contains("cache-v2.lemonapi.com/comments/v2") {
                    Ok(json!({
                        "data": {
                            "summary": { "content": "Look down" },
                            "comments": [
                                { "content": "Here", "lang": "en", "vote": 5, "image": "/gim/comments/o17/999/shot1.jpg" },
                                { "content": "Alt", "lang": "en", "vote": 2, "image": "/gim/comments/o17/999/shot2.jpg" }
                            ]
                        }
                    }))
                } else {
                    Err(format!("unexpected json url: {url}"))
                }
            })),
            fetch_bytes: Some(Arc::new(|_url| {
                let mut out = Cursor::new(Vec::new());
                let img = image::RgbImage::new(640, 360);
                image::DynamicImage::ImageRgb8(img)
                    .write_to(&mut out, image::ImageFormat::Png)
                    .unwrap();
                Ok(out.into_inner())
            })),
            ..Default::default()
        });

        let state = make_test_state_with_guide_fetcher(&root, fetcher);
        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Artifact Test",
                    "map_id": 2,
                    "source": { "provider": "bettergi", "path_id": "bgi_artifacts_a" },
                    "sections": [{
                        "index": 0,
                        "name": "S1",
                        "stops": [
                            { "id": "bgi:r:0", "kind": "collectible", "lat": 200.0, "lng": 100.0, "name": "Art #1" },
                            { "id": "bgi:r:1", "kind": "collectible", "lat": 400.0, "lng": 300.0, "name": "Art #2" }
                        ]
                    }]
                }
            }))
            .unwrap();

        let (stop1, stop2) = {
            let nav = state.nav_controller.lock().unwrap();
            (
                nav.get_pin("bgi:r:0").unwrap().clone(),
                nav.get_pin("bgi:r:1").unwrap().clone(),
            )
        };
        assert_eq!(stop1.guide_pin_id.as_deref(), Some("777001"));
        assert_eq!(stop2.guide_pin_id.as_deref(), Some("777002"));

        // Tier 1: Stop 1 fetches HoYoLAB guide image while preserving `bgi:r:0` id.
        state.ensure_guide(Some(&stop1));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let img = state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("bgi:r:0")
                .map(|p| p.image_url.clone())
                .unwrap_or_default();
            if !img.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        {
            let nav = state.nav_controller.lock().unwrap();
            let p1 = nav.get_pin("bgi:r:0").unwrap();
            assert_eq!(p1.id, "bgi:r:0");
            assert_eq!(p1.image_url, "https://upload-os-bbs.hoyoverse.com/art1.png");
            assert_eq!(p1.description, "Behind the box");
        }

        // Tier 2: Register nearby AppSample pin for Stop 2, mark Stop 1 done so Stop 2 is target.
        state
            .guide_fetcher
            .register_community_source("appsample:999", CommunitySource::appsample("o17", "999").unwrap());
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(
                vec![NavPin {
                    id: "appsample:999".to_owned(),
                    map_id: 2,
                    lat: 405.0,
                    lng: 300.0,
                    name: "Nearby AppSample".to_owned(),
                    ..Default::default()
                }],
                false,
                None,
            );
            nav.mark_collected(Some("bgi:r:0"));
            assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("bgi:r:1"));
        }

        let stop2_cur = state
            .nav_controller
            .lock()
            .unwrap()
            .current_target()
            .cloned()
            .unwrap();
        state.ensure_guide(Some(&stop2_cur));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let img = state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("bgi:r:1")
                .map(|p| p.image_url.clone())
                .unwrap_or_default();
            if img.contains("shot1.jpg") {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        {
            let nav = state.nav_controller.lock().unwrap();
            let p2 = nav.get_pin("bgi:r:1").unwrap();
            assert_eq!(
                p2.image_url,
                "https://game-cdn.appsample.com/gim/comments/o17/999/shot1.jpg"
            );
            assert!(
                p2.description.contains("Under roof"),
                "HoYoLAB text should be preserved in AppSample fallback: {}",
                p2.description
            );
        }

        // Alt+N cycles suggestion on the route stop to shot2.jpg
        state.handle_nav_guide_next_hotkey();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let img = state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("bgi:r:1")
                .map(|p| p.image_url.clone())
                .unwrap_or_default();
            if img.contains("shot2.jpg") {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let p2_after = state
            .nav_controller
            .lock()
            .unwrap()
            .get_pin("bgi:r:1")
            .unwrap()
            .clone();
        assert_eq!(
            p2_after.image_url,
            "https://game-cdn.appsample.com/gim/comments/o17/999/shot2.jpg"
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn route_command_set_sections_enabled_and_only_enabled_export_save() {
        let root = std::env::temp_dir().join(format!(
            "gh_app_set_sections_enabled_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state_with_db(&root, None, None, None);

        let loaded = state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Large Farming Pack",
                    "map_id": 2,
                    "sections": [
                        {
                            "index": 0,
                            "name": "Mondstadt A",
                            "stops": [{ "id": "bgi:s0:1", "kind": "collectible", "lat": 10.0, "lng": 20.0 }]
                        },
                        {
                            "index": 1,
                            "name": "Liyue B",
                            "stops": [{ "id": "bgi:s1:1", "kind": "collectible", "lat": 300.0, "lng": 400.0 }]
                        },
                        {
                            "index": 2,
                            "name": "Inazuma C",
                            "stops": [{ "id": "bgi:s2:1", "kind": "collectible", "lat": 600.0, "lng": 700.0 }]
                        }
                    ]
                }
            }))
            .unwrap();
        assert_eq!(loaded["section_count"], 3);
        assert_eq!(loaded["enabled_section_count"], 3);

        // Disable active section 0 and section 2 -> switches active_section to 1.
        let updated = state
            .handle_route_command(&json!({
                "action": "set_sections_enabled",
                "disabled_indices": [0, 2],
            }))
            .unwrap();
        assert_eq!(updated["enabled_section_count"], 1);
        assert_eq!(updated["active_section"], 1);
        assert_eq!(updated["sections_summary"][0]["enabled"], false);
        assert_eq!(updated["sections_summary"][1]["enabled"], true);
        assert_eq!(updated["sections_summary"][2]["enabled"], false);

        // Attempting to disable every section returns InvalidArgument.
        assert!(
            state
                .handle_route_command(&json!({
                    "action": "set_sections_enabled",
                    "enabled_indices": [],
                }))
                .is_err()
        );

        // Export with only_enabled returns only Liyue B, while active route keeps all 3 sections.
        let exported = state
            .handle_route_command(&json!({
                "action": "export",
                "only_enabled": true,
            }))
            .unwrap();
        let exp_secs = exported["doc"]["sections"].as_array().unwrap();
        assert_eq!(exp_secs.len(), 1);
        assert_eq!(exp_secs[0]["name"], "Liyue B");

        // Save with only_enabled persists trimmed doc without clobbering active route sections.
        let saved = state
            .handle_route_command(&json!({
                "action": "save",
                "only_enabled": true,
                "title": "Liyue Only Subset",
            }))
            .unwrap();
        assert_eq!(saved["saved"], true);
        let saved_fname = saved["filename"].as_str().unwrap();
        let saved_doc =
            gh_core::route_doc::load_saved_route(&state.paths.routes_dir(), saved_fname, None)
                .unwrap();
        assert_eq!(saved_doc.sections.len(), 1);
        assert_eq!(saved_doc.sections[0].name, "Liyue B");

        let still_active = state.handle_route_command(&json!({ "action": "status" })).unwrap();
        assert_eq!(still_active["section_count"], 3);

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn route_command_reset_section_preserves_other_sections_and_persists() {
        let root = std::env::temp_dir().join(format!(
            "gh_app_reset_section_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state_with_db(&root, None, None, None);

        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Section Reset Pack",
                    "map_id": 2,
                    "sections": [
                        {
                            "index": 0,
                            "name": "Sec 1",
                            "stops": [
                                { "id": "tp_shared", "kind": "teleport", "lat": 0.0, "lng": 0.0 },
                                { "id": "bgi:s0:1", "kind": "collectible", "lat": 10.0, "lng": 20.0 }
                            ]
                        },
                        {
                            "index": 1,
                            "name": "Sec 2",
                            "stops": [
                                { "id": "tp_shared", "kind": "teleport", "lat": 0.0, "lng": 0.0 },
                                { "id": "bgi:s1:1", "kind": "collectible", "lat": 300.0, "lng": 400.0 }
                            ]
                        }
                    ]
                }
            }))
            .unwrap();

        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.mark_collected(Some("bgi:s0:1"));
            assert!(nav.select_route_section(1));
            nav.mark_collected(Some("bgi:s1:1"));
        }
        state.persist_active_route_state();

        // Reset active section 1 only (omitting section_index defaults to active section)
        let res = state
            .handle_route_command(&json!({ "action": "reset_section" }))
            .expect("reset_section active");
        assert_eq!(res["active_section"], 1);
        assert_eq!(res["section_done"], 0);
        assert_eq!(res["route_done"], 1);
        assert_eq!(res["sections_summary"][0]["done"], 1);
        assert_eq!(res["sections_summary"][1]["done"], 0);

        // Fresh state from persisted route_state.json keeps section 0 done and section 1 reset.
        let state2 = make_test_state_with_db(&root, None, None, None);
        state2.init_route_persistence();
        let st2 = state2.handle_route_command(&json!({ "action": "status" })).unwrap();
        assert_eq!(st2["active_section"], 1);
        assert_eq!(st2["route_done"], 1);
        assert_eq!(st2["sections_summary"][0]["done"], 1);
        assert_eq!(st2["sections_summary"][1]["done"], 0);

        // Resetting out-of-bounds section_index returns error.
        assert!(
            state2
                .handle_route_command(&json!({ "action": "reset_section", "section_index": 9 }))
                .is_err()
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        state2.nav_hud.close();
        state2.hud_toast.close();
        state2.guide_fetcher.stop();
        state2.audio.close();
        state2.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn route_waypoint_alt_f_passes_locally_without_marking_or_broadcasting_and_alt_e_wraps_collectibles() {
        use gh_net::pin_guide::{PinGuideConfig, PinGuideFetcher};
        use std::io::Cursor;

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wp_alt_fe_test_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let fetcher = PinGuideFetcher::with_config(PinGuideConfig {
            lang_getter: Arc::new(|| "en".to_owned()),
            fetch_json: Some(Arc::new(|url| {
                if url.contains("point_id=777001") {
                    Ok(json!({
                        "retcode": 0,
                        "data": { "info": { "content": "Spot 1", "img": "https://upload-os-bbs.hoyoverse.com/s1.png" } }
                    }))
                } else if url.contains("point_id=777002") {
                    Ok(json!({
                        "retcode": 0,
                        "data": { "info": { "content": "Spot 2", "img": "https://upload-os-bbs.hoyoverse.com/s2.png" } }
                    }))
                } else {
                    Err(format!("unexpected json url: {url}"))
                }
            })),
            fetch_bytes: Some(Arc::new(|_url| {
                let mut out = Cursor::new(Vec::new());
                let img = image::RgbImage::new(640, 360);
                image::DynamicImage::ImageRgb8(img)
                    .write_to(&mut out, image::ImageFormat::Png)
                    .unwrap();
                Ok(out.into_inner())
            })),
            ..Default::default()
        });

        let state = make_test_state_with_guide_fetcher(&root, fetcher);
        let port = state.server.start().await.unwrap();
        let _hb = http_get_json(port, "/poll?since=-1").await;

        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Nav-only Separation",
                    "map_id": 2,
                    "sections": [{
                        "index": 0,
                        "name": "S1",
                        "stops": [
                            { "id": "119", "kind": "teleport", "lat": 0.0, "lng": 0.0, "name": "TP" },
                            { "id": "wp1", "kind": "waypoint", "lat": 10.0, "lng": 0.0, "name": "Way 1" },
                            { "id": "bgi:s1:1", "kind": "collectible", "lat": 20.0, "lng": 0.0, "name": "Art #1", "guide_pin_id": "777001" },
                            { "id": "wp2", "kind": "waypoint", "lat": 30.0, "lng": 0.0, "name": "Way 2" },
                            { "id": "bgi:s1:2", "kind": "collectible", "lat": 40.0, "lng": 0.0, "name": "Art #2", "guide_pin_id": "777002" }
                        ],
                        "edges": [[0, 1], [1, 2], [2, 3], [3, 4]]
                    }]
                }
            }))
            .unwrap();

        let mut cur_seq = state.server.latest_seq();

        // Alt+F on TP passes it locally without collecting or emitting NAV_MARK_PIN.
        state.handle_nav_mark_hotkey();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            assert!(!nav.collected_ids().contains("119"));
            assert!(nav.is_route_stop_done("119"));
            assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp1"));
            assert_eq!(nav.route_progress(), Some((1, 2)));
        }
        assert_eq!(
            state.nav_hud.flash_text(),
            Some(t("hud.flash.waypoint_passed", &[("name", "TP")]))
        );
        let end_seq = state.server.latest_seq();
        assert!(end_seq > cur_seq, "passing waypoint should emit ROUTE_UPDATED");
        while cur_seq < end_seq {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            cur_seq = ev["_seq"].as_u64().unwrap_or(end_seq);
            assert_ne!(
                ev["type"].as_str(),
                Some("NAV_MARK_PIN"),
                "waypoint/teleport must never emit NAV_MARK_PIN: {ev}"
            );
        }

        // Undo restores TP cleanly.
        state.handle_nav_undo_hotkey();
        assert_eq!(
            state.nav_controller.lock().unwrap().current_target().map(|p| p.id.as_str()),
            Some("119")
        );

        // Alt+E cycles collectibles only (col1 -> col2 -> col1) and triggers ensure_guide.
        state.handle_nav_next_hotkey();
        assert_eq!(
            state.nav_controller.lock().unwrap().current_target().map(|p| p.id.as_str()),
            Some("bgi:s1:1")
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("bgi:s1:1")
                .is_some_and(|p| p.image_url == "https://upload-os-bbs.hoyoverse.com/s1.png")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("bgi:s1:1")
                .map(|p| p.image_url.as_str()),
            Some("https://upload-os-bbs.hoyoverse.com/s1.png")
        );

        state.handle_nav_next_hotkey();
        assert_eq!(
            state.nav_controller.lock().unwrap().current_target().map(|p| p.id.as_str()),
            Some("bgi:s1:2")
        );
        state.handle_nav_next_hotkey();
        assert_eq!(
            state.nav_controller.lock().unwrap().current_target().map(|p| p.id.as_str()),
            Some("bgi:s1:1")
        );

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn route_waypoint_and_teleport_preview_upcoming_collectible_guide() {
        use gh_net::pin_guide::{PinGuideConfig, PinGuideFetcher};
        use std::io::Cursor;

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wp_preview_test_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let fetcher = PinGuideFetcher::with_config(PinGuideConfig {
            lang_getter: Arc::new(|| "en".to_owned()),
            fetch_json: Some(Arc::new(|url| {
                if url.contains("point_id=777001") {
                    Ok(json!({
                        "retcode": 0,
                        "data": { "info": { "content": "Under cart", "img": "https://upload-os-bbs.hoyoverse.com/art1.png" } }
                    }))
                } else if url.contains("point_id=777002") {
                    Ok(json!({
                        "retcode": 0,
                        "data": { "info": { "content": "Near tent", "img": "https://upload-os-bbs.hoyoverse.com/art2.png" } }
                    }))
                } else {
                    Err(format!("unexpected json url: {url}"))
                }
            })),
            fetch_bytes: Some(Arc::new(|_url| {
                let mut out = Cursor::new(Vec::new());
                let img = image::RgbImage::new(640, 360);
                image::DynamicImage::ImageRgb8(img)
                    .write_to(&mut out, image::ImageFormat::Png)
                    .unwrap();
                Ok(out.into_inner())
            })),
            ..Default::default()
        });

        let state = make_test_state_with_guide_fetcher(&root, fetcher);
        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Preview Upcoming",
                    "map_id": 2,
                    "sections": [{
                        "index": 0,
                        "name": "S1",
                        "stops": [
                            { "id": "119", "kind": "teleport", "lat": 0.0, "lng": 0.0, "name": "TP" },
                            { "id": "wp1", "kind": "waypoint", "lat": 10.0, "lng": 0.0, "name": "Way 1" },
                            { "id": "bgi:s1:1", "kind": "collectible", "lat": 20.0, "lng": 0.0, "name": "Art #1", "guide_pin_id": "777001" },
                            { "id": "wp2", "kind": "waypoint", "lat": 30.0, "lng": 0.0, "name": "Way 2" },
                            { "id": "bgi:s1:2", "kind": "collectible", "lat": 40.0, "lng": 0.0, "name": "Art #2", "guide_pin_id": "777002" }
                        ],
                        "edges": [[0, 1], [1, 2], [2, 3], [3, 4]]
                    }]
                }
            }))
            .unwrap();

        let wp1 = state.nav_controller.lock().unwrap().get_pin("wp1").unwrap().clone();
        state.ensure_guide(Some(&wp1));

        let expected_lead1 = t("hud.guide.upcoming_stop", &[("name", "Art #1")]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let nav = state.nav_controller.lock().unwrap();
            let wp_ready = nav
                .get_pin("wp1")
                .is_some_and(|p| p.image_url == "https://upload-os-bbs.hoyoverse.com/art1.png");
            let col_ready = nav
                .get_pin("bgi:s1:1")
                .is_some_and(|p| p.image_url == "https://upload-os-bbs.hoyoverse.com/art1.png");
            if wp_ready && col_ready {
                break;
            }
            drop(nav);
            std::thread::sleep(Duration::from_millis(15));
        }

        {
            let nav = state.nav_controller.lock().unwrap();
            let p_wp1 = nav.get_pin("wp1").unwrap();
            assert_eq!(p_wp1.image_url, "https://upload-os-bbs.hoyoverse.com/art1.png");
            assert!(p_wp1.description.starts_with(&expected_lead1));
            assert!(p_wp1.description.contains("Under cart"));

            // Collectible itself keeps clean description without "upcoming stop" prefix.
            let p_col1 = nav.get_pin("bgi:s1:1").unwrap();
            assert_eq!(p_col1.image_url, "https://upload-os-bbs.hoyoverse.com/art1.png");
            assert_eq!(p_col1.description, "Under cart");
        }

        // Mark Art #1 done: wp1 and wp2 now preview Art #2 (overwriting stale art1.png on wp1).
        state.nav_controller.lock().unwrap().mark_collected(Some("bgi:s1:1"));
        let wp1_after = state.nav_controller.lock().unwrap().get_pin("wp1").unwrap().clone();
        state.ensure_guide(Some(&wp1_after));

        let expected_lead2 = t("hud.guide.upcoming_stop", &[("name", "Art #2")]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("wp1")
                .is_some_and(|p| p.image_url == "https://upload-os-bbs.hoyoverse.com/art2.png")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        {
            let nav = state.nav_controller.lock().unwrap();
            let p_wp1 = nav.get_pin("wp1").unwrap();
            assert_eq!(p_wp1.image_url, "https://upload-os-bbs.hoyoverse.com/art2.png");
            assert!(p_wp1.description.starts_with(&expected_lead2));
            assert!(p_wp1.description.contains("Near tent"));
        }

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nav_floor_hotkey_cycles_overlapping_floors_surface_and_auto() {
        use gh_core::multimap::{FloorEntry, FloorOverlayMeta, MapMeta, PointGroupEntry};

        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh_app_state_nav_floor_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let overlay = FloorOverlayMeta {
            url: "https://example.com/floor.png".to_owned(),
            l_x: -100.0,
            r_x: 100.0,
            l_y: -100.0,
            r_y: 100.0,
            ..Default::default()
        };
        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                point_groups: vec![PointGroupEntry {
                    id: 300,
                    map_id: 2,
                    floors: vec![
                        FloorEntry {
                            id: 101,
                            floor_name: "Upper Cave".to_owned(),
                            floor_name_short: "B1".to_owned(),
                            overlay: Some(overlay.clone()),
                            index: 0,
                            ..Default::default()
                        },
                        FloorEntry {
                            id: 102,
                            floor_name: "Lower Cave".to_owned(),
                            floor_name_short: "B2".to_owned(),
                            overlay: Some(overlay),
                            index: 1,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let db = Arc::new(MultimapDb {
            maps,
            ..Default::default()
        });
        let state = make_test_state_full(
            &root,
            None,
            None,
            Some(db),
            Some(Arc::new(NoPixelsCapturer)),
            None,
            None,
        );

        // 1. No position -> warning flash hud.flash.floor_no_pos.
        state.handle_nav_floor_hotkey();
        assert_eq!(state.nav_hud.flash_text(), Some(t("hud.flash.floor_no_pos", &[])));

        // 2. Position outside any cave overlay -> info flash hud.flash.floor_no_cave.
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "world_x": 5000.0,
                "world_y": 5000.0,
                "is_underground": false,
                "floor_id": null,
            }));
        }
        state.handle_nav_floor_hotkey();
        assert_eq!(state.nav_hud.flash_text(), Some(t("hud.flash.floor_no_cave", &[])));

        // 3. Position inside overlapping B1/B2 cave starting from Surface:
        //    B1 (101) -> B2 (102) -> Surface (None) -> Auto unlocked.
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "world_x": 0.0,
                "world_y": 0.0,
                "is_underground": false,
                "floor_id": null,
            }));
        }

        // Press 1 -> locks B1 (101)
        state.handle_nav_floor_hotkey();
        {
            let gs = state.game_state.lock().unwrap();
            let lp = gs.last_pos.as_ref().unwrap();
            assert_eq!(lp["is_underground"], json!(true));
            assert_eq!(lp["floor_id"], json!(101));
        }
        assert!(state.floor_cycle.lock().unwrap().is_some());

        // Press 2 -> locks B2 (102)
        state.handle_nav_floor_hotkey();
        {
            let gs = state.game_state.lock().unwrap();
            let lp = gs.last_pos.as_ref().unwrap();
            assert_eq!(lp["is_underground"], json!(true));
            assert_eq!(lp["floor_id"], json!(102));
        }

        // Press 3 -> Surface locked (is_underground = false, floor_id = null)
        state.handle_nav_floor_hotkey();
        {
            let gs = state.game_state.lock().unwrap();
            let lp = gs.last_pos.as_ref().unwrap();
            assert_eq!(lp["is_underground"], json!(false));
            assert_eq!(lp["floor_id"], Value::Null);
        }

        // Press 4 -> unlocks back to Auto
        state.handle_nav_floor_hotkey();
        assert!(state.floor_cycle.lock().unwrap().is_none());
        assert_eq!(
            state.nav_hud.flash_text(),
            Some(t("hud.flash.manual_floor_unlocked", &[]))
        );

        // Press again while unlocked -> starts cycle anew (locks B1), and external clear resets it.
        state.handle_nav_floor_hotkey();
        assert!(state.floor_cycle.lock().unwrap().is_some());
        assert!(state.clear_floor_cycle());
        assert!(state.floor_cycle.lock().unwrap().is_none());

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reload_tracking_stack_swaps_live_assets_atomically_without_deadlock() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_reload_stack_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = make_test_state(&root);
        let radar_src = AppRadarAssetSource {
            live_assets: Arc::clone(&state.live_assets),
            icon_cache: state.pin_icon_cache.clone(),
        };
        assert_eq!(state.maps_db().maps.len(), 0);
        assert_eq!(radar_src.maps_db().maps.len(), 0);
        assert!(state.locator().is_none());

        let data_dir = root.join("synthetic_data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let mm_json = json!({
            "version": "4.0.0",
            "maps": {
                "2": {
                    "id": 2,
                    "name": "Teyvat Reloaded",
                    "priority": 1,
                    "detail_v2": {
                        "total_size": [512, 512],
                        "padding": [0, 0],
                        "origin": [256, 256],
                        "map_version": "v_reload",
                        "min_zoom": -2,
                        "max_zoom": 0
                    },
                    "areas": [],
                    "waypoints": [{
                        "id": 1,
                        "label_id": 2,
                        "x_pos": 0.0,
                        "y_pos": 0.0
                    }],
                    "point_groups": []
                }
            }
        });
        std::fs::write(
            data_dir.join("multimap_v4.json"),
            serde_json::to_string(&mm_json).unwrap(),
        )
        .unwrap();

        let mut opts = crate::tracking_stack::TrackingStackOptions::for_live(&state.paths, true, None);
        opts.explicit_data_dir = Some(data_dir);
        let stack = crate::tracking_stack::build_tracking_stack(opts).expect("build stack");
        let expected_loc = Arc::clone(&stack.locator);
        state.reload_tracking_stack(stack);

        assert_eq!(state.maps_db().map_name(2), Some("Teyvat Reloaded"));
        assert_eq!(radar_src.maps_db().map_name(2), Some("Teyvat Reloaded"));
        assert!(state.locator().is_some());
        assert!(Arc::ptr_eq(&state.locator().unwrap(), &expected_loc));
        assert!(state.tracker.lock().unwrap().is_some());

        let assets = state.live_assets();
        assets.hd_provider.close();
        assets.ug_provider.close();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn guide_video_default_off_then_video_first_and_alt_n_steps_to_images_only() {
        let root = std::env::temp_dir().join(format!(
            "gh_guide_video_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root);
        let state = make_test_state(&root);
        assert!(!state.is_guide_video_enabled());

        let mut pin = NavPin::new("kongying:999001", "Luxurious Chest", 10.0, 20.0);
        pin.video_url = "https://www.bilibili.com/video/BV1xx411c7mD?t=42".to_owned();
        pin.image_url = "https://act-upload.hoyoverse.com/test.png".to_owned();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(vec![pin.clone()], false, None);
            let _ = nav.select_target(&pin.id);
        }

        // Default OFF: Alt+H opens image guide only, never activating video.
        state.handle_nav_guide_hotkey();
        assert!(state.nav_hud.is_guide_open());
        assert!(!state.nav_hud.is_guide_video_active());
        state.handle_nav_guide_hotkey(); // zoom (cycle)
        state.handle_nav_guide_hotkey(); // close
        assert!(!state.nav_hud.is_guide_open());

        // Turn toggle ON via /set_nav_hud.
        let res = state
            .set_nav_hud(&json!({ "nav_hud_guide_video_enabled": true }))
            .expect("enable guide video");
        assert_eq!(res["nav_hud_guide_video_enabled"], json!(true));
        assert!(state.is_guide_video_enabled());

        // No browser connected: Alt+H stays pure-Rust image guide only (never starts video).
        state.handle_nav_guide_hotkey();
        assert!(state.nav_hud.is_guide_open());
        assert!(!state.nav_hud.is_guide_video_active());
        state.handle_nav_guide_hotkey(); // zoom
        state.handle_nav_guide_hotkey(); // close

        // Connect a browser poll client -> Alt+H opens Video FIRST.
        let port = state.server.start().await.unwrap();
        let _ = http_get_json(port, "/poll?since=-1").await;
        state.handle_nav_guide_hotkey();
        assert!(state.nav_hud.is_guide_open());
        assert!(state.nav_hud.is_guide_video_active());
        let sid = state.guide_video_state.lock().unwrap().active_session_id;
        assert!(sid > 0);

        // Stale session frame is dropped BEFORE JPEG decode (even invalid bytes!).
        let stale = state
            .ingest_guide_video_frame(&json!({ "session_id": sid + 99 }), b"not-a-jpeg")
            .expect("stale frame handled cleanly");
        assert_eq!(stale["dropped"], json!("stale_session"));

        // Valid tiny JPEG for active session is accepted.
        let mut jpeg = Vec::new();
        {
            let img = image::RgbImage::from_pixel(32, 18, image::Rgb([40, 120, 200]));
            let mut cursor = std::io::Cursor::new(&mut jpeg);
            img.write_to(&mut cursor, image::ImageFormat::Jpeg)
                .expect("encode jpeg");
        }
        let ok = state
            .ingest_guide_video_frame(
                &json!({
                    "session_id": sid,
                    "t": 42.5,
                    "dur": 120.0,
                    "paused": false,
                    "muted": true,
                    "state": "playing"
                }),
                &jpeg,
            )
            .expect("valid jpeg accepted");
        assert_eq!(ok["ok"], json!(true));

        // Optimistic PlayPause + ToggleMute control clicks do not panic and keep session active.
        state.handle_guide_video_control_action(GuideVideoControlAction::PlayPause);
        state.handle_guide_video_control_action(GuideVideoControlAction::ToggleMute);
        assert!(state.nav_hud.is_guide_video_active());

        // First Alt+N switches cleanly from Video to Official Image Guide (Page 1).
        state.handle_nav_guide_next_hotkey();
        assert!(state.nav_hud.is_guide_open());
        assert!(!state.nav_hud.is_guide_video_active());
        assert_eq!(state.guide_video_state.lock().unwrap().active_session_id, 0);
        assert_eq!(
            state
                .guide_video_state
                .lock()
                .unwrap()
                .image_only_pin_id
                .as_deref(),
            Some("kongying:999001")
        );

        // Subsequent Alt+N MUST stay in Images-only mode (never looping back to video!).
        state.handle_nav_guide_next_hotkey();
        assert!(!state.nav_hud.is_guide_video_active());

        // Clicking `[▶ Video]` pill switches back to video cleanly.
        state.handle_guide_video_control_action(GuideVideoControlAction::SwitchToVideo);
        assert!(state.nav_hud.is_guide_video_active());

        // Turning toggle OFF immediately stops active video.
        let _ = state
            .set_nav_hud(&json!({ "nav_hud_guide_video_enabled": false }))
            .expect("disable guide video");
        assert!(!state.nav_hud.is_guide_video_active());
        assert_eq!(state.guide_video_state.lock().unwrap().active_session_id, 0);

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guide_video_commands_reach_the_browser_and_failures_fall_back_to_images() {
        let root = std::env::temp_dir().join(format!(
            "gh_guide_video_cmd_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root);
        let state = make_test_state(&root);
        state.guide_video_state.lock().unwrap().runtime = Some(tokio::runtime::Handle::current());
        let port = state.server.start().await.unwrap();
        let mut seq = http_get_json(port, "/poll?since=-1").await["_seq"].as_u64().unwrap_or(0);
        async fn next_video_cmd(port: u16, seq: &mut u64) -> Value {
            loop {
                let ev = http_get_json(port, &format!("/poll?since={seq}")).await;
                *seq = ev["_seq"].as_u64().unwrap_or(*seq);
                if ev["type"] == json!("GUIDE_VIDEO_CMD") {
                    return ev;
                }
                assert_ne!(ev["type"], json!("HEARTBEAT"), "no video command arrived");
            }
        }

        let pin = |id: &str, t: u32| {
            let mut p = NavPin::new(id, "Luxurious Chest", 10.0, 20.0);
            p.video_url = format!("https://www.bilibili.com/video/BV1xx411c7mD?p=3&t={t}");
            p
        };
        let (a, b) = (pin("kongying:1", 42), pin("kongying:2", 95));
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(vec![a.clone(), b.clone()], false, None);
            let _ = nav.select_target(&a.id);
        }
        let _ = state.mutate_and_save_config(|cfg| {
            cfg.nav_hud_guide_video_enabled = true;
            cfg.hoyolab_sync.auto_check_on_startup = false; // no downloads in this test
        });

        state.handle_nav_guide_hotkey();
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!((&ev["action"], &ev["start_secs"]), (&json!("open"), &json!(42)));
        let sid = ev["session_id"].as_u64().unwrap();

        for done in [false, true] {
            state.handle_guide_video_control_action(GuideVideoControlAction::SeekTo { ms: 90_250, done });
            let ev = next_video_cmd(port, &mut seq).await;
            assert_eq!(ev["action"], json!("seek_abs"));
            assert_eq!((&ev["session_id"], &ev["time_secs"], &ev["final"]), (&json!(sid), &json!(90.25), &json!(done)));
        }
        state.handle_guide_video_control_action(GuideVideoControlAction::RestartTimestamp);
        assert_eq!(next_video_cmd(port, &mut seq).await["time_secs"], json!(42.0));
        assert_eq!(state.nav_hud.guide_video_time_s(), 42.0);

        // Quick seek ±5s stays clamped within the pin's segment [42, 55 - 0.5] and broadcasts seek_abs.
        state.nav_hud.mutate_guide_video_state(|v| {
            v.duration_s = 180.0;
            v.segment_s = Some((42.0, 55.0));
            v.current_time_s = 44.0;
            true
        });
        state.handle_guide_video_control_action(GuideVideoControlAction::SeekDelta { delta_secs: 5 });
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!((&ev["action"], &ev["time_secs"], &ev["final"]), (&json!("seek_abs"), &json!(49.0), &json!(true)));
        state.handle_guide_video_control_action(GuideVideoControlAction::SeekDelta { delta_secs: 10 });
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!(ev["time_secs"], json!(54.5), "+5/+10 must clamp 0.5s before pin segment end");
        state.handle_guide_video_control_action(GuideVideoControlAction::SeekDelta { delta_secs: -20 });
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!(ev["time_secs"], json!(42.0), "-5/-20 must clamp at pin segment start");

        // Playback speed cycle: 1x -> 1.5x -> 2x -> 0.75x -> 1x.
        for expected_rate in [1.5, 2.0, 0.75, 1.0] {
            state.handle_guide_video_control_action(GuideVideoControlAction::CyclePlaybackRate);
            let ev = next_video_cmd(port, &mut seq).await;
            assert_eq!((&ev["action"], &ev["session_id"], &ev["rate"]), (&json!("set_rate"), &json!(sid), &json!(expected_rate)));
        }

        // Three pictures, 150 ms between the last two: one stall, seen by nobody but the stats.
        let picture = json!({ "session_id": sid, "state": "playing", "buf": 41.5, "block": 9.0, "end": 55.0 });
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(32, 18).write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
        for pause_ms in [30, 30, 150] {
            tokio::time::sleep(std::time::Duration::from_millis(pause_ms)).await;
            state.ingest_guide_video_frame(&picture, jpeg.get_ref()).unwrap();
        }

        // "Open in browser" continues where the HUD is.
        state.nav_hud.mutate_guide_video_state(|v| {
            v.current_time_s = 61.8;
            true
        });
        state.handle_guide_video_control_action(GuideVideoControlAction::OpenExternal);
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!(ev["action"], json!("open_external"));
        assert_eq!(ev["url"], json!("https://www.bilibili.com/video/BV1xx411c7mD?p=3&t=61"));

        // The site refuses the video, the browser may not open it, or nothing ever comes back.
        for answer in [Some("unavailable"), Some("no_permission"), None] {
            state.handle_guide_video_control_action(GuideVideoControlAction::SwitchToVideo);
            let ev = next_video_cmd(port, &mut seq).await;
            assert_eq!(ev["action"], json!("open"), "{answer:?}");
            assert!(state.nav_hud.is_guide_video_active());
            if let Some(answer) = answer {
                let meta = json!({ "session_id": ev["session_id"], "state": answer });
                state.ingest_guide_video_frame(&meta, &[]).unwrap();
            }
            assert_eq!(next_video_cmd(port, &mut seq).await["action"], json!("close"), "{answer:?}");
            assert!(!state.nav_hud.is_guide_video_active(), "{answer:?}");
            assert!(state.nav_hud.is_guide_open(), "the image guide stays: {answer:?}");
        }

        // Switching the feature on again, as after allowing the sites, retries this pin at once.
        // (By now the first session is in the stats file.)
        let raw = std::fs::read(state.paths.cache_dir.join("guide_video_stats.json")).unwrap();
        let sessions: Vec<Value> = serde_json::from_slice(&raw).unwrap();
        let first = sessions.iter().find(|s| s["pictures"] == json!(3)).expect("first session");
        assert_eq!((&first["gaps_over_100ms"], &first["least_buffer_s"]), (&json!(1), &json!(41.5)));
        // A running ad is not a failure.
        state.on_guide_video_switched_on();
        state.sync_guide_video_for_current_target();
        let ev = next_video_cmd(port, &mut seq).await;
        let ad = json!({ "session_id": ev["session_id"], "state": "ad" });
        state.ingest_guide_video_frame(&ad, &[]).unwrap();
        tokio::time::sleep(GUIDE_VIDEO_PERMISSION_WAIT + GUIDE_VIDEO_START_WAIT * 2).await;
        assert!(state.nav_hud.is_guide_video_active());

        // Guide closed after watching: the next pin gets ready in the waiting player, once.
        state.nav_hud.set_guide_open(false, None);
        state.stop_guide_video(true, true);
        assert_eq!(next_video_cmd(port, &mut seq).await["action"], json!("close"));
        let _ = state.nav_controller.lock().unwrap().select_target(&b.id);
        state.ensure_guide(Some(&b));
        state.ensure_guide(Some(&b));
        let ev = next_video_cmd(port, &mut seq).await;
        assert_eq!((&ev["action"], &ev["start_secs"]), (&json!("preload"), &json!(95)));
        state.nav_hud.set_guide_open(true, None);
        state.ensure_guide(Some(&b));
        assert_eq!(next_video_cmd(port, &mut seq).await["action"], json!("open"));

        // Hotkeys run on plain threads: the video list must load from there too.
        let map_dir = &state.paths.cache_dir;
        std::fs::create_dir_all(map_dir).unwrap();
        let marker = json!({
            "id": 1, "title": "", "x": 0.0, "y": 0.0, "map_id": 9, "area_code": "",
            "primary_group": "CommonChest", "all_groups": ["CommonChest"], "item_names": "",
            "is_underground": false, "video_path": b.video_url
        });
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        std::fs::write(
            map_dir.join("crossmap_kongying_ref_v1.json"),
            json!({ "fetched_at": now, "item_meta": {}, "anchor_markers": [] }).to_string(),
        )
        .unwrap();
        for (name, markers) in [("catalog", json!([marker])), ("video_extra", json!([]))] {
            std::fs::write(
                map_dir.join(format!("crossmap_kongying_{name}_map9_v1.json")),
                json!({ "fetched_at": now, "map_id": 9, "markers": markers }).to_string(),
            )
            .unwrap();
        }
        let fetching = |st: &AppState| st.guide_video_state.lock().unwrap().kongying_fetching_maps.clone();
        let _ = state.mutate_and_save_config(|cfg| {
            cfg.hoyolab_sync.auto_check_on_startup = true;
            cfg.hoyolab_sync.auto_update_mode = "notify".to_owned();
        });
        let from_hotkey = Arc::clone(&state);
        let started =
            std::thread::spawn(move || from_hotkey.maybe_spawn_kongying_video_hydration(9))
                .join()
                .unwrap();
        assert!(started, "hydration must start without a Tokio context");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        // Only map 9 has a list on disk: with the guide open, finishing it asks the network for the
        // guide's own map, and this test must not wait for that.
        while fetching(&state).contains(&9) {
            assert!(Instant::now() < deadline, "hydration must finish");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn far_pin_confirm_enforces_min_delay_for_hotkey_and_controller() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_state_far_confirm_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(
                vec![
                    NavPin::new("far_1", "Far Chest 1", -44.0, 0.0),
                    NavPin::new("far_2", "Far Chest 2", -46.0, 0.0),
                ],
                true,
                None,
            );
            let g = nav.compute_guidance(0.0, 0.0, None, 2, None, false, "TRACKING", "");
            assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("far_1"));
            assert!(g.target_distance_m.unwrap_or(0.0) > NAV_MARK_CONFIRM_DIST_M);
        }

        // Press 1 arms confirmation without marking.
        state.handle_nav_mark_hotkey();
        assert!(!state.nav_controller.lock().unwrap().collected_ids.contains("far_1"));
        let armed_at = {
            let conf = state.nav_mark_confirm.lock().unwrap();
            assert_eq!(conf.pin_id.as_deref(), Some("far_1"));
            assert!(conf.until.is_some());
            conf.armed_at.expect("armed_at must be set")
        };

        // Immediate press 2 via shared keyboard/controller dispatcher must not confirm or re-arm.
        dispatch_hotkey_action(&state, "nav_mark");
        assert!(!state.nav_controller.lock().unwrap().collected_ids.contains("far_1"));
        assert_eq!(state.nav_mark_confirm.lock().unwrap().armed_at, Some(armed_at));

        // After the minimum read delay, confirming press via shared dispatcher collects the pin.
        {
            let now_s = state.nav_controller.lock().unwrap().now_s();
            let mut conf = state.nav_mark_confirm.lock().unwrap();
            conf.armed_at = Some(now_s - NAV_MARK_CONFIRM_MIN_DELAY_SECS - 0.05);
        }
        dispatch_hotkey_action(&state, "nav_mark");
        assert!(state.nav_controller.lock().unwrap().collected_ids.contains("far_1"));
        {
            let conf = state.nav_mark_confirm.lock().unwrap();
            assert!(conf.pin_id.is_none());
            assert!(conf.armed_at.is_none());
            assert!(conf.until.is_none());
        }

        // Next far pin: expired confirmation must re-arm instead of collecting.
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let g = nav.compute_guidance(0.0, 0.0, None, 2, None, false, "TRACKING", "");
            assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("far_2"));
            assert!(g.target_distance_m.unwrap_or(0.0) > NAV_MARK_CONFIRM_DIST_M);
        }
        dispatch_hotkey_action(&state, "nav_mark");
        assert!(!state.nav_controller.lock().unwrap().collected_ids.contains("far_2"));
        let prev_until = {
            let now_s = state.nav_controller.lock().unwrap().now_s();
            let mut conf = state.nav_mark_confirm.lock().unwrap();
            conf.until = Some(now_s - 0.1);
            conf.until.unwrap()
        };
        dispatch_hotkey_action(&state, "nav_mark");
        assert!(!state.nav_controller.lock().unwrap().collected_ids.contains("far_2"));
        {
            let conf = state.nav_mark_confirm.lock().unwrap();
            assert_eq!(conf.pin_id.as_deref(), Some("far_2"));
            assert!(conf.until.unwrap_or(0.0) > prev_until);
            assert!(conf.armed_at.is_some());
        }

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_browser_local_pin_feed_mark_undo_and_diag_v3() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_no_browser_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();

        let pts = json!({
            "retcode": 0,
            "data": {
                "point_list": [{
                    "id": 900101,
                    "label_id": 5,
                    "x_pos": -5075.0,
                    "y_pos": -7185.0,
                    "display_state": 1,
                    "area_id": 2,
                    "z_level": 0,
                    "icon_sign": 0,
                    "point_group": null
                }]
            }
        });
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&pts).unwrap(),
        )
        .unwrap();
        let tree = json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1,
                    "name": "Oculi",
                    "icon": "",
                    "children": [{
                        "id": 5,
                        "name": "Anemoculus",
                        "icon": "",
                        "children": []
                    }]
                }]
            }
        });
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"),
            serde_json::to_vec(&tree).unwrap(),
        )
        .unwrap();

        assert_eq!(state.pin_source_mode(), "no_browser_local");
        let _ = state
            .handle_local_sync_command(
                "POST",
                &json!({"action": "set_filters", "map_id": 2, "label_ids": [5]}),
            )
            .expect("set_filters");
        let _ = state
            .local_catalog
            .load_or_build_from_disk(2)
            .expect("load map 2");

        state.refresh_local_pins_if_needed(2, -7185.0, -5075.0);
        {
            let mut nav = state.nav_controller.lock().unwrap();
            assert!(nav.get_pin("900101").is_some());
            let _ = nav.select_target("900101");
            assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("900101"));
        }

        // Alt+F marks locally and persists to sync_journal.json; Alt+T undoes cleanly without warning.
        state.handle_nav_mark_hotkey();
        assert!(state.paths.sync_journal_path().is_file());
        assert!(
            state
                .sync_journal
                .lock()
                .unwrap()
                .is_effectively_marked(2, "900101")
        );
        state.handle_nav_undo_hotkey();
        assert!(
            !state
                .sync_journal
                .lock()
                .unwrap()
                .is_effectively_marked(2, "900101")
        );

        let health = state.build_diag_env_health();
        assert_eq!(health["local_pin_store"]["mode"], json!("no_browser_local"));
        assert!(health["sync_journal"].is_object());
        assert_eq!(health["native_ui_perf"]["window_open"], json!(false));

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn world_map_open_video_rejects_unsafe_urls() {
        assert!(safe_verified_guide_video_url("javascript:alert(1)").is_none());
        assert!(safe_verified_guide_video_url("file:///C:/Windows/System32/cmd.exe").is_none());
        assert!(safe_verified_guide_video_url("http://youtu.be/AbCdEf01234").is_none());
        assert!(safe_verified_guide_video_url("https://evil.example/watch?v=AbCdEf01234").is_none());
        assert!(safe_verified_guide_video_url("cmd.exe /c calc").is_none());
        let ok = safe_verified_guide_video_url("https://youtu.be/AbCdEf01234?t=12");
        assert!(ok.is_some());
    }

    #[test]
    fn ingest_snapshot_seeds_empty_hoyolab_filters_without_clobber_or_mismatch() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_ingest_seed_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        let acct_a = "hoyolab:0123456789abcdef";
        let acct_b = "hoyolab:fedcba9876543210";

        // Initial HoYoLAB snapshot seeds empty local_filters for map 2.
        let r1 = state
            .handle_local_sync_command(
                "POST",
                &json!({
                    "action": "ingest_snapshot",
                    "provider": "hoyolab",
                    "account_hash": acct_a,
                    "map_id": 2,
                    "logged_in": true,
                    "marked_ids": [],
                    "active_label_ids": [5, 0, -3, "bad"]
                }),
            )
            .expect("initial ingest");
        assert_eq!(r1["account_mismatch"], json!(false));
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([5])
        );

        // Subsequent non-empty or empty active_label_ids must NOT clobber existing filters.
        let _ = state
            .handle_local_sync_command(
                "POST",
                &json!({
                    "action": "ingest_snapshot",
                    "provider": "hoyolab",
                    "account_hash": acct_a,
                    "map_id": 2,
                    "logged_in": true,
                    "marked_ids": [],
                    "active_label_ids": [17]
                }),
            )
            .expect("second ingest");
        let _ = state
            .handle_local_sync_command(
                "POST",
                &json!({
                    "action": "ingest_snapshot",
                    "provider": "hoyolab",
                    "account_hash": acct_a,
                    "map_id": 2,
                    "logged_in": true,
                    "marked_ids": [],
                    "active_label_ids": []
                }),
            )
            .expect("empty ingest");
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([5])
        );

        // Queue a pending op for acct_a, then send mismatch snapshot for map 9 (empty filters).
        state.record_local_journal_op(2, "900101", PinOpAction::Mark);
        let r_mismatch = state
            .handle_local_sync_command(
                "POST",
                &json!({
                    "action": "ingest_snapshot",
                    "provider": "hoyolab",
                    "account_hash": acct_b,
                    "map_id": 9,
                    "logged_in": true,
                    "marked_ids": [],
                    "active_label_ids": [23]
                }),
            )
            .expect("mismatch ingest");
        assert_eq!(r_mismatch["account_mismatch"], json!(true));
        assert!(state.local_filters.lock().unwrap().active_labels(9).is_empty());

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn world_map_toggle_hotkey_opens_focuses_and_closes_cleanly() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wm_toggle_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);

        // 1. Closed -> open (foreground = true).
        assert!(!state.world_map.is_open());
        state.handle_world_map_toggle_hotkey();
        assert!(state.world_map.is_open());
        assert!(state.world_map.is_foreground());

        // 2. Open in background -> bring to front (does NOT close).
        state.world_map.set_virtual_foreground(false);
        assert!(!state.world_map.is_foreground());
        state.handle_world_map_toggle_hotkey();
        assert!(state.world_map.is_open());
        assert!(state.world_map.is_foreground());

        // 3. Open and foreground -> close cleanly to 0 bytes.
        state.handle_world_map_toggle_hotkey();
        assert!(!state.world_map.is_open());
        let perf = state.world_map.perf_snapshot();
        assert_eq!(perf.surface_bytes, 0);
        assert_eq!(perf.cache_bytes, 0);

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn apply_map_m_anchor_and_manual_anchor_push_position_to_world_map_and_auto_switch_map() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wm_anchor_sync_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);

        state.open_world_map();
        assert_eq!(state.world_map.ui_state_json()["viewed_map_id"], json!(2));

        // M-Map auto-sync on map 7 must update camera AND auto-switch viewed_map_id to 7.
        let res = LocateResult {
            detected: true,
            has_world_coords: true,
            map_id: Some(7),
            map_name: None,
            area_id: None,
            area_name: None,
            world_x: Some(123.5),
            world_y: Some(-45.25),
            lat: Some(-45.25),
            lng: Some(123.5),
            pixel_x: 1280.0,
            pixel_y: 720.0,
            heading: 0.0,
            scale: Some(1.0),
            inliers_count: Some(6),
            rmse: Some(1.0),
            is_underground: false,
            in_game_is_underground: None,
            floor_idx: 0,
            total_floors: 1,
            active_floor_idx: 0,
            surface_idx: 0,
            floor_name: "G".to_owned(),
            floor_short: "G".to_owned(),
            hoyolab_floor_name: None,
            group_id: None,
            group_name: None,
            floor_id: None,
            has_layers: false,
            zoom_ratio_t: None,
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
        state.apply_map_m_anchor_at(&res, 10.0);
        let st_m = state.world_map.ui_state_json();
        assert_eq!(st_m["viewed_map_id"], json!(7));
        assert!((st_m["center_wx"].as_f64().unwrap() - 123.5).abs() < 0.01);
        assert!((st_m["center_wy"].as_f64().unwrap() - -45.25).abs() < 0.01);

        // Manual anchor on map 9 underground must push immediately (bypassing throttle).
        state
            .apply_manual_anchor(9, -310.0, 220.0, true, None, Some(102), Some("B1"), false)
            .expect("manual anchor");
        let st_man = state.world_map.ui_state_json();
        assert_eq!(st_man["viewed_map_id"], json!(9));
        assert!((st_man["center_wx"].as_f64().unwrap() - -310.0).abs() < 0.01);
        assert!((st_man["center_wy"].as_f64().unwrap() - 220.0).abs() < 0.01);
        assert_eq!(st_man["view_underground"], json!(true));

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn world_map_toggle_mark_and_lock_broadcast_live_when_browser_connected() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wm_live_sync_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);

        // Start SyncServer and poll once so pin_source_mode() == "browser_live".
        let port = state.server.start().await.unwrap();
        let _hb = http_get_json(port, "/poll?since=-1").await;
        assert_eq!(state.pin_source_mode(), "browser_live");

        // Populate live pin 777111 in radar_pins.
        *state.radar_pins.lock().unwrap() = Some((
            2,
            Arc::new(vec![RadarPin {
                id: "777111".to_owned(),
                lat: -7185.0,
                lng: -5075.0,
                label_id: 5,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: "Anemoculus".to_owned(),
            }]),
        ));
        let mut cur_seq = state.server.latest_seq();

        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::TogglePinLock {
            map_id: 2,
            pin_id: "777111".to_owned(),
        });
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .locked_target_pin()
                .map(|p| p.id.as_str()),
            Some("777111")
        );
        let end_lock = state.server.latest_seq();
        let mut saw_lock = false;
        while cur_seq < end_lock {
            let ev = http_get_json(port, &format!("/poll?since={cur_seq}")).await;
            cur_seq = ev["_seq"].as_u64().unwrap_or(end_lock);
            if ev.get("type").and_then(Value::as_str) == Some("TARGET_LOCK_UPDATED") {
                saw_lock = true;
            }
        }
        assert!(saw_lock, "expected TARGET_LOCK_UPDATED broadcast");

        let mut mark_seq = state.server.latest_seq();
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::TogglePinMark {
            map_id: 2,
            pin_id: "777111".to_owned(),
        });
        let end_mark = state.server.latest_seq();
        let mut saw_mark = false;
        while mark_seq < end_mark {
            let ev = http_get_json(port, &format!("/poll?since={mark_seq}")).await;
            mark_seq = ev["_seq"].as_u64().unwrap_or(end_mark);
            if ev.get("type").and_then(Value::as_str) == Some("NAV_MARK_PIN")
                && ev.get("action").and_then(Value::as_str) == Some("mark")
            {
                saw_mark = true;
            }
        }
        assert!(saw_mark, "expected NAV_MARK_PIN mark broadcast");
        assert_eq!(
            state.sync_journal.lock().unwrap().pending_ops_count(),
            0,
            "live browser mark must not queue duplicate offline pending op"
        );

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn alt_e_and_alt_f2_update_open_world_map_target_and_display_name() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh_app_wm_alt_e_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);
        state.set_engine_active(true);

        {
            let mut nav = state.nav_controller.lock().unwrap();
            let pin = NavPin {
                id: "555001".to_owned(),
                map_id: 2,
                lat: -7185.0,
                lng: -5075.0,
                name: "Anemoculus Test".to_owned(),
                label_id: Some(5),
                category: "Anemoculus".to_owned(),
                ..Default::default()
            };
            nav.set_pins(vec![pin], true, None);
            let _ = nav.compute_guidance(-7180.0, -5070.0, None, 2, None, false, "TRACKING", "G");
        }
        state.open_world_map();
        state.handle_nav_next_hotkey();
        let st_locked = state.world_map.ui_state_json();
        assert_eq!(st_locked["target_id"], json!("555001"));
        assert!(
            st_locked["target_display_name"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "expected non-empty target_display_name: {st_locked}"
        );
        assert_eq!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .locked_target_pin()
                .map(|p| p.id.as_str()),
            Some("555001")
        );

        state.handle_nav_unlock_hotkey();
        assert!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .locked_target_pin()
                .is_none()
        );

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn on_lan_pins_received_feeds_open_world_map_even_when_radar_off() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wm_lan_mirror_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);
        assert!(!state.radar_active.load(Ordering::Acquire));

        state.open_world_map();
        state.on_lan_pins_received(&json!({
            "map_id": 2,
            "names": ["Anemoculus"],
            "pins": [
                ["888222", -7185.0, -5075.0, 5, null, 0, 0, 0]
            ]
        }));
        let cached = state.radar_pins.lock().unwrap().clone();
        let (mid, list) = cached.expect("radar_pins populated while world map is open");
        assert_eq!(mid, 2);
        assert!(list.iter().any(|p| p.id == "888222"));

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn world_map_focus_star_manual_location_and_alt_q_fallback() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_wm_focus_manual_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(make_test_state(&root));
        state.world_map.set_headless(true);
        state.set_engine_active(true);

        state.open_world_map();
        // Focus Star toggles "id:<label_id>" (matching nav_controller::pin_matches_focus_keys).
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleFocusLabel {
            map_id: 2,
            label_id: 5,
        });
        assert_eq!(
            state.world_map.ui_state_json()["focused_label_ids"],
            json!([5])
        );
        assert!(
            state
                .nav_controller
                .lock()
                .unwrap()
                .focus_keys_arc()
                .contains("id:5")
        );
        assert!(
            state
                .local_filters
                .lock()
                .unwrap()
                .active_labels(2)
                .contains(&5)
        );
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ClearFocusKeys);
        assert_eq!(
            state.world_map.ui_state_json()["focused_label_ids"],
            json!([])
        );

        // Manual location + unlock floor.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetManualLocation {
            map_id: 2,
            lat: -7185.0,
            lng: -5075.0,
            is_underground: true,
            floor_id: Some(101),
            lock_floor: true,
        });
        let st_man = state.world_map.ui_state_json();
        assert!((st_man["center_wx"].as_f64().unwrap() - -5075.0).abs() < 0.01);
        assert!((st_man["center_wy"].as_f64().unwrap() - -7185.0).abs() < 0.01);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::UnlockManualFloor);

        // Alt+Q fallback toggles World Map when no browser is open and fallback is enabled.
        state.close_world_map();
        {
            let mut cfg = state.config.write().unwrap();
            cfg.no_browser_fallback_enabled = false;
        }
        state.handle_switch_target("no_browser");
        assert!(
            !state.world_map.is_open(),
            "expected Alt+Q fallback disabled to keep World Map closed"
        );
        {
            let mut cfg = state.config.write().unwrap();
            cfg.no_browser_fallback_enabled = true;
        }
        state.handle_switch_target("no_browser");
        assert!(
            state.world_map.is_open(),
            "expected Alt+Q fallback to open World Map when no browser tab exists"
        );

        // Preset save + delete + localized map names + default center.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SavePreset {
            map_id: 2,
            name: "Farm1".to_owned(),
        });
        let snap_after_save = state.build_world_map_snapshot(2, None);
        assert!(snap_after_save.presets.iter().any(|p| p == "Farm1"));
        assert!(snap_after_save.maps.iter().any(|m| m.map_id == 7 && m.label == "Enkanomiya"));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::DeletePreset {
            map_id: 2,
            name: "Farm1".to_owned(),
        });
        let snap_after_del = state.build_world_map_snapshot(2, None);
        assert!(!snap_after_del.presets.iter().any(|p| p == "Farm1"));

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn live_web_filter_sync_mirrors_active_hoyolab_and_isolates_multi_tab_and_providers() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_live_web_filter_sync_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        let cb = Arc::new(crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)));
        state.server.set_callbacks(Some(cb));
        let port = state.server.start().await.expect("start sync server");
        let post_map_tab = |path: &'static str, body: Value| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body_bytes = serde_json::to_vec(&body).expect("serialize test JSON");
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect test sync_server");
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_bytes.len()
            );
            stream.write_all(req.as_bytes()).await.expect("write header");
            stream.write_all(&body_bytes).await.expect("write body");
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read response");
            let sep = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .expect("HTTP header separator");
            serde_json::from_slice::<Value>(&raw[sep + 4..]).expect("JSON response body")
        };

        // Write a tiny local catalog for Map 2 (labels 5 & 17) and Map 9 (label 31) so sidebar
        // selection & pin queries reflect synced filters directly.
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        let write_cat = |mid: i32, labels: &[(u32, &str)], pts: &[(u64, u32, f32, f32)]| {
            let tree = json!({
                "retcode": 0,
                "data": {
                    "tree": [{
                        "id": 1,
                        "name": "Group",
                        "children": labels.iter().map(|(id, n)| json!({"id": id, "name": n, "icon": ""})).collect::<Vec<_>>()
                    }]
                }
            });
            let list = json!({
                "retcode": 0,
                "data": {
                    "point_list": pts.iter().map(|(id, lid, x, y)| json!({
                        "id": id, "label_id": lid, "x_pos": x, "y_pos": y, "display_state": 1
                    })).collect::<Vec<_>>()
                }
            });
            std::fs::write(
                state.paths.cache_dir.join(format!("crossmap_hoyo_tree_map{mid}_v1.json")),
                tree.to_string(),
            )
            .unwrap();
            std::fs::write(
                state.paths.cache_dir.join(format!("crossmap_hoyo_pts_map{mid}_v1.json")),
                list.to_string(),
            )
            .unwrap();
            let _ = state.local_catalog.load_or_build_from_disk(mid);
        };
        write_cat(2, &[(5, "Anemoculus"), (17, "Common Chest")], &[(101, 5, -5000.0, -7000.0), (102, 17, -5010.0, -7010.0)]);
        write_cat(9, &[(31, "Lumenstone")], &[(201, 31, 100.0, 200.0)]);

        // Pre-seed local_filters on Map 2 with label 5 (simulating an older offline session).
        {
            let mut lf = state.local_filters.lock().unwrap();
            lf.set_active_labels(2, std::collections::BTreeSet::from([5])).unwrap();
        }

        // 1. Active HoYoLAB Tab A pushes /lan_pins with label 17 enabled WHILE World Map & Radar are CLOSED.
        let r_a = post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab_hoyo_a",
                "provider_id": "hoyolab",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 2,
                "active_label_ids": [17],
                "categories": [{"id": 17, "name": "Common Chest", "count": 1}],
                "pins": [["102", -7010.0, -5010.0, 17, null, 0, 0, 0, 0, 0, -1]]
            }),
        )
        .await;
        assert_eq!(r_a["ok"], json!(true));
        // Radar is OFF & World Map was closed -> radar_pins stays None (0-overhead), yet live_web_filters captured [17]!
        assert!(state.radar_pins.lock().unwrap().is_none());

        // Snapshot for Map 2 MUST mirror Tab A's active filter [17], NOT stale local_filters [5]!
        let snap2 = state.build_world_map_snapshot(2, None);
        let selected2: Vec<u32> = snap2
            .groups
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|it| it.selected)
            .map(|it| it.label_id)
            .collect();
        assert_eq!(selected2, vec![17], "App Map must sync active HoYoLAB Web Map filters");
        assert_eq!(snap2.pins.len(), 1);
        assert_eq!(snap2.pins[0].id, "102");

        // Map 9 (different map_id) must NOT inherit Map 2's live filters!
        let snap9 = state.build_world_map_snapshot(9, None);
        let selected9: Vec<u32> = snap9
            .groups
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|it| it.selected)
            .map(|it| it.label_id)
            .collect();
        assert!(selected9.is_empty(), "Map 2 live filters must never bleed into Map 9");

        // 2. Background secondary HoYoLAB Tab B tries to push label 5 on Map 2 -> MUST BE REJECTED!
        let r_b = post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab_hoyo_b",
                "provider_id": "hoyolab",
                "tab_visible": false,
                "tab_focused": false,
                "user_initiated": false,
                "map_id": 2,
                "active_label_ids": [5],
                "categories": [{"id": 5, "name": "Anemoculus", "count": 1}],
                "pins": []
            }),
        )
        .await;
        assert_eq!(r_b["ignored_secondary_client"], json!(true));
        assert_eq!(
            state.active_hoyolab_live_filters(2),
            Some(std::collections::BTreeSet::from([17])),
            "background tab must never clobber active owner's filters"
        );

        // 3. User switches focus to Tab B on Map 9 -> ownership shifts, Tab A's Map 2 live filters clear!
        let _ = post_map_tab(
            "/tab_visibility",
            json!({
                "tab_id": "tab_hoyo_b",
                "provider_id": "hoyolab",
                "visible": true,
                "focused": true,
                "interacted": true
            }),
        )
        .await;
        assert!(
            state.active_hoyolab_live_filters(2).is_none(),
            "switching active tab must immediately clear previous tab's live filters"
        );
        let _ = post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab_hoyo_b",
                "provider_id": "hoyolab",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 9,
                "active_label_ids": [31],
                "categories": [{"id": 31, "name": "Lumenstone", "count": 1}],
                "pins": []
            }),
        )
        .await;
        assert_eq!(
            state.active_hoyolab_live_filters(9),
            Some(std::collections::BTreeSet::from([31]))
        );

        // 4. User switches to AppSample tab -> HoYoLAB live filters clear, foreign IDs never touch HoYoLAB local_filters!
        let _ = post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab_appsample",
                "provider_id": "appsample",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 2,
                "categories": [{"id": 999, "name": "Foreign", "count": 1}],
                "pins": [["as:1", -7005.0, -5005.0, 999, null, 0, 0, 0, 0, 0, -1]]
            }),
        )
        .await;
        assert!(state.active_hoyolab_live_filters(9).is_none());
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([5]),
            "AppSample provider must never pollute HoYoLAB local_filters"
        );

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn world_map_route_library_actions_work_end_to_end() {
        let root = std::env::temp_dir().join(format!(
            "gh_wm_routes_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = make_test_state(&root);

        // Seed 2 catalog pins on Map 2 and enable label 5.
        let pts = serde_json::json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 9101, "label_id": 5, "x_pos": -5075.0, "y_pos": -7185.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 },
                    { "id": 9102, "label_id": 5, "x_pos": -5025.0, "y_pos": -7140.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 }
                ]
            }
        });
        let tree = serde_json::json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1, "name": "Oculi", "icon": "",
                    "children": [{ "id": 5, "name": "Anemoculus", "icon": "", "children": [] }]
                }]
            }
        });
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&pts).unwrap(),
        )
        .unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"),
            serde_json::to_vec(&tree).unwrap(),
        )
        .unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(2);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 5,
        });

        // 1. Build TSP route from visible pins -> saves to library and activates on nav_controller.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::BuildTspFromVisiblePins {
            map_id: 2,
        });
        let snap1 = state.build_world_map_snapshot(2, None);
        assert!(
            snap1.active_route_title.is_some(),
            "BuildTspFromVisiblePins must activate the built route"
        );
        assert_eq!(snap1.saved_route_rows.len(), 1);
        assert!(snap1.saved_route_rows[0].is_active);
        let fname = snap1.saved_route_rows[0].filename.clone();

        // 2. Toggle Auto-Pass and Auto-Detour switches and verify persisted config + snapshot.
        let orig_pass = snap1.route_auto_pass_farm;
        let orig_detour = snap1.route_auto_detour_nearby;
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleRouteAutoPass);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleRouteAutoDetour);
        let snap2 = state.build_world_map_snapshot(2, None);
        assert_eq!(snap2.route_auto_pass_farm, !orig_pass);
        assert_eq!(snap2.route_auto_detour_nearby, !orig_detour);

        // 3. Clear active route, switch viewed map to 7, then LoadSavedRoute -> restores route & switches back to map 2!
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::RouteClear);
        assert!(state.build_world_map_snapshot(2, None).active_route_title.is_none());
        state.wm_selected_map_id.store(7, Ordering::Release);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::LoadSavedRoute(
            fname.clone(),
        ));
        assert_eq!(
            state.wm_selected_map_id.load(Ordering::Acquire),
            2,
            "LoadSavedRoute must load saved file via load_saved and switch World Map to route's map_id"
        );
        let snap3 = state.build_world_map_snapshot(2, None);
        assert!(snap3.active_route_title.is_some());
        assert!(snap3.saved_route_rows[0].is_active);

        // 4. ResetActiveRoute + ResetSavedRoute + CloseCommunityPreview + DeleteSavedRoute.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ResetActiveRoute);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ResetSavedRoute(
            fname.clone(),
        ));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::CloseCommunityPreview);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::DeleteSavedRoute(
            fname.clone(),
        ));
        let snap4 = state.build_world_map_snapshot(2, None);
        assert!(
            snap4.saved_route_rows.is_empty(),
            "DeleteSavedRoute must remove the file from disk and refresh saved_route_rows"
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn world_map_area_filter_live_parity_route_sections_and_teleport_snap_work() {
        let root = std::env::temp_dir().join(format!(
            "gh_wm_parity_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = make_test_state(&root);
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        // Seed 2 Mondstadt pins (area 1) + 2 Liyue pins (area 2) on Map 2.
        let pts = serde_json::json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 1001, "label_id": 17, "x_pos": -4500.0, "y_pos": -6800.0, "display_state": 1, "area_id": 1, "z_level": 0, "icon_sign": 0 },
                    { "id": 1002, "label_id": 17, "x_pos": -4450.0, "y_pos": -6750.0, "display_state": 1, "area_id": 1, "z_level": 0, "icon_sign": 0 },
                    { "id": 2001, "label_id": 17, "x_pos": 1300.0, "y_pos": 1715.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 },
                    { "id": 2002, "label_id": 17, "x_pos": 1320.0, "y_pos": 1730.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 }
                ]
            }
        });
        let tree = serde_json::json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1, "name": "Chests", "icon": "",
                    "children": [{ "id": 17, "name": "Common Chest", "icon": "", "children": [] }]
                }]
            }
        });
        std::fs::write(state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"), serde_json::to_vec(&pts).unwrap()).unwrap();
        std::fs::write(state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"), serde_json::to_vec(&tree).unwrap()).unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(2);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel { map_id: 2, label_id: 17 });

        // SelectArea(2) filters pins strictly to Liyue (area_id == 2).
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SelectArea(2));
        let snap_liyue = state.build_world_map_snapshot(2, None);
        assert_eq!(snap_liyue.viewed_area_id, 2);
        assert_eq!(snap_liyue.pins.len(), 2);
        assert!(snap_liyue.pins.iter().all(|p| p.id == "2001" || p.id == "2002"));
        assert_eq!(snap_liyue.groups[0].items[0].total_count, 2);

        // SelectArea(0) restores All Teyvat (all 4 pins).
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SelectArea(0));
        let snap_all = state.build_world_map_snapshot(2, None);
        assert_eq!(snap_all.pins.len(), 4);

        // ToggleWaypoints flips snapshot flag.
        assert!(snap_all.show_waypoints);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleWaypoints);
        assert!(!state.build_world_map_snapshot(2, None).show_waypoints);

        // Route sections populate numbered stops while preserving regular filtered pins!
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::BuildTspFromVisiblePins { map_id: 2 });
        let snap_rt = state.build_world_map_snapshot(2, None);
        assert!(snap_rt.active_route_title.is_some());
        assert!(!snap_rt.route_sections.is_empty());
        assert!(!snap_rt.route_active_stops.is_empty());
        assert_eq!(snap_rt.route_active_stops[0].step, 1);
        assert_eq!(snap_rt.pins.len(), 4, "active route must never hide regular filtered pins");

        // Load a 2-section route so disabling one section keeps >= 1 enabled section.
        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "Two-Section Test",
                    "map_id": 2,
                    "sections": [
                        {
                            "index": 0,
                            "name": "S1",
                            "stops": [{ "id": "t:s0:1", "kind": "collectible", "lat": 10.0, "lng": 20.0 }]
                        },
                        {
                            "index": 1,
                            "name": "S2",
                            "stops": [{ "id": "t:s1:1", "kind": "collectible", "lat": 300.0, "lng": 400.0 }]
                        }
                    ]
                }
            }))
            .unwrap();
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetRouteSectionsEnabled(vec![1]));
        let snap_dis = state.build_world_map_snapshot(2, None);
        assert!(!snap_dis.route_sections[1].enabled && snap_dis.route_sections[0].enabled);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetRouteSectionsEnabled(vec![]));
        assert!(state.build_world_map_snapshot(2, None).route_sections[1].enabled);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SelectRouteSection(1));
        assert_eq!(state.build_world_map_snapshot(2, None).route_section_idx, 1);
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ResetRouteSection(1));

        // Verify Bug #8 teleport snap: open virtual World Map, pan away (follow_player=false),
        // then push a forced teleport to Map 7 -> must auto-switch viewed_map_id and re-enable follow_player!
        #[cfg(windows)]
        {
            state.world_map.set_headless(true);
            state.open_world_map();
            state.world_map.virtual_drag(640.0, 390.0, 760.0, 440.0);
            assert_eq!(state.world_map.ui_state_json()["follow_player"], false);
            state.push_world_map_player_ex(7, -100.0, 200.0, Some(45.0), Some(45.0), false, None, String::new(), true);
            let after_tp = state.world_map.ui_state_json();
            assert_eq!(after_tp["viewed_map_id"], 7, "teleport must auto-switch map even if user previously panned away");
            assert_eq!(after_tp["follow_player"], true, "teleport must re-enable follow_player immediately");
            state.close_world_map();
        }

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn world_map_wave5_controls_audio_live_override_focus_submaps_and_journal_isolation() {
        let root = std::env::temp_dir().join(format!(
            "gh_wm_wave5_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = make_test_state(&root);
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();

        // Seed minimal Map 2 catalog so warm-cache snapshot & focus pruning use real pins.
        let pts = serde_json::json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 3001, "label_id": 17, "x_pos": 100.0, "y_pos": 200.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 },
                    { "id": 3002, "label_id": 18, "x_pos": 120.0, "y_pos": 220.0, "display_state": 1, "area_id": 2, "z_level": 0, "icon_sign": 0 }
                ]
            }
        });
        let tree = serde_json::json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1, "name": "Chests", "icon": "",
                    "children": [
                        { "id": 17, "name": "Common Chest", "icon": "", "children": [] },
                        { "id": 18, "name": "Exquisite Chest", "icon": "", "children": [] }
                    ]
                }]
            }
        });
        std::fs::write(state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"), serde_json::to_vec(&pts).unwrap()).unwrap();
        std::fs::write(state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"), serde_json::to_vec(&tree).unwrap()).unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(2);

        // 1. SetHotkey(alt+f4) reports error severity & non-empty conflict_hint; ResetHotkeys restores defaults.
        {
            let cfg = state.config.read().unwrap().clone();
            for act in HOTKEY_ACTIONS {
                let hk = get_hotkey_field(&cfg, act);
                state
                    .hotkey_mgr
                    .register(act, &hk, Arc::new(|| {}), true, None);
            }
        }
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetHotkey {
            action: "nav_mark".to_owned(),
            binding: "alt+f4".to_owned(),
        });
        #[cfg(windows)]
        {
            let snap_hk = state.build_world_map_snapshot(2, None);
            let mark_row = snap_hk.hotkeys.iter().find(|r| r.action == "nav_mark").expect("nav_mark row");
            assert_eq!(mark_row.severity, "error", "alt+f4 must report blocking error severity");
            assert!(!mark_row.conflict_hint.is_empty(), "alt+f4 must include non-empty conflict_hint");
        }
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ResetHotkeys);
        assert_eq!(state.hotkey_mgr.get_hotkey_str("nav_mark"), "alt+f");

        // 2. ResetLayout resets nav_hud position and radar zoom/opacity.
        let _ = state.set_radar(&json!({ "radar_zoom": -1.2, "radar_opacity": 0.45 }));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ResetLayout);
        let cfg_after_reset = state.config.read().unwrap().clone();
        assert!((cfg_after_reset.radar_zoom - gh_core::config::DEFAULT_RADAR_ZOOM).abs() < 1e-6);
        assert!((cfg_after_reset.radar_opacity - gh_core::config::DEFAULT_RADAR_OPACITY).abs() < 1e-6);

        // 3. ToggleAudioCue("success") toggles pin_mark; PreviewAudioVolume(42) writes ZERO bytes to disk.
        let before_cue = state.config.read().unwrap().audio_cues.pin_mark;
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleAudioCue("success"));
        assert_eq!(state.config.read().unwrap().audio_cues.pin_mark, !before_cue);
        let cfg_bytes_before = std::fs::read(&state.config_path).unwrap();
        let cfg_mtime_before = std::fs::metadata(&state.config_path).unwrap().modified().unwrap();
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::PreviewAudioVolume(42));
        let cfg_bytes_after = std::fs::read(&state.config_path).unwrap();
        let cfg_mtime_after = std::fs::metadata(&state.config_path).unwrap().modified().unwrap();
        assert_eq!(cfg_bytes_before, cfg_bytes_after, "PreviewAudioVolume must not write config file");
        assert_eq!(cfg_mtime_before, cfg_mtime_after, "PreviewAudioVolume must not touch config mtime");

        // 4. focus_keys_by_map persists across maps and prunes when label is deselected.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel { map_id: 2, label_id: 17 });
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleFocusLabel { map_id: 2, label_id: 17 });
        assert!(state.local_filters.lock().unwrap().focus_keys(2).contains("id:17"));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SelectMap(7));
        assert!(state.local_filters.lock().unwrap().focus_keys(2).contains("id:17"));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SelectMap(2));
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel { map_id: 2, label_id: 17 });
        assert!(!state.local_filters.lock().unwrap().focus_keys(2).contains("id:17"));

        // 8 (run before /lan_pins so pin_source_mode() == "no_browser_local").
        // handle_nav_mark_hotkey records a HoYoLAB collectible route stop into sync_journal.
        state.engine_active.store(true, Ordering::Release);
        let _ = state.mutate_and_save_config(|c| c.no_browser_fallback_enabled = true);
        assert_eq!(state.pin_source_mode(), "no_browser_local");
        {
            let mut j = state.sync_journal.lock().unwrap();
            let _ = j.ingest_web_snapshot(
                AccountKey::offline_local(),
                2,
                std::collections::BTreeSet::new(),
                true,
                2000,
            );
        }
        state
            .handle_route_command(&json!({
                "action": "load",
                "silent": true,
                "document": {
                    "format": "genshin-helper-route",
                    "version": 1,
                    "title": "HoYoLAB Mark Test",
                    "map_id": 2,
                    "source": { "provider": "hoyolab" },
                    "sections": [{
                        "index": 0,
                        "name": "S1",
                        "stops": [{ "id": "3001", "kind": "collectible", "lat": 200.0, "lng": 100.0 }]
                    }]
                }
            }))
            .unwrap();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            let g = nav.compute_guidance(200.0, 100.0, None, 2, None, false, "TRACKING", "");
            assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("3001"));
        }
        state.handle_nav_mark_hotkey();
        {
            let mut j = state.sync_journal.lock().unwrap();
            assert!(
                j.is_effectively_marked(2, "3001"),
                "handle_nav_mark_hotkey must record HoYoLAB collectible route stop in sync_journal"
            );
        }

        // 5. browser_live local_override_by_map survives identical filter_hash and resets on changed hash.
        let _ = state.mutate_and_save_config(|c| c.no_browser_fallback_enabled = false);
        let cb = Arc::new(crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)));
        state.server.set_callbacks(Some(cb));
        let rt = tokio::runtime::Runtime::new().expect("wave5 tokio rt");
        let port = rt.block_on(state.server.start()).expect("start wave5 sync server");
        let p_initial = json!({ "tab_id": "tab-w5", "provider": "hoyolab", "map_id": 2, "active_label_ids": [17] });
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = serde_json::to_vec(&json!({ "tab_id": "tab-w5", "provider": "hoyolab", "map_id": 2, "pins": [], "active_label_ids": [17] })).unwrap();
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let req = format!(
                "POST /lan_pins HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(req.as_bytes()).await.unwrap();
            s.write_all(&body).await.unwrap();
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf).await;
        });
        assert_eq!(state.pin_source_mode(), "browser_live");
        let _ = state.sync_live_web_filters_from_payload(&p_initial, false);
        // Local toggle creates override [17, 18].
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel { map_id: 2, label_id: 18 });
        let ov1 = state.active_hoyolab_live_filters(2).expect("override active");
        assert!(ov1.contains(&17) && ov1.contains(&18));
        // Identical web payload -> override MUST survive!
        let _ = state.sync_live_web_filters_from_payload(&p_initial, false);
        let ov2 = state.active_hoyolab_live_filters(2).expect("override survives identical web hash");
        assert!(ov2.contains(&17) && ov2.contains(&18));
        // Changed web payload [18] -> override MUST reset to [18]!
        let p_changed = json!({ "tab_id": "tab-w5", "provider": "hoyolab", "map_id": 2, "active_label_ids": [18] });
        let _ = state.sync_live_web_filters_from_payload(&p_changed, false);
        let after_web = state.active_hoyolab_live_filters(2).expect("web filter active");
        assert_eq!(after_web.into_iter().collect::<Vec<_>>(), vec![18]);
        rt.block_on(state.server.stop());

        // 6. localized_short_map_name for submaps 36, 37, 40 across all 5 languages.
        for lang in ["en", "vi", "ja", "ru", "zh-hans"] {
            let n36 = AppState::localized_short_map_name(36, lang);
            let n37 = AppState::localized_short_map_name(37, lang);
            let n40 = AppState::localized_short_map_name(40, lang);
            assert!(!n36.is_empty() && !n37.is_empty() && !n40.is_empty());
            assert!(n36 != n37 && n37 != n40 && n36 != n40, "distinct submap names for {lang}");
        }

        // 7. Cross-provider sync_journal isolation: raw numeric HoYoLAB pin op while active account is
        //    AppSample routes to AccountKey::offline_local() instead of polluting AppSample slot.
        let as_acct = AccountKey::new(SyncProvider::Appsample, "appsample:abcdef0123456789").unwrap();
        {
            let mut j = state.sync_journal.lock().unwrap();
            let _ = j.ingest_web_snapshot(
                as_acct.clone(),
                2,
                std::collections::BTreeSet::from(["appsample:123".to_owned()]),
                true,
                1000,
            );
        }
        state.record_local_journal_op(2, "990011", PinOpAction::Mark);
        {
            let mut j = state.sync_journal.lock().unwrap();
            assert_eq!(j.pending_ops_for_account(&as_acct), 0, "must not pollute AppSample slot");
            assert!(
                !j.effective_marked_set(&as_acct, 2).contains("990011"),
                "must not insert raw HoYoLAB id into AppSample baseline"
            );
            assert!(
                j.effective_marked_set(&AccountKey::offline_local(), 2).contains("990011"),
                "raw HoYoLAB id must route cleanly to offline_local baseline"
            );
        }

        // 9. Warm-cache build_world_map_snapshot latency.
        let _ = state.build_world_map_snapshot(2, None);
        let mut durs_ms = Vec::with_capacity(20);
        for _ in 0..20 {
            let t0 = Instant::now();
            let _ = state.build_world_map_snapshot(2, None);
            durs_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        durs_ms.sort_by(|a, b| a.total_cmp(b));
        let med_ms = durs_ms[durs_ms.len() / 2];
        eprintln!("[wm-snapshot warm] med={med_ms:.3}ms p90={:.3}ms", durs_ms[18]);
        #[cfg(not(debug_assertions))]
        assert!(med_ms < 2.0, "warm build_world_map_snapshot median >= 2ms: {med_ms:.3}ms");
        #[cfg(debug_assertions)]
        assert!(med_ms < 100.0, "debug warm build_world_map_snapshot too slow: {med_ms:.3}ms");

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_last_web_tab_skips_video_loading_and_records_local_marks_immediately() {
        let root = std::env::temp_dir().join(format!(
            "gh_instant_disconnect_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root);
        let state = make_test_state(&root);
        state.server.set_callbacks(Some(Arc::new(
            crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)),
        )));
        state.guide_video_state.lock().unwrap().runtime = Some(tokio::runtime::Handle::current());
        let port = state.server.start().await.unwrap();
        async fn post_json(port: u16, path: &str, payload: Value) -> String {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = serde_json::to_vec(&payload).unwrap();
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(req.as_bytes()).await.unwrap();
            s.write_all(&body).await.unwrap();
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        }

        // Simulate active HoYoLAB tab.
        let r_open = post_json(
            port,
            "/tab_visibility",
            json!({
                "tab_id": "tab-live",
                "provider_id": "hoyolab",
                "visible": true,
                "focused": true,
                "interacted": true,
                "closing": false
            }),
        )
        .await;
        assert!(r_open.starts_with("HTTP/1.1 200"), "open resp: {r_open}");
        assert_eq!(state.pin_source_mode(), "browser_live");

        // Close last tab -> instant fallback to no_browser_local (no 10s blind window).
        let r_close = post_json(
            port,
            "/tab_visibility",
            json!({
                "tab_id": "tab-live",
                "provider_id": "hoyolab",
                "visible": false,
                "focused": false,
                "interacted": false,
                "closing": true,
                "no_tabs_remaining": true
            }),
        )
        .await;
        assert!(r_close.starts_with("HTTP/1.1 200"), "close resp: {r_close}");
        assert_eq!(state.pin_source_mode(), "no_browser_local");

        // Pressing Alt+H on a pin with a video MUST NOT enter video loading when browser is closed.
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": { "point_list": [{ "id": 12345, "label_id": 5, "x_pos": 20.0, "y_pos": 10.0 }] }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": { "tree": [{ "id": 1, "name": "Oculi", "children": [{ "id": 5, "name": "Anemoculus" }] }] }
            }))
            .unwrap(),
        )
        .unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(2).unwrap();

        let mut p = NavPin::new("12345", "Test Pin", 10.0, 20.0);
        p.video_url = "https://www.bilibili.com/video/BV1xx411c7mD?p=1&t=10".to_owned();
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(vec![p.clone()], false, None);
            let _ = nav.select_target(&p.id);
        }
        let _ = state.mutate_and_save_config(|cfg| {
            cfg.nav_hud_guide_video_enabled = true;
            cfg.no_browser_fallback_enabled = true;
        });
        state.handle_nav_guide_hotkey();
        assert!(state.nav_hud.is_guide_open());
        assert!(
            !state.nav_hud.is_guide_video_active(),
            "Alt+H must fall back to image immediately when last Web Map tab closed"
        );

        // Marking via Alt+F right after closing tab writes into sync_journal immediately.
        state.handle_nav_mark_hotkey();
        assert!(
            state
                .sync_journal
                .lock()
                .unwrap()
                .is_effectively_marked(2, "12345"),
            "mark right after closing last Web Map tab must not be lost during the old 10s window"
        );

        state.server.stop().await;
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn alt_e_in_active_route_explains_route_lock_and_restored_route_arms_notice() {
        let root = std::env::temp_dir().join(format!(
            "gh_route_alt_e_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root);
        let state = make_test_state(&root);

        let doc = RouteDocument {
            title: "Liyue Chest Run".to_owned(),
            map_id: 2,
            sections: vec![gh_core::route_doc::RouteSection {
                index: 0,
                name: "Part 1".to_owned(),
                color: "#38bdf8".to_owned(),
                stops: vec![gh_core::route_doc::RouteStop {
                    id: "5001".to_owned(),
                    name: "Chest 1".to_owned(),
                    lat: 100.0,
                    lng: 200.0,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        save_persisted_route_state(
            &state.paths.route_state_path(),
            &gh_core::route_doc::PersistedRouteState {
                active_inline_doc: Some(doc),
                ..Default::default()
            },
        )
        .unwrap();
        state.init_route_persistence();
        assert_eq!(
            state
                .restored_route_notice_pending
                .lock()
                .unwrap()
                .as_ref()
                .map(|(title, sec, total)| (title.as_str(), *sec, *total)),
            Some(("Liyue Chest Run", 1, 1)),
            "startup restore must arm a one-shot route notice"
        );
        state.maybe_show_restored_route_notice(None);
        assert!(state.restored_route_notice_pending.lock().unwrap().is_none());

        // Single-stop route + Alt+E flashes the explicit route-lock explanation instead of generic next.
        state.handle_nav_next_hotkey();
        let flash_text = state.nav_hud.flash_text().unwrap_or_default();
        assert!(
            flash_text.contains("Liyue Chest Run"),
            "Alt+E in active route must name the blocking route, got: {flash_text:?}"
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn offline_app_filter_survives_web_reconnect_until_explicit_sync_or_web_change() {
        let root = std::env::temp_dir().join(format!(
            "gh_app_hybrid_filter_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        let _ = state.mutate_and_save_config(|c| c.no_browser_fallback_enabled = true);
        let cb = Arc::new(crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)));
        state.server.set_callbacks(Some(cb));
        let rt = tokio::runtime::Runtime::new().expect("hybrid filter tokio rt");
        let port = rt.block_on(state.server.start()).expect("start sync server");

        let post_lan_pins = |tab_id: &str, labels: &[u32], area_id: i32| {
            let body = serde_json::to_vec(&json!({
                "tab_id": tab_id,
                "provider": "hoyolab",
                "map_id": 2,
                "active_area_id": area_id,
                "pins": [],
                "active_label_ids": labels,
            }))
            .unwrap();
            rt.block_on(async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                let req = format!(
                    "POST /lan_pins HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(req.as_bytes()).await.unwrap();
                s.write_all(&body).await.unwrap();
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf).await;
            });
        };

        // 1. Offline App Map edit marks map 2 as edited offline.
        assert_eq!(state.pin_source_mode(), "no_browser_local");
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 17,
        });
        assert!(state.local_filters_edited_offline.lock().unwrap().contains(&2));
        assert_eq!(
            state
                .local_filters
                .lock()
                .unwrap()
                .active_labels(2)
                .into_iter()
                .collect::<Vec<_>>(),
            vec![17]
        );

        // 2. Reconnecting HoYoLAB with [23] preserves offline edit [17] until explicit sync.
        post_lan_pins("tab-h1", &[23], 3);
        assert_eq!(state.pin_source_mode(), "browser_live");
        assert!(state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state
                .active_hoyolab_live_filters(2)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![17]
        );
        // Area stays untouched while overridden.
        assert_eq!(state.wm_selected_area_id.load(Ordering::Acquire), 0);

        // Identical Web payload keeps override intact.
        post_lan_pins("tab-h1", &[23], 3);
        assert!(state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state
                .active_hoyolab_live_filters(2)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![17]
        );

        // 3. Explicit [Pull from Web] clears override and pulls labels + area_id.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SyncFiltersFromWeb {
            map_id: 2,
        });
        assert!(!state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state
                .active_hoyolab_live_filters(2)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![23]
        );
        assert_eq!(
            state
                .local_filters
                .lock()
                .unwrap()
                .active_labels(2)
                .into_iter()
                .collect::<Vec<_>>(),
            vec![23]
        );
        assert_eq!(state.wm_selected_area_id.load(Ordering::Acquire), 3);

        // 4. Disconnect, edit offline again, reconnect with same web [23] -> preserved,
        //    then changing Web filter to [29] takes precedence automatically.
        let close_body = serde_json::to_vec(&json!({
            "tab_id": "tab-h1",
            "provider_id": "hoyolab",
            "visible": false,
            "focused": false,
            "interacted": false,
            "closing": true,
            "no_tabs_remaining": true
        }))
        .unwrap();
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let req = format!(
                "POST /tab_visibility HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                close_body.len()
            );
            s.write_all(req.as_bytes()).await.unwrap();
            s.write_all(&close_body).await.unwrap();
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf).await;
        });
        assert_eq!(state.pin_source_mode(), "no_browser_local");
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 18,
        });
        post_lan_pins("tab-h2", &[23], 3);
        assert!(state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state
                .active_hoyolab_live_filters(2)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![18, 23]
        );
        post_lan_pins("tab-h2", &[29], 2);
        assert!(!state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state
                .active_hoyolab_live_filters(2)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![29]
        );

        rt.block_on(state.server.stop());
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn guide_source_setting_switches_between_auto_community_and_hoyolab() {
        use gh_net::community_guide::CommunitySource;
        use gh_net::pin_guide::{PinGuideConfig, PinGuideFetcher};
        use std::io::Cursor;

        let root = std::env::temp_dir().join(format!(
            "gh_app_guide_source_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let fetcher = PinGuideFetcher::with_config(PinGuideConfig {
            lang_getter: Arc::new(|| "en".to_owned()),
            fetch_json: Some(Arc::new(|url| {
                if url.contains("point_id=777111") {
                    Ok(json!({
                        "retcode": 0,
                        "data": { "info": { "content": "HoYoLAB official hint", "img": "" } }
                    }))
                } else if url.contains("cache-v2.lemonapi.com/comments/v2") {
                    Ok(json!({
                        "data": {
                            "summary": { "content": "Community tip" },
                            "comments": [
                                { "content": "Climb the cliff", "lang": "en", "vote": 9, "image": "/gim/comments/o17/888/shot1.jpg" }
                            ]
                        }
                    }))
                } else {
                    Err(format!("unexpected json url: {url}"))
                }
            })),
            fetch_bytes: Some(Arc::new(|_url| {
                let mut out = Cursor::new(Vec::new());
                let img = image::RgbImage::new(640, 360);
                image::DynamicImage::ImageRgb8(img)
                    .write_to(&mut out, image::ImageFormat::Png)
                    .unwrap();
                Ok(out.into_inner())
            })),
            ..Default::default()
        });

        let state = make_test_state_with_guide_fetcher(&root, fetcher);
        state
            .guide_fetcher
            .register_community_source("appsample:888", CommunitySource::appsample("o17", "888").unwrap());
        let pin = NavPin {
            id: "777111".to_owned(),
            map_id: 2,
            lat: 400.0,
            lng: 300.0,
            stop_kind: Some("collectible".to_owned()),
            name: "Test Oculi".to_owned(),
            ..Default::default()
        };
        let as_pin = NavPin {
            id: "appsample:888".to_owned(),
            map_id: 2,
            lat: 402.0,
            lng: 300.0,
            name: "Nearby AppSample".to_owned(),
            ..Default::default()
        };
        {
            let mut nav = state.nav_controller.lock().unwrap();
            nav.set_pins(vec![pin.clone(), as_pin], false, None);
        }

        let wait_desc = |needle: &str| -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let desc = state
                    .nav_controller
                    .lock()
                    .unwrap()
                    .get_pin("777111")
                    .map(|p| p.description.clone())
                    .unwrap_or_default();
                if desc.contains(needle) {
                    return desc;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            state
                .nav_controller
                .lock()
                .unwrap()
                .get_pin("777111")
                .map(|p| p.description.clone())
                .unwrap_or_default()
        };

        // 1. `hoyolab` mode skips AppSample fallback even when HoYoLAB has empty image_url.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetGuideSource(
            "hoyolab".to_owned(),
        ));
        assert_eq!(state.config.read().unwrap().nav_hud_guide_source, "hoyolab");
        state.ensure_guide(Some(&pin));
        let desc_hoyo = wait_desc("HoYoLAB official hint");
        assert!(desc_hoyo.contains("HoYoLAB official hint"), "got: {desc_hoyo:?}");
        assert!(!desc_hoyo.contains("Climb the cliff"), "hoyolab mode must not pull community: {desc_hoyo:?}");

        // 2. `community` mode prefers nearby AppSample community guide first.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SetGuideSource(
            "community".to_owned(),
        ));
        assert_eq!(state.config.read().unwrap().nav_hud_guide_source, "community");
        state.ensure_guide(Some(&pin));
        let desc_comm = wait_desc("Climb the cliff");
        assert!(desc_comm.contains("Climb the cliff"), "community mode must load AppSample guide: {desc_comm:?}");

        // 3. `auto` mode works and persists cleanly via set_nav_hud.
        let res = state.set_nav_hud(&json!({ "guide_source": "AUTO" })).unwrap();
        assert_eq!(res["guide_source"], "auto");
        assert_eq!(state.config.read().unwrap().nav_hud_guide_source, "auto");

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn teleport_ahead_updates_world_map_and_stale_snapshot_never_reverts_pose() {
        let root = std::env::temp_dir().join(format!(
            "gh_app_teleport_ahead_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        state.world_map.set_headless(true);
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({
                "map_id": 2,
                "world_x": 100.0,
                "world_y": 200.0,
                "is_underground": false
            }));
        }
        state.open_world_map();
        let before = state.world_map.ui_state_json();
        assert_eq!(before["viewed_map_id"], json!(2));

        // Teleport pushed ahead during loading screen while `gs.last_pos` is still old (100, 200).
        let refreshed = state.push_world_map_player_ex(
            2,
            2500.0,
            -1800.0,
            Some(90.0),
            Some(90.0),
            false,
            None,
            String::new(),
            true,
        );
        assert!(!refreshed);
        // Unrelated snapshot refresh carrying unchanged stale `gs.last_pos` must NOT revert pose/camera.
        state.refresh_world_map_if_open();
        let after_stale = state.world_map.ui_state_json();
        assert_eq!(after_stale["center_wx"], json!(2500.0));
        assert_eq!(after_stale["center_wy"], json!(-1800.0));

        // Cross-map teleport (2 -> 37) must switch viewed_map_id AND snap camera directly to pose.pos.
        let refreshed_cross = state.push_world_map_player_ex(
            37,
            42.0,
            -84.0,
            Some(0.0),
            Some(0.0),
            false,
            None,
            String::new(),
            true,
        );
        assert!(refreshed_cross);
        let after_cross = state.world_map.ui_state_json();
        assert_eq!(after_cross["viewed_map_id"], json!(37));
        assert_eq!(after_cross["center_wx"], json!(42.0));
        assert_eq!(after_cross["center_wy"], json!(-84.0));

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn offline_teleport_to_submap_37_inherits_teyvat_filters_and_loads_catalog_immediately() {
        let root = std::env::temp_dir().join(format!(
            "gh_app_submap37_offline_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        state.world_map.set_headless(true);
        let _ = state.mutate_and_save_config(|c| c.no_browser_fallback_enabled = true);
        assert_eq!(state.pin_source_mode(), "no_browser_local");

        // User enabled global labels [17, 44] on Teyvat (map 2) only; map 37 was never visited.
        {
            let mut f = state.local_filters.lock().unwrap();
            f.set_active_labels(2, [17, 44].into_iter().collect())
                .unwrap();
        }
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map37_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": {
                    "point_list": [
                        { "id": 370001, "label_id": 17, "x_pos": 10.0, "y_pos": 20.0 },
                        { "id": 370002, "label_id": 44, "x_pos": 30.0, "y_pos": 40.0 }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map37_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": {
                    "tree": [{
                        "id": 1, "name": "Chests", "icon": "",
                        "children": [
                            { "id": 17, "name": "Common Chest", "icon": "", "children": [] },
                            { "id": 44, "name": "Exquisite Chest", "icon": "", "children": [] }
                        ]
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        state.open_world_map();
        let _ = state.push_world_map_player_ex(
            37,
            10.0,
            20.0,
            Some(0.0),
            Some(0.0),
            false,
            None,
            String::new(),
            true,
        );
        // Default listener fires once background load completes -> map 37 pins appear immediately.
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.local_catalog.get_loaded_index(37).is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(state.local_catalog.get_loaded_index(37).is_some());
        let snap37 = state.build_world_map_snapshot(37, None);
        assert_eq!(snap37.viewed_map_id, 37);
        assert_eq!(
            snap37.pins.len(),
            2,
            "submap 37 must inherit Teyvat filters [17, 44] offline without opening Web Map"
        );

        state.close_world_map();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_web_filter_updates_persist_for_offline_submaps_while_protecting_manual_edits() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let root = std::env::temp_dir().join(format!(
            "gh_web_persist_m34_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let state = make_test_state(&root);
        state.world_map.set_headless(true);
        let _ = state.mutate_and_save_config(|c| c.no_browser_fallback_enabled = true);
        let cb = Arc::new(crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)));
        state.server.set_callbacks(Some(cb));
        let rt = tokio::runtime::Runtime::new().expect("web persist tokio rt");
        let port = rt.block_on(state.server.start()).expect("start sync server");

        let post_map_tab = |path: &str, body_val: Value| {
            let body = serde_json::to_vec(&body_val).unwrap();
            rt.block_on(async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(req.as_bytes()).await.unwrap();
                s.write_all(&body).await.unwrap();
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf).await;
            });
        };

        // 1. Live HoYoLAB updates on Map 2 ([17] -> [17, 44]) continuously persist to local_filters.json.
        post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab-w1",
                "provider": "hoyolab",
                "map_id": 2,
                "active_area_id": 0,
                "pins": [],
                "active_label_ids": [17]
            }),
        );
        post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab-w1",
                "provider": "hoyolab",
                "map_id": 2,
                "active_area_id": 0,
                "pins": [],
                "active_label_ids": [17, 44]
            }),
        );
        let disk_after_web = LocalFilterState::load_or_default(&state.paths.local_filters_path());
        assert_eq!(
            disk_after_web.active_labels(2),
            std::collections::BTreeSet::from([17, 44])
        );
        assert!(!disk_after_web.user_edited_maps.contains(&2));

        // 2. Close Web Map and switch offline to Map 34 (Sea of Bygone Eras).
        post_map_tab(
            "/tab_visibility",
            json!({
                "tab_id": "tab-w1",
                "provider_id": "hoyolab",
                "visible": false,
                "focused": false,
                "interacted": false,
                "closing": true,
                "no_tabs_remaining": true
            }),
        );
        assert_eq!(state.pin_source_mode(), "no_browser_local");
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map34_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": {
                    "point_list": [
                        { "id": 340001, "label_id": 17, "x_pos": -100.0, "y_pos": -500.0 }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map34_v1.json"),
            serde_json::to_vec(&json!({
                "retcode": 0,
                "data": {
                    "tree": [{
                        "id": 1, "name": "Chests", "icon": "",
                        "children": [
                            { "id": 17, "name": "Common Chest", "icon": "", "children": [] },
                            { "id": 999, "name": "Teyvat Only Zero", "icon": "", "children": [] }
                        ]
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(34);
        let snap34 = state.build_world_map_snapshot(34, None);
        assert_eq!(snap34.pins.len(), 1, "Map 34 must inherit persisted [17, 44] from Map 2");
        assert_eq!(snap34.pins[0].id, "340001");
        let shown_ids: Vec<u32> = snap34
            .groups
            .iter()
            .flat_map(|g| g.items.iter())
            .map(|i| i.label_id)
            .collect();
        assert_eq!(
            shown_ids,
            vec![17],
            "0/0 Teyvat-only category 999 must be hidden on sub-map 34"
        );

        // 3. Manual App Map edit sets user_edited_maps and survives reconnect with unchanged web filter,
        //    then clears when clicking [Pull from Web] (SyncFiltersFromWeb) or on active web filter change.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 521,
        });
        assert!(state.local_filters.lock().unwrap().user_edited_maps.contains(&2));

        post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab-w2",
                "provider": "hoyolab",
                "map_id": 2,
                "active_area_id": 0,
                "pins": [],
                "active_label_ids": [17, 44]
            }),
        );
        assert!(state.is_hoyolab_live_filter_overridden(2));
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([17, 44, 521])
        );

        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SyncFiltersFromWeb {
            map_id: 2,
        });
        assert!(!state.is_hoyolab_live_filter_overridden(2));
        assert!(!state.local_filters.lock().unwrap().user_edited_maps.contains(&2));
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([17, 44])
        );

        // Manual edit followed by active Web Map change replaces local_filters and clears user_edited_maps.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 490,
        });
        assert!(state.local_filters.lock().unwrap().user_edited_maps.contains(&2));
        post_map_tab(
            "/lan_pins",
            json!({
                "tab_id": "tab-w2",
                "provider": "hoyolab",
                "map_id": 2,
                "active_area_id": 0,
                "pins": [],
                "active_label_ids": [23]
            }),
        );
        assert!(!state.is_hoyolab_live_filter_overridden(2));
        assert!(!state.local_filters.lock().unwrap().user_edited_maps.contains(&2));
        assert_eq!(
            state.local_filters.lock().unwrap().active_labels(2),
            std::collections::BTreeSet::from([23])
        );

        rt.block_on(state.server.stop());
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn foreign_live_provider_honors_app_filters_when_edited_or_wide_pins_empty() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_foreign_live_filters_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        let cb = Arc::new(crate::callbacks::AppServerCallbacks::new(Arc::clone(&state)));
        state.server.set_callbacks(Some(cb));
        let port = state.server.start().await.expect("start sync server");
        std::fs::create_dir_all(&state.paths.cache_dir).unwrap();
        let tree = json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1,
                    "name": "Group",
                    "children": [{"id": 5, "name": "Anemoculus", "icon": ""}]
                }]
            }
        });
        let list = json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    {"id": 5001, "label_id": 5, "x_pos": -5000.0, "y_pos": -7000.0, "display_state": 1}
                ]
            }
        });
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_tree_map2_v1.json"),
            tree.to_string(),
        )
        .unwrap();
        std::fs::write(
            state.paths.cache_dir.join("crossmap_hoyo_pts_map2_v1.json"),
            list.to_string(),
        )
        .unwrap();
        let _ = state.local_catalog.load_or_build_from_disk(2);

        // Register a live AppSample client via `/tab_visibility` + `/poll?since=-1`.
        let post_map_tab = |path: &'static str, body: Value| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body_bytes = serde_json::to_vec(&body).expect("serialize test JSON");
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect test sync_server");
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-GH-Caller-Tier: map-tab\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_bytes.len()
            );
            stream.write_all(req.as_bytes()).await.expect("write header");
            stream.write_all(&body_bytes).await.expect("write body");
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read response");
        };
        post_map_tab(
            "/tab_visibility",
            json!({
                "tab_id": "tab_appsample",
                "provider_id": "appsample",
                "visible": true,
                "focused": true,
                "interacted": true
            }),
        )
        .await;
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect poll");
            let req = format!(
                "GET /poll?since=-1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).await.expect("write poll");
            let mut raw = Vec::new();
            let _ = stream.read_to_end(&mut raw).await;
        }
        {
            let mut lf = state.local_filters.lock().unwrap();
            // Even when persisted HoYoLAB `user_edited_maps` is set (the exact #ticket-0019 bug!),
            // opening AppSample live must mirror AppSample's pins, filters, and marked progress —
            // NEVER hijack them with unmarked HoYoLAB catalog pins (`0% 0/4957`).
            lf.set_active_labels(2, std::collections::BTreeSet::from([5])).unwrap();
            lf.show_marked_on_radar = true;
            assert!(lf.user_edited_maps.contains(&2));
        }
        state.on_lan_pins_received(&json!({
            "tab_id": "tab_appsample",
            "provider_id": "appsample",
            "map_id": 2,
            "filter_sig": "seelie,chest",
            "total_visible": 500,
            "marked_visible": 320,
            "names": ["Seelie", "Common Chest"],
            "icon_urls": [],
            "categories": [
                {"id": 17, "name": "Seelie", "count": 400, "marked_count": 300},
                {"id": 18, "name": "Common Chest", "count": 100, "marked_count": 20}
            ],
            "pins": [
                ["appsample:999", -7005.0, -5005.0, 17, null, 0, 0, 0, 0, 0, -1],
                ["appsample:998", -7010.0, -5010.0, 17, null, 1, 0, 0, 0, 0, -1]
            ]
        }));
        *state.radar_pins.lock().unwrap() = Some((
            2,
            Arc::new(vec![
                RadarPin {
                    id: "appsample:999".to_owned(),
                    lat: -7005.0,
                    lng: -5005.0,
                    label_id: 17,
                    icon_url: None,
                    floor_id: None,
                    marked: false,
                    is_underground: false,
                    icon_sign: 0,
                    z_level: 0,
                    category: "Seelie".to_owned(),
                },
                RadarPin {
                    id: "appsample:998".to_owned(),
                    lat: -7010.0,
                    lng: -5010.0,
                    label_id: 17,
                    icon_url: None,
                    floor_id: None,
                    marked: true,
                    is_underground: false,
                    icon_sign: 0,
                    z_level: 0,
                    category: "Seelie".to_owned(),
                },
            ]),
        ));
        state.radar_pins_gen.fetch_add(1, Ordering::Release);

        let snap_live = state.build_world_map_snapshot(2, None);
        assert_eq!(snap_live.pin_source_mode, "browser_live");
        assert!(!snap_live.web_filter_overridden);
        assert_eq!(snap_live.region_collected, 320);
        assert_eq!(snap_live.region_total, 500);
        assert_eq!(snap_live.groups[0].name, "AppSample");
        assert_eq!(snap_live.groups[0].items[0].name, "Seelie");
        assert_eq!(snap_live.groups[0].items[0].collected_count, 300);
        assert_eq!(snap_live.groups[0].items[0].total_count, 400);
        assert_eq!(snap_live.pins.len(), 2);
        assert!(snap_live.pins.iter().any(|p| p.id == "appsample:999" && !p.marked));
        assert!(snap_live.pins.iter().any(|p| p.id == "appsample:998" && p.marked));

        // Toggling `show_marked` OFF hides already-marked AppSample pins cleanly.
        {
            state.local_filters.lock().unwrap().show_marked_on_radar = false;
        }
        let snap_unmarked_only = state.build_world_map_snapshot(2, None);
        assert_eq!(snap_unmarked_only.pins.len(), 1);
        assert_eq!(snap_unmarked_only.pins[0].id, "appsample:999");

        // Explicitly toggling a HoYoLAB App filter while AppSample is live enters session
        // override mode (`web_filter_overridden == true`) and immediately enables the clicked
        // label on the first click (P1 #10: no stale double-click required), then `SyncFiltersFromWeb` snaps back.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 5,
        });
        let snap_override = state.build_world_map_snapshot(2, None);
        assert!(snap_override.web_filter_overridden);
        assert_eq!(snap_override.pins.len(), 1);
        assert_eq!(snap_override.pins[0].id, "5001");
        // Clicking label 5 a second time toggles it off cleanly while keeping override active.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 5,
        });
        let snap_toggled_off = state.build_world_map_snapshot(2, None);
        assert!(snap_toggled_off.web_filter_overridden);
        assert!(snap_toggled_off.pins.is_empty());

        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::SyncFiltersFromWeb {
            map_id: 2,
        });
        let snap_resynced = state.build_world_map_snapshot(2, None);
        assert!(!snap_resynced.web_filter_overridden);
        assert_eq!(snap_resynced.pins.len(), 1);
        assert_eq!(snap_resynced.pins[0].id, "appsample:999");

        // Changing filters on AppSample web map also clears any session override automatically.
        state.set_live_web_filter_override(2, std::collections::BTreeSet::from([5]));
        assert!(state.is_live_web_filter_overridden(2));
        state.on_lan_pins_received(&json!({
            "tab_id": "tab_appsample",
            "provider_id": "appsample",
            "map_id": 2,
            "filter_sig": "seelie",
            "total_visible": 400,
            "marked_visible": 300,
            "names": ["Seelie"],
            "icon_urls": [],
            "categories": [{"id": 17, "name": "Seelie", "count": 400, "marked_count": 300}],
            "pins": [["appsample:999", -7005.0, -5005.0, 17, null, 0, 0, 0, 0, 0, -1]]
        }));
        assert!(!state.is_live_web_filter_overridden(2));

        // When browser closes cleanly into No-Browser mode even WITH persisted `user_edited_maps`,
        // cached AppSample pins + progress stay visible (never replaced by 0%-marked HoYoLAB pins).
        post_map_tab(
            "/tab_visibility",
            json!({
                "tab_id": "tab_appsample",
                "provider_id": "appsample",
                "visible": false,
                "closing": true,
                "no_tabs_remaining": true
            }),
        )
        .await;
        let snap_offline = state.build_world_map_snapshot(2, None);
        assert_eq!(snap_offline.pin_source_mode, "no_browser_local");
        assert_eq!(snap_offline.region_collected, 300);
        assert_eq!(snap_offline.region_total, 400);
        assert_eq!(snap_offline.pins.len(), 1);
        assert_eq!(snap_offline.pins[0].id, "appsample:999");

        state.server.stop().await;

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn alt_f12_creates_zip_immediately_when_no_browser_connected() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_alt_f12_no_browser_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);
        assert!(!state.server.has_active_client(10.0));
        let bundle = state.handle_debug_action("hotkey_debug", "", false);
        assert_eq!(bundle["success"], json!(true));
        assert_eq!(
            bundle["zip_created"],
            json!(true),
            "Alt+F12 without any browser connected must create a ready-to-share .zip immediately"
        );
        let zip_name = bundle["zip_name"].as_str().unwrap_or("");
        assert!(zip_name.ends_with(".zip"), "expected zip_name, got {zip_name:?}");

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn closing_browser_and_cold_no_browser_start_preserve_pins_for_all_four_providers() {
        for (provider, pin_id, cat_name) in [
            ("appsample", "appsample:32432", "Seelie"),
            ("kongying", "kongying:7788", "Chest"),
            ("hoyolab", "5001", "Anemoculus"),
            ("miyoushe", "5002", "Geoculus"),
        ] {
            let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "gh_app_4map_offline_{provider}_{}_{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);

            // Session 1: receive `/lan_pins` from provider (even while World Map & Radar are closed),
            // then browser closes -> `on_active_owner_changed(None, provider)`.
            {
                let state = make_test_state(&root);
                state.on_lan_pins_received(&json!({
                    "provider_id": provider,
                    "map_id": 2,
                    "names": [cat_name],
                    "icon_urls": [],
                    "categories": [{"id": 5, "name": cat_name, "count": 1}],
                    "pins": [[pin_id, -7005.0, -5005.0, 5, null, 0, 0, 0, 0, 0, -1]]
                }));
                // Simulate browser closing cleanly.
                state.on_active_owner_changed(None, provider);

                // Even without a browser (no_browser_local) and with no HoYoLAB catalog loaded,
                // App Map & Mini-HUD keep the synced pin alive!
                let snap = state.build_world_map_snapshot(2, None);
                assert_eq!(snap.pin_source_mode, "no_browser_local");
                assert!(
                    snap.pins.iter().any(|p| p.id == pin_id),
                    "provider {provider}: pin {pin_id} vanished after closing browser"
                );
                let _ = state.refresh_local_pins_from_loaded_index(2, -7000.0, -5000.0);
                assert!(
                    state.nav_controller.lock().unwrap().get_pin(pin_id).is_some(),
                    "provider {provider}: Mini-HUD lost nearby pin {pin_id} after closing browser"
                );

                state.nav_hud.close();
                state.hud_toast.close();
                state.guide_fetcher.stop();
                state.audio.close();
                state.capturer.close();
            }

            // Session 2: cold restart with ZERO browser ever opened!
            // Synced pins must reload from `foreign_pins_cache_v1.json` immediately and support offline marking.
            {
                let state2 = make_test_state(&root);
                let snap2 = state2.build_world_map_snapshot(2, None);
                assert_eq!(snap2.pin_source_mode, "no_browser_local");
                assert!(
                    snap2.pins.iter().any(|p| p.id == pin_id && !p.marked),
                    "provider {provider}: pin {pin_id} missing on cold no-browser launch"
                );
                state2.record_local_journal_op(2, pin_id, PinOpAction::Mark);
                let snap3 = state2.build_world_map_snapshot(2, None);
                assert!(
                    !snap3.pins.iter().any(|p| p.id == pin_id),
                    "provider {provider}: marked pin {pin_id} should hide when show_marked is false"
                );
                state2.nav_hud.close();
                state2.hud_toast.close();
                state2.guide_fetcher.stop();
                state2.audio.close();
                state2.capturer.close();
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn b1_b4_b6_b8_p1_edge_cases_for_multibrowser_and_offline_sync() {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gh_app_edge_audit_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = make_test_state(&root);

        // 1. B1: Unmarked cached AppSample & Kongying pins are locally managed offline.
        state.on_lan_pins_received(&json!({
            "provider_id": "appsample",
            "map_id": 2,
            "names": ["Seelie"],
            "icon_urls": [],
            "categories": [{"id": 0, "name": "Seelie", "count": 2}],
            "pins": [
                ["appsample:111", -7001.0, -5001.0, 0, null, 0, 0, 0, 0, 0, -1],
                ["appsample:222", -7002.0, -5002.0, 0, null, 1, 0, 0, 0, 0, -1]
            ]
        }));
        let as_pin = NavPin {
            id: "appsample:111".to_owned(),
            map_id: 2,
            lat: -7001.0,
            lng: -5001.0,
            ..Default::default()
        };
        assert!(
            state.is_locally_managed_pin(&as_pin),
            "B1: unmarked cached AppSample pin must be locally managed for offline Alt+F"
        );

        // 2. B8(a): TogglePinMark unmarks a web-marked AppSample pin even with no journal baseline.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::TogglePinMark {
            map_id: 2,
            pin_id: "appsample:222".to_owned(),
        });
        {
            let cache = state.foreign_pins_cache.lock().unwrap();
            let p222 = cache.find_pin(2, "appsample:222").expect("pin 222");
            assert!(
                !p222.marked,
                "B8(a): TogglePinMark must unmark a web-marked pin with no journal baseline"
            );
        }

        // 3. B6: Turning Radar ON offline never clobbers offline marks with stale LAN snapshot.
        state.record_local_journal_op(2, "appsample:111", PinOpAction::Mark);
        state.lan_companion.update_pins_snapshot(json!({
            "provider_id": "appsample",
            "map_id": 2,
            "names": ["Seelie"],
            "pins": [["appsample:111", -7001.0, -5001.0, 0, null, 0, 0, 0, 0, 0, -1]]
        }));
        state.apply_radar_enabled(true);
        {
            let cache = state.foreign_pins_cache.lock().unwrap();
            let p111 = cache.find_pin(2, "appsample:111").expect("pin 111");
            assert!(
                p111.marked,
                "B6: apply_radar_enabled offline must never overwrite foreign_pins_cache mark"
            );
        }
        state.shutdown_radar();

        // 4. P1 #10: Clicking label 17 when leaving foreign view enables 17 on first click even if
        //    old HoYoLAB local_filters already had 17 selected.
        {
            let mut f = state.local_filters.lock().unwrap();
            let _ = f.set_active_labels(2, std::collections::BTreeSet::from([17]));
        }
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ToggleLabel {
            map_id: 2,
            label_id: 17,
        });
        {
            let f = state.local_filters.lock().unwrap();
            assert!(
                f.effective_active_labels(2).contains(&17),
                "P1 #10: ToggleLabel leaving foreign view must enable clicked label on first click"
            );
        }

        // 5. B4: ClearFilters offline must NOT flood stale cached AppSample pins back onto map.
        state.handle_world_map_action(gh_hud::world_map::WorldMapAction::ClearFilters { map_id: 2 });
        let snap_cleared = state.build_world_map_snapshot(2, None);
        assert!(
            snap_cleared.pins.is_empty(),
            "B4: ClearFilters offline must keep pins empty instead of leaking cached foreign pins"
        );

        // 6. P1 #15: NAV_MARK error feedback rolls back optimistic mirror_live_pin_mark.
        state.mirror_live_pin_mark(2, "appsample:222", true);
        assert!(
            state
                .foreign_pins_cache
                .lock()
                .unwrap()
                .find_pin(2, "appsample:222")
                .unwrap()
                .marked
        );
        let cb = crate::callbacks::AppServerCallbacks::new(Arc::clone(&state));
        let _ = gh_core::traits::ServerCallbacks::on_action_feedback(
            &cb,
            &json!({
                "event_type": "NAV_MARK",
                "action": "mark",
                "status": "error",
                "pin_id": "appsample:222",
                "map_id": 2
            }),
        );
        assert!(
            !state
                .foreign_pins_cache
                .lock()
                .unwrap()
                .find_pin(2, "appsample:222")
                .unwrap()
                .marked,
            "P1 #15: NAV_MARK error feedback must roll back optimistic live mark"
        );

        // 7. P1 #9: Provider-scoped set_pin_marked prevents hoyolab vs miyoushe cross-mutation.
        state.on_lan_pins_received(&json!({
            "provider_id": "hoyolab",
            "map_id": 2,
            "names": ["Chest"],
            "pins": [["90001", 10.0, 20.0, 17, null, 0, 0, 0, 0, 0, -1]]
        }));
        state.on_lan_pins_received(&json!({
            "provider_id": "miyoushe",
            "map_id": 2,
            "names": ["Chest"],
            "pins": [["90001", 10.0, 20.0, 17, null, 0, 0, 0, 0, 0, -1]]
        }));
        {
            let mut cache = state.foreign_pins_cache.lock().unwrap();
            let _ = cache.set_pin_marked_for_provider(Some("hoyolab"), 2, "90001", true);
            assert!(
                cache
                    .find_pin_for_provider(Some("hoyolab"), 2, "90001")
                    .unwrap()
                    .marked
            );
            assert!(
                !cache
                    .find_pin_for_provider(Some("miyoushe"), 2, "90001")
                    .unwrap()
                    .marked,
                "P1 #9: marking pin on hoyolab must not mutate miyoushe cache"
            );
        }

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn video_follow_default_off_rejects_bad_jpeg_and_drives_pause_cooldown_and_radar_marker() {
        let root = std::env::temp_dir().join(format!(
            "gh_video_follow_state_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&root);
        let state = make_test_state(&root);

        // 1. Default OFF = zero-overhead no-op, no tracker allocated, no radar marker.
        assert!(!state.is_video_follow_enabled());
        let off = state
            .ingest_video_follow_frame(&json!({ "tab_id": 1 }), b"not-a-jpeg")
            .expect("disabled ingest returns ok=true enabled=false");
        assert_eq!(off["enabled"], json!(false));
        assert_eq!(off["reason"], json!("disabled"));
        assert!(state.video_follow.lock().unwrap().tracker.is_none());
        assert!(state.active_video_follow_streamer().is_none());

        // 2. Enable via set_nav_hud -> bad JPEG is rejected with InvalidArgument.
        let res = state
            .set_nav_hud(&json!({ "video_follow_enabled": true }))
            .expect("enable video_follow");
        assert_eq!(res["video_follow_enabled"], json!(true));
        assert!(state.is_video_follow_enabled());
        assert!(
            state
                .ingest_video_follow_frame(&json!({ "tab_id": 1 }), b"corrupt-jpeg")
                .is_err()
        );

        // 3. Drive FollowPlayEngine + active_video_follow_streamer + manual_resume cooldown.
        {
            let mut gs = state.game_state.lock().unwrap();
            gs.last_pos = Some(json!({ "map_id": 2, "world_x": 0.0, "world_y": 0.0, "heading": 0.0 }));
            gs.last_pos_at = Some(Instant::now());
        }
        let now_s = state.start_instant.elapsed().as_secs_f64();
        {
            let mut vf = state.video_follow.lock().unwrap();
            for i in 0..3 {
                let ts = (now_s - 0.8 + f64::from(i) * 0.4).max(0.0);
                let _ = vf.engine.step(gh_core::follow_play::FollowPlayStepInput {
                    now_s: ts,
                    player: Some(gh_core::follow_play::WorldPoseSample {
                        map_id: 2,
                        world_x: 0.0,
                        world_y: 0.0,
                        heading_deg: Some(0.0),
                        is_underground: false,
                        floor_id: None,
                        confidence: 1.0,
                        timestamp_s: ts,
                    }),
                    streamer: Some(gh_core::follow_play::WorldPoseSample {
                        map_id: 2,
                        world_x: 80.0,
                        world_y: 0.0,
                        heading_deg: Some(90.0),
                        is_underground: true,
                        floor_id: Some(101),
                        confidence: 0.9,
                        timestamp_s: ts,
                    }),
                    video_paused: false,
                    manual_resume: false,
                });
            }
        }
        let marker = state
            .active_video_follow_streamer()
            .expect("streamer marker must be active for Live Radar");
        assert_eq!(marker.map_id, 2);
        assert!(marker.paused);
        assert!(marker.is_underground);
        assert!((marker.world_x - 80.0).abs() < 1e-6);

        // Hands-free command broadcasts VIDEO_FOLLOW_CMD and enters cooldown when paused.
        let cmd_res = state
            .dispatch_video_follow_control(gh_core::follow_play::FollowPlayControlAction::SeekBack5);
        assert_eq!(cmd_res["ok"], json!(true));
        assert_eq!(cmd_res["action"], json!("seek_rel"));
        assert_eq!(cmd_res["delta_s"], json!(-5.0));

        // Empty-body manual_resume frame transitions Paused -> Cooldown cleanly and claims browser ownership.
        let cd = state
            .ingest_video_follow_frame(
                &json!({ "tab_id": 1, "browser_id": "chrome-a", "paused": false, "manual_resume": true }),
                &[],
            )
            .expect("manual_resume ok");
        assert_eq!(cd["state"], json!("cooldown"));
        assert_eq!(cd["action"], json!("none"));

        // Second browser while chrome-a is active is politely ignored without clobbering state.
        let ignored = state
            .ingest_video_follow_frame(
                &json!({ "tab_id": 99, "browser_id": "edge-b", "paused": false }),
                &[],
            )
            .expect("non-owner returns ok ignored");
        assert_eq!(ignored["ignored_non_owner"], json!(true));
        assert_eq!(ignored["reason"], json!("other_browser_owner"));
        assert_eq!(
            state.video_follow.lock().unwrap().owner_browser_id.as_deref(),
            Some("chrome-a")
        );

        // Once previous owner goes silent past TTL (>5s), second browser cleanly takes over.
        {
            let mut vf = state.video_follow.lock().unwrap();
            vf.owner_last_seen_s = (vf.owner_last_seen_s - 6.0).max(-10.0);
        }
        let took_over = state
            .ingest_video_follow_frame(
                &json!({ "tab_id": 99, "browser_id": "edge-b", "paused": false }),
                &[],
            )
            .expect("ttl takeover ok");
        assert!(took_over.get("ignored_non_owner").is_none());
        assert_eq!(
            state.video_follow.lock().unwrap().owner_browser_id.as_deref(),
            Some("edge-b")
        );

        // 4. Disabling immediately resets FSM, owner & drops Radar marker.
        let _ = state
            .set_nav_hud(&json!({ "video_follow_enabled": false }))
            .expect("disable video_follow");
        assert!(state.active_video_follow_streamer().is_none());
        assert_eq!(
            state.video_follow.lock().unwrap().engine.state(),
            gh_core::follow_play::FollowPlayState::Idle
        );

        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn video_overlay_zero_overhead_lifecycle_ws_telemetry_and_commands() {
        let root = std::env::temp_dir().join(format!(
            "gh_video_overlay_state_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let state = make_test_state(&root);

        // 1. Default OFF = strict zero overhead (None controller).
        assert!(!state.is_video_overlay_enabled());
        assert!(!state.is_video_overlay_active());
        assert!(state.video_overlay.lock().unwrap().is_none());

        // 1b. Early WS telemetry arriving BEFORE overlay spawns is cached and immediately seeded.
        state.handle_video_follow_ws_message(
            "chrome-ov",
            &json!({
                "type": "telemetry",
                "tab_id": 77,
                "title_token": "GH-VF-early1234567",
                "current_time_s": 42.0,
                "duration_s": 1200.0,
                "paused": true,
                "muted": false,
                "playback_rate": 1.0,
                "video_res": [1920, 1080],
                "mirror_active": true
            }),
        );

        // 2. Enabling video_overlay via set_nav_hud + apply_video_overlay_enabled spawns controller.
        let res = state
            .set_nav_hud(&json!({ "video_overlay_enabled": true, "video_overlay_opacity": 0.92 }))
            .expect("enable video_overlay");
        assert_eq!(res["video_overlay_enabled"], json!(true));
        assert_eq!(res["video_follow_enabled"], json!(true));
        state.apply_video_overlay_enabled(true);
        assert!(state.is_video_overlay_active());
        assert!(state.video_overlay.lock().unwrap().is_some());
        {
            let guard = state.video_overlay.lock().unwrap();
            let seeded = guard.as_ref().unwrap().current_telemetry();
            assert_eq!(seeded.title_token.as_deref(), Some("GH-VF-early1234567"));
            assert!((seeded.current_time_s - 42.0).abs() < 0.01);
        }

        // 3. WS telemetry updates overlay controller and active_tab_id cleanly.
        state.handle_video_follow_ws_message(
            "chrome-ov",
            &json!({
                "type": "telemetry",
                "tab_id": 77,
                "title_token": "GH-VF-a1b2",
                "current_time_s": 88.5,
                "duration_s": 1200.0,
                "paused": false,
                "muted": false,
                "playback_rate": 1.0,
                "video_rect_css": [0.0, 56.0, 1280.0, 720.0],
                "viewport_css": [1280.0, 776.0],
                "dpr": 1.0,
                "video_res": [1920, 1080],
                "tab_capture_active": true,
                "mirror_active": true
            }),
        );
        {
            let guard = state.video_overlay.lock().unwrap();
            let tel = guard.as_ref().unwrap().current_telemetry();
            assert_eq!(tel.title_token.as_deref(), Some("GH-VF-a1b2"));
            assert_eq!(tel.video_res, Some([1920, 1080]));
            assert!((tel.current_time_s - 88.5).abs() < 0.01);
        }

        // 3b. App restart: saved as on, controller gone. Only a browser that mirrors brings it back.
        let telemetry = |mirror: bool| {
            json!({ "type": "telemetry", "tab_id": 77, "title_token": "GH-VF-a1b2", "mirror_active": mirror })
        };
        state.shutdown_video_overlay();
        assert!(state.is_video_overlay_enabled());
        state.handle_video_follow_ws_message("chrome-ov", &telemetry(false));
        assert!(!state.is_video_overlay_active());
        state.handle_video_follow_ws_message("chrome-ov", &telemetry(true));
        assert!(state.is_video_overlay_active());

        // 4. Overlay CloseOverlay command persists off & tears down controller to None.
        state.handle_video_overlay_command(gh_core::follow_play::FollowPlayOverlayCommand::SeekTo(120.0));
        state.handle_video_overlay_command(gh_core::follow_play::FollowPlayOverlayCommand::CloseOverlay);
        assert!(!state.is_video_overlay_enabled());
        assert!(!state.is_video_overlay_active());
        assert!(state.video_overlay.lock().unwrap().is_none());

        // 5. Closed by the player: late telemetry must not open it again.
        state.handle_video_follow_ws_message("chrome-ov", &telemetry(true));
        assert!(!state.is_video_overlay_active());

        // 6. The extension ignores a cmd_seq that is not above the last one it saw, also across an
        //    app restart, and reads it as a JS number.
        let last_seq = state.video_follow_cmd_seq.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1));
        let next_run = initial_video_follow_cmd_seq();
        assert!(next_run > last_seq && next_run < (1 << 53));

        state.shutdown_video_overlay();
        state.nav_hud.close();
        state.hud_toast.close();
        state.guide_fetcher.stop();
        state.audio.close();
        state.capturer.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}
