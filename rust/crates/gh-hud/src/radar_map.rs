//! Native Floating Live Radar Map (60 FPS) — pure-Rust `tiny-skia` + `WS_EX_LAYERED`
//! click-through overlay styled to harmonize with Genshin Impact's celestial UI.
//!
//! Key architectural invariants:
//! - **Zero-overhead when disabled:** `gh-app` holds `Option<RadarMapController>` (`None` when
//!   `radar_enabled == false`) and destroys the window, render thread, decoder thread, and all
//!   RGBA LRU caches on disable.
//! - **North-Up HoYoLAB projection:** Matches HoYoLAB web map & Genshin's locked-North minimap,
//!   with 60 Hz rotating player arrow + camera FOV cone, underground floor overlays (`reflect_y`
//!   honored), waypoints, route legs, and pre-baked HoYoLAB category icons.
//! - **Zero-blank tiles:** Walks parent zoom tiles (`tz - 1 .. min_zoom`) while HD tiles stream in
//!   from the unified `.webp` cache; disk I/O and decoding happen off the 60 Hz render thread.
//! - **CV safety:** Automatically forces `WDA_EXCLUDEFROMCAPTURE` if the radar rectangle overlaps
//!   the top-left minimap/Paimon CV zones, even when OBS/Discord `capture_visible` is enabled.

use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use crate::layered::{
    CoalesceAction, LayeredHandler, LayeredWindowConfig, LayeredWindowCtx, LayeredWindowHost,
    TIMER_ID_COALESCE_FLUSH, TIMER_ID_HOVER_FADE, UiCoalescer, WM_APP_HOST_HOVER_CFG,
    join_with_timeout, query_monitor_bounds,
};
use crate::map_viewport::{
    CachedMapMeta, DecodedAssetBank, ICON_MISS_RETRY_AFTER, IconKey, MarkerUiKind,
    ViewportCamera, build_floor_vertical_meta, build_rounded_rect_path,
    decode_circular_category_icon, decode_image_bytes_to_pixmap, draw_hoyolab_marker,
    draw_map_tiles, draw_player_fov_and_arrow, draw_route_continuity_threads, draw_route_legs,
    draw_target_beacon_ring, draw_underground_overlay, is_pin_same_floor,
    resolve_floor_overlay, resolve_floor_vertical_rel,
    underground_overlay_screen_box_scaled, world_to_px_scaled as world_to_radar_px_scaled,
};
#[cfg(test)]
use crate::map_viewport::FloorVerticalRel;
use crate::nav_hud::{HudOffscreenFrame, LOCKED_TARGET_GOLD, wrap_deg_signed};
use cosmic_text::{Ellipsize, Wrap};
use gh_core::config::{
    DEFAULT_RADAR_ZOOM, RADAR_OPACITY_MAX, RADAR_OPACITY_MIN, RADAR_ZOOM_MAX, RADAR_ZOOM_MIN,
};
use gh_core::frame::RectI32;
use gh_core::multimap::{FloorOverlayRecord, MultimapDb};
use gh_core::ui_layout::compute_ui_layout;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tiny_skia::{
    BlendMode, Color, FillRule, LineCap, Mask, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke,
    Transform,
};
use gh_core::WM_APP;

pub const WM_APP_RADAR_UPDATE: u32 = WM_APP + 41;
pub const WM_APP_RADAR_HIDE: u32 = WM_APP + 42;
pub const WM_APP_RADAR_EDIT: u32 = WM_APP + 43;
pub const WM_APP_RADAR_ASSET_READY: u32 = WM_APP + 44;

pub const TIMER_ID_RADAR_ANIM: usize = 301;
pub const TIMER_ID_RADAR_LEASE: usize = 302;
pub const TIMER_ID_RADAR_PERSIST: usize = 303;

/// Adaptive Radar timer interval capping software render duty cycle to <= 25% of one core.
#[inline]
pub fn adaptive_radar_tick_ms(ewma_render_ms: f64) -> u32 {
    if !ewma_render_ms.is_finite() || ewma_render_ms <= 4.0 {
        RADAR_ANIM_TICK_MS
    } else {
        (ewma_render_ms * 4.0).round().clamp(16.0, 50.0) as u32
    }
}

pub const RADAR_ANIM_TICK_MS: u32 = 16;
pub const RADAR_LEASE_MS: u64 = 400;
/// Lease window granted by [`RadarMapController::renew_lease`] while the game stays visible
/// unfocused (checked every 250 ms by the tracking loop).
pub const RADAR_UNFOCUSED_LEASE_MS: u64 = 750;
const RADAR_LEASE_CHECK_MS: u32 = 140;
const RADAR_PERSIST_DEBOUNCE_MS: u32 = 300;

pub const RADAR_MIN_SIZE: (i32, i32) = (220, 200);
pub const RADAR_MAX_SIZE: (i32, i32) = (960, 800);

const MAX_TILE_LRU: usize = 32;
const MAX_ICON_LRU: usize = 512;
const MAX_UG_LRU: usize = 4;
const MAX_TILE_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ICON_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_UG_CACHE_BYTES: usize = 64 * 1024 * 1024;
const TELEPORT_SNAP_M: f64 = 45.0;
const POS_SPRING_OMEGA: f64 = 13.5;
const ROT_SMOOTH_RATE: f64 = 30.0;
const RADAR_ZOOM_WHEEL_STEP: f64 = 0.18;

/// Scale of HoYoLAB 1× CSS marker geometry (`42×45 px` native) inside the compact Radar overlay.
const RADAR_PIN_SCALE: f32 = 0.72;
const RADAR_WAYPOINT_SCALE: f32 = 0.64;

const _: () = assert!(WM_APP_RADAR_UPDATE != crate::layered::CAPTURE_AFFINITY_MSG);
const _: () = assert!(WM_APP_RADAR_HIDE != crate::layered::CAPTURE_AFFINITY_MSG);
const _: () = assert!(WM_APP_RADAR_EDIT != crate::layered::CAPTURE_AFFINITY_MSG);
const _: () = assert!(WM_APP_RADAR_ASSET_READY != crate::layered::CAPTURE_AFFINITY_MSG);
const _: () = assert!(WM_APP_RADAR_UPDATE != WM_APP_HOST_HOVER_CFG);
const _: () = assert!(WM_APP_RADAR_HIDE != WM_APP_HOST_HOVER_CFG);
const _: () = assert!(WM_APP_RADAR_EDIT != WM_APP_HOST_HOVER_CFG);
const _: () = assert!(WM_APP_RADAR_ASSET_READY != WM_APP_HOST_HOVER_CFG);
const _: () = assert!(TIMER_ID_RADAR_ANIM != crate::layered::TIMER_ID_WDA_REFRESH);
const _: () = assert!(TIMER_ID_RADAR_LEASE != crate::layered::TIMER_ID_WDA_REFRESH);
const _: () = assert!(TIMER_ID_RADAR_PERSIST != crate::layered::TIMER_ID_WDA_REFRESH);
const _: () = assert!(TIMER_ID_RADAR_ANIM != TIMER_ID_HOVER_FADE);
const _: () = assert!(TIMER_ID_RADAR_LEASE != TIMER_ID_HOVER_FADE);
const _: () = assert!(TIMER_ID_RADAR_PERSIST != TIMER_ID_HOVER_FADE);
const _: () = assert!(TIMER_ID_RADAR_ANIM != TIMER_ID_COALESCE_FLUSH);
const _: () = assert!(TIMER_ID_RADAR_LEASE != TIMER_ID_COALESCE_FLUSH);
const _: () = assert!(TIMER_ID_RADAR_PERSIST != TIMER_ID_COALESCE_FLUSH);

/// Compact pin entry parsed once from `/lan_pins` (zero JSON parsing on the 60 Hz render thread).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RadarPin {
    pub id: String,
    pub lat: f64,
    pub lng: f64,
    pub label_id: i32,
    pub icon_url: Option<String>,
    pub floor_id: Option<String>,
    pub marked: bool,
    pub is_underground: bool,
    pub icon_sign: i32,
    pub z_level: i32,
    pub category: String,
}

/// Default cyan RGBA color for legacy TSP route legs when no section color is provided.
pub const DEFAULT_RADAR_ROUTE_COLOR: [u8; 4] = [126, 232, 255, 228];

/// Route leg segment in world coordinates (`lat`/`lng` = `world_y`/`world_x`).
#[derive(Debug, Clone, PartialEq)]
pub struct RadarRouteLeg {
    pub from_lat: f64,
    pub from_lng: f64,
    pub to_lat: f64,
    pub to_lng: f64,
    pub done: bool,
    pub step_index: usize,
    /// Section stroke RGBA color (matches M-Map route overlay palette).
    pub color: [u8; 4],
    /// True for the currently active route section; false for secondary sections.
    pub emphasized: bool,
}

/// Active target, locked pin, or suggested route teleport highlighted on the Radar.
#[derive(Debug, Clone, PartialEq)]
pub struct RadarTargetHint {
    pub id: String,
    pub lat: f64,
    pub lng: f64,
    pub is_locked: bool,
    pub is_underground: bool,
    pub floor_id: Option<String>,
    /// True when this target originates from an active RouteDocument (stop or anchor teleport).
    pub is_route_stop: bool,
    /// Optional section accent RGBA used for the highlight ring (matches M-Map overlay).
    pub accent: Option<[u8; 4]>,
}

/// Live Video Follow-Play streamer beacon rendered on Live Radar & Native World Map.
#[derive(Debug, Clone, PartialEq)]
pub struct RadarStreamerMarker {
    pub map_id: i32,
    pub world_x: f64,
    pub world_y: f64,
    pub heading_deg: Option<f64>,
    pub paused: bool,
    pub cooldown_s: u8,
    pub distance_m: Option<f64>,
    pub is_underground: bool,
    pub nearest_tp_label: Option<String>,
    /// Recent world-space breadcrumb trail showing which path/cliff the streamer just traversed.
    pub trail: Vec<(f64, f64)>,
}

/// Immutable per-tick scene snapshot pushed from `tracking_loop` to `RadarMapController`.
#[derive(Debug, Clone)]
pub struct RadarScene {
    pub game_rect: RectI32,
    pub map_id: i32,
    /// Monotonic view generation stamped by the producer (`0` = unstamped/legacy).
    /// Intentionally omitted from `frame_render_signature` so unchanged frames skip redraws.
    pub view_generation: u64,
    pub world_x: f64,
    pub world_y: f64,
    pub vx: f64,
    pub vy: f64,
    pub body_heading: Option<f64>,
    pub camera_heading: Option<f64>,
    pub is_underground: bool,
    pub group_id: Option<i32>,
    pub floor_id: Option<i32>,
    pub floor_short: String,
    pub pins: Arc<Vec<RadarPin>>,
    pub excluded_ids: Arc<HashSet<String>>,
    pub focus_keys: Arc<HashSet<String>>,
    pub target: Option<RadarTargetHint>,
    /// Suggested teleport waypoint for the active route section (highlighted just like M-Map).
    pub route_anchor: Option<RadarTargetHint>,
    pub route_legs: Arc<Vec<RadarRouteLeg>>,
    /// Optional Video Follow-Play streamer beacon (rose-magenta dart + top-right status pill).
    pub streamer: Option<RadarStreamerMarker>,
    pub capture_visible: bool,
    pub edit_hint: String,
}

/// Empty card the Radar shows in Edit Mode before it has any scene (first run, login screen,
/// before the tracker's first lock), so it can still be moved and resized. `game_rect` anchors it
/// the way a live scene's game window would.
#[derive(Debug, Clone, PartialEq)]
pub struct RadarEditPlaceholder {
    pub game_rect: RectI32,
    /// Bottom hint line, the same text as the live Edit Mode hint.
    pub edit_hint: String,
    /// Centre line saying why no map is drawn.
    pub status: String,
}

/// Map id no `MultimapDb` holds, so a placeholder scene draws no tiles, waypoints or overlays.
const PLACEHOLDER_MAP_ID: i32 = -1;

/// What the Radar draws on the next frame.
#[derive(Debug, Clone)]
enum RadarFrame {
    Hide,
    Live(Arc<RadarScene>),
    /// Edit Mode without any scene: empty card plus a centre status line instead of the arrow.
    Placeholder(Arc<RadarScene>, String),
}

/// Picks the frame to draw using `Arc::clone` instead of deep-cloning `RadarScene`.
fn choose_radar_frame_arc(
    scene: Option<&Arc<RadarScene>>,
    scene_fresh: bool,
    edit_mode: bool,
    placeholder: Option<&RadarEditPlaceholder>,
) -> RadarFrame {
    match (scene, edit_mode) {
        (Some(s), true) => RadarFrame::Live(Arc::clone(s)),
        (Some(s), false) if scene_fresh => RadarFrame::Live(Arc::clone(s)),
        (None, true) => placeholder.map_or(RadarFrame::Hide, |p| {
            RadarFrame::Placeholder(Arc::new(placeholder_scene(p)), p.status.clone())
        }),
        _ => RadarFrame::Hide,
    }
}

#[cfg(test)]
fn choose_radar_frame(
    scene: Option<&RadarScene>,
    scene_fresh: bool,
    edit_mode: bool,
    placeholder: Option<&RadarEditPlaceholder>,
) -> RadarFrame {
    match (scene, edit_mode) {
        (Some(s), true) => RadarFrame::Live(Arc::new(s.clone())),
        (Some(s), false) if scene_fresh => RadarFrame::Live(Arc::new(s.clone())),
        (None, true) => placeholder.map_or(RadarFrame::Hide, |p| {
            RadarFrame::Placeholder(Arc::new(placeholder_scene(p)), p.status.clone())
        }),
        _ => RadarFrame::Hide,
    }
}

fn placeholder_scene(p: &RadarEditPlaceholder) -> RadarScene {
    RadarScene {
        game_rect: p.game_rect,
        map_id: PLACEHOLDER_MAP_ID,
        view_generation: 0,
        world_x: 0.0,
        world_y: 0.0,
        vx: 0.0,
        vy: 0.0,
        body_heading: None,
        camera_heading: None,
        is_underground: false,
        group_id: None,
        floor_id: None,
        floor_short: String::new(),
        pins: Arc::new(Vec::new()),
        excluded_ids: Arc::new(HashSet::new()),
        focus_keys: Arc::new(HashSet::new()),
        target: None,
        route_anchor: None,
        route_legs: Arc::new(Vec::new()),
        streamer: None,
        capture_visible: false,
        edit_hint: p.edit_hint.clone(),
    }
}

/// Game window a dragged/resized Radar is saved against: the scene's, else the placeholder's
/// (the same rect [`choose_radar_frame`] drew it against).
fn layout_anchor_rect(
    scene: Option<&RadarScene>,
    placeholder: Option<&RadarEditPlaceholder>,
) -> Option<RectI32> {
    scene
        .map(|s| s.game_rect)
        .or_else(|| placeholder.map(|p| p.game_rect))
}

/// Edit Mode ends on its own after [`crate::nav_hud::EDIT_TIMEOUT_S`], like the Mini-HUD's, so a
/// Radar that ignores hide requests while editing can never stay stuck on screen.
fn radar_edit_timed_out(edit_mode: bool, since_edit_start: Duration) -> bool {
    edit_mode && since_edit_start.as_secs_f64() > crate::nav_hud::EDIT_TIMEOUT_S
}

/// Callback invoked when the user finishes moving, resizing, or scrolling zoom/opacity in Edit Mode.
pub type RadarLayoutCallback =
    Arc<dyn Fn(Option<[f64; 4]>, f64, f64) + Send + Sync + 'static>;

/// Acyclic asset bridge implemented in `gh-app` over `HoyolabHdTileProvider`,
/// `UndergroundOverlayProvider`, `PinIconCache`, and `MultimapDb`.
pub trait RadarAssetSource: Send + Sync + 'static {
    fn maps_db(&self) -> Arc<MultimapDb>;
    fn tile_generation(&self) -> u64;
    fn icon_generation(&self) -> u64;
    fn get_color_tile_bytes(&self, map_id: i32, zoom: i32, tx: i32, ty: i32) -> Option<Vec<u8>>;
    fn prefetch_color_tiles_async(&self, map_id: i32, tiles: &[(i32, i32, i32)]);
    fn get_ug_overlay_bytes(&self, map_id: i32, group_id: i32, floor_id: i32) -> Option<Vec<u8>>;
    fn get_icon_bytes_or_request(&self, map_id: i32, label_id: i32) -> Option<Vec<u8>>;
    fn get_icon_url_bytes_or_request(&self, _url: &str) -> Option<Vec<u8>> {
        None
    }
    fn get_marker_ui_asset_or_request(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }
}

/// Computes the default bottom-right Radar rectangle (landscape `~1.42:1`) matching the user's
/// reference placement: sits neatly below the 4-character party list and cleanly covers Genshin's
/// bottom-right `UID: XXXXXXXXX` watermark across 16:9 / 16:10 / 21:9 resolutions.
pub fn compute_default_radar_rect(game_rect: RectI32) -> RectI32 {
    let gw = game_rect.width.max(640) as f64;
    let gh = game_rect.height.max(480) as f64;
    let s = (gh / 1080.0).clamp(1.0, 2.0);
    let max_w = (560.0 * s).min(RADAR_MAX_SIZE.0 as f64);
    let max_h = (395.0 * s).min(RADAR_MAX_SIZE.1 as f64);
    let w = (gw * 0.24).round().clamp((340.0 * s).min(max_w), max_w) as i32;
    let h = (gh * 0.295).round().clamp((240.0 * s).min(max_h), max_h) as i32;
    let margin_r = ((gh / 1080.0) * 10.0).round().clamp(6.0, 18.0) as i32;
    let margin_b = ((gh / 1080.0) * 4.0).round().clamp(2.0, 10.0) as i32;
    RectI32 {
        x: game_rect.x + game_rect.width - w - margin_r,
        y: game_rect.y + game_rect.height - h - margin_b,
        width: w,
        height: h,
    }
}

/// Resolves screen-space Radar rect from optional relative `[x_rel, y_rel, w_rel, h_rel]`
/// or falls back to [`compute_default_radar_rect`], clamped within the monitor work area.
pub fn resolve_radar_rect(
    game_rect: RectI32,
    rel: Option<[f64; 4]>,
    work_area: Option<(i32, i32, i32, i32)>,
) -> RectI32 {
    let mut r = if let Some([rx, ry, rw, rh]) = rel {
        let gw = game_rect.width.max(320) as f64;
        let gh = game_rect.height.max(240) as f64;
        let w = (rw * gw).round() as i32;
        let h = (rh * gh).round() as i32;
        let w = w.clamp(RADAR_MIN_SIZE.0, RADAR_MAX_SIZE.0);
        let h = h.clamp(RADAR_MIN_SIZE.1, RADAR_MAX_SIZE.1);
        let x = game_rect.x + (rx * gw).round() as i32;
        let y = game_rect.y + (ry * gh).round() as i32;
        RectI32 {
            x,
            y,
            width: w,
            height: h,
        }
    } else {
        compute_default_radar_rect(game_rect)
    };

    if let Some((wl, wt, wr, wb)) = work_area
        && wr > wl
        && wb > wt
    {
        r.width = r.width.clamp(RADAR_MIN_SIZE.0, (wr - wl).min(RADAR_MAX_SIZE.0));
        r.height = r.height.clamp(RADAR_MIN_SIZE.1, (wb - wt).min(RADAR_MAX_SIZE.1));
        r.x = r.x.clamp(wl, (wr - r.width).max(wl));
        r.y = r.y.clamp(wt, (wb - r.height).max(wt));
    }
    r
}

/// Converts a screen-space Radar rect back to relative `[x_rel, y_rel, w_rel, h_rel]` inside `game_rect`.
pub fn radar_rect_to_relative(window_rect: RectI32, game_rect: RectI32) -> Option<[f64; 4]> {
    if game_rect.width <= 0 || game_rect.height <= 0 || window_rect.width <= 0 || window_rect.height <= 0 {
        return None;
    }
    let gw = game_rect.width as f64;
    let gh = game_rect.height as f64;
    let rx = ((window_rect.x - game_rect.x) as f64 / gw).clamp(0.0, 0.98);
    let ry = ((window_rect.y - game_rect.y) as f64 / gh).clamp(0.0, 0.98);
    let rw = (window_rect.width as f64 / gw).clamp(0.05, 0.85);
    let rh = (window_rect.height as f64 / gh).clamp(0.05, 0.85);
    Some([
        (rx * 10_000.0).round() / 10_000.0,
        (ry * 10_000.0).round() / 10_000.0,
        (rw * 10_000.0).round() / 10_000.0,
        (rh * 10_000.0).round() / 10_000.0,
    ])
}

/// Returns true if `radar_rect` intersects either Desktop or Gamepad top-left minimap / Paimon
/// CV zones (padded by `16 px`), in which case `WDA_EXCLUDEFROMCAPTURE` MUST be forced on.
pub fn radar_overlaps_cv_zones(radar_rect: RectI32, game_rect: RectI32) -> bool {
    if game_rect.width <= 0 || game_rect.height <= 0 {
        return true;
    }
    let pad = 16;
    let rx0 = radar_rect.x;
    let ry0 = radar_rect.y;
    let rx1 = radar_rect.x + radar_rect.width;
    let ry1 = radar_rect.y + radar_rect.height;
    for is_gamepad in [false, true] {
        let Ok(layout) =
            compute_ui_layout(game_rect.width as u32, game_rect.height as u32, is_gamepad)
        else {
            return true;
        };
        for z in [layout.minimap_rect, layout.paimon_rect] {
            let zx0 = game_rect.x + z.x - pad;
            let zy0 = game_rect.y + z.y - pad;
            let zx1 = game_rect.x + z.x + z.width + pad;
            let zy1 = game_rect.y + z.y + z.height + pad;
            if rx0 < zx1 && rx1 > zx0 && ry0 < zy1 && ry1 > zy0 {
                return true;
            }
        }
    }
    false
}

/// North-Up world-to-screen projection (exact match with HoYoLAB / LAN Companion).
#[inline]
pub fn world_to_radar_px(
    wx: f64,
    wy: f64,
    center_wx: f64,
    center_wy: f64,
    zoom: f64,
    cx: f32,
    cy: f32,
) -> (f32, f32) {
    world_to_radar_px_scaled(wx, wy, center_wx, center_wy, 2f64.powf(zoom), cx, cy)
}

/// Transforms an underground `FloorOverlayRecord` onto Radar pixel space, returning
/// `(dst_x, dst_y, dst_w, dst_h, reflect_y)`.
pub fn underground_overlay_screen_box(
    rec: &FloorOverlayRecord,
    center_wx: f64,
    center_wy: f64,
    zoom: f64,
    cx: f32,
    cy: f32,
) -> Option<(f32, f32, f32, f32, bool)> {
    underground_overlay_screen_box_scaled(
        rec,
        center_wx,
        center_wy,
        2f64.powf(zoom),
        cx,
        cy,
    )
}

enum DecodeReq {
    Tile(i32, i32, i32, i32, u64),
    Icon(IconKey, u64, u64),
    UiSprite(MarkerUiKind, u64, u64),
    Ug(i32, i32, i32, u64),
    Shutdown,
}

/// Analytic 1D critically-damped spring step (`C¹` velocity-continuous, zero overshoot).
#[inline]
pub(crate) fn step_critically_damped_axis(
    pos: f64,
    vel: f64,
    target: f64,
    omega: f64,
    dt: f64,
) -> (f64, f64) {
    let x = pos - target;
    let exp = (-omega * dt).exp();
    let new_pos = target + (x + (vel + omega * x) * dt) * exp;
    let new_vel = (vel - (vel + omega * x) * omega * dt) * exp;
    (new_pos, new_vel)
}

// ---------------------------------------------------------------------------
// Shared State Between Controller API, UI Thread, and Decoder Thread
// ---------------------------------------------------------------------------

struct RadarShared {
    scene: Option<Arc<RadarScene>>,
    last_scene_at: Option<Instant>,
    lease_expires_at: Option<Instant>,
    /// Counts `update` calls, so an off-screen renderer can tell a new scene from an old one on
    /// its own clock.
    scene_seq: u64,
    edit_mode: bool,
    edit_started: Instant,
    edit_placeholder: Option<RadarEditPlaceholder>,
    rel_rect: Option<[f64; 4]>,
    zoom: f64,
    opacity: f64,
    capture_visible: bool,
    last_tile_gen: u64,
    last_icon_gen: u64,
}

impl RadarShared {
    fn new(
        rel_rect: Option<[f64; 4]>,
        zoom: f64,
        opacity: f64,
        capture_visible: bool,
        assets: &dyn RadarAssetSource,
    ) -> Self {
        Self {
            scene: None,
            last_scene_at: None,
            lease_expires_at: None,
            scene_seq: 0,
            edit_mode: false,
            edit_started: Instant::now(),
            edit_placeholder: None,
            rel_rect,
            zoom: zoom.clamp(RADAR_ZOOM_MIN, RADAR_ZOOM_MAX),
            opacity: opacity.clamp(RADAR_OPACITY_MIN, RADAR_OPACITY_MAX),
            capture_visible,
            last_tile_gen: assets.tile_generation(),
            last_icon_gen: assets.icon_generation(),
        }
    }
}

fn radar_window_config(screen_offset: (i32, i32)) -> LayeredWindowConfig {
    LayeredWindowConfig {
        class_prefix: "GenshinHelperRadarMap",
        window_title: "GenshinHelperRadarMap",
        thread_name: "GH_RadarMap",
        screen_offset,
        enable_wda: true,
        initial_capture_visible: false,
        wda_refresh_ms: crate::layered::WDA_REFRESH_MS,
        resizable: true,
        clamp_to_monitor: true,
        min_size: RADAR_MIN_SIZE,
        max_size: RADAR_MAX_SIZE,
        resize_border_px: 10,
        hover_fade_enabled: true,
        hover_fade_min_alpha: 64,
    }
}

#[allow(clippy::too_many_arguments)]
fn frame_render_signature(
    w: u32,
    h: u32,
    scene: &RadarScene,
    rx: f64,
    ry: f64,
    body_deg: f64,
    cam_deg: f64,
    zoom: f64,
    edit_mode: bool,
    status: Option<&str>,
    cur_tile_gen: u64,
    cur_icon_gen: u64,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    scene.game_rect.x.hash(&mut hasher);
    scene.game_rect.y.hash(&mut hasher);
    scene.game_rect.width.hash(&mut hasher);
    scene.game_rect.height.hash(&mut hasher);
    scene.map_id.hash(&mut hasher);
    rx.to_bits().hash(&mut hasher);
    ry.to_bits().hash(&mut hasher);
    body_deg.to_bits().hash(&mut hasher);
    cam_deg.to_bits().hash(&mut hasher);
    zoom.to_bits().hash(&mut hasher);
    edit_mode.hash(&mut hasher);
    status.hash(&mut hasher);
    cur_tile_gen.hash(&mut hasher);
    cur_icon_gen.hash(&mut hasher);
    scene.is_underground.hash(&mut hasher);
    scene.group_id.hash(&mut hasher);
    scene.floor_id.hash(&mut hasher);
    scene.floor_short.hash(&mut hasher);
    scene.edit_hint.hash(&mut hasher);
    (Arc::as_ptr(&scene.pins) as usize, scene.pins.len()).hash(&mut hasher);
    (Arc::as_ptr(&scene.excluded_ids) as usize, scene.excluded_ids.len()).hash(&mut hasher);
    (Arc::as_ptr(&scene.focus_keys) as usize, scene.focus_keys.len()).hash(&mut hasher);
    (Arc::as_ptr(&scene.route_legs) as usize, scene.route_legs.len()).hash(&mut hasher);
    let hash_hint = |hash: &mut DefaultHasher, opt: Option<&RadarTargetHint>| {
        if let Some(t) = opt {
            true.hash(hash);
            t.id.hash(hash);
            t.lat.to_bits().hash(hash);
            t.lng.to_bits().hash(hash);
            t.is_locked.hash(hash);
            t.is_underground.hash(hash);
            t.floor_id.hash(hash);
            t.is_route_stop.hash(hash);
            t.accent.hash(hash);
        } else {
            false.hash(hash);
        }
    };
    hash_hint(&mut hasher, scene.target.as_ref());
    hash_hint(&mut hasher, scene.route_anchor.as_ref());
    if let Some(ref st) = scene.streamer {
        true.hash(&mut hasher);
        st.map_id.hash(&mut hasher);
        st.world_x.round().to_bits().hash(&mut hasher);
        st.world_y.round().to_bits().hash(&mut hasher);
        st.heading_deg.map(|h| h.round() as i32).hash(&mut hasher);
        st.paused.hash(&mut hasher);
        st.cooldown_s.hash(&mut hasher);
        st.distance_m.map(|d| d.round() as i32).hash(&mut hasher);
        st.is_underground.hash(&mut hasher);
        st.nearest_tp_label.hash(&mut hasher);
        st.trail.len().hash(&mut hasher);
        for &(tx, ty) in &st.trail {
            tx.round().to_bits().hash(&mut hasher);
            ty.round().to_bits().hash(&mut hasher);
        }
    } else {
        false.hash(&mut hasher);
    }
    hasher.finish()
}

struct RadarUiState {
    shared: Arc<Mutex<RadarShared>>,
    assets: Arc<dyn RadarAssetSource>,
    bank: Arc<Mutex<DecodedAssetBank>>,
    decode_tx: mpsc::SyncSender<DecodeReq>,
    update_coalescer: Arc<UiCoalescer>,
    update_dirty: Arc<AtomicBool>,
    asset_dirty_gen_plus1: Arc<AtomicU64>,
    active_generation: Arc<AtomicU64>,
    active_map_id: Arc<AtomicI32>,
    on_layout_saved: Option<RadarLayoutCallback>,
    fonts: HudFonts,
    // Reusable zero-alloc render buffers
    pixmap: Option<Pixmap>,
    clip_mask: Option<Mask>,
    clip_mask_size: (u32, u32),
    fallback_mask: Option<Mask>,
    fallback_mask_size: (u32, u32),
    cached_map_meta: Option<Arc<CachedMapMeta>>,
    n_badge_cache: Option<(bool, Pixmap)>,
    floor_pill_cache: Option<(String, Pixmap)>,
    badge_cache_dpi_q: u16,
    // 60 Hz smoother state (C¹ critically-damped position spring + snappy rotation EMA)
    smooth_wx: Option<f64>,
    smooth_wy: Option<f64>,
    smooth_vx: f64,
    smooth_vy: f64,
    smooth_body_deg: Option<f64>,
    smooth_cam_deg: Option<f64>,
    last_map_id: Option<i32>,
    last_anim_ts: Option<Instant>,
    anim_timer_active: bool,
    anim_tick_ms: u32,
    ewma_render_ms: f64,
    lease_timer_active: bool,
    pending_persist: bool,
    last_presented_rect: Option<RectI32>,
    last_presented_alpha: Option<u8>,
    last_rendered_sig: Option<u64>,
    last_forced_wda_exclude: Option<bool>,
    last_effective_alpha: u8,
    live_interaction_rect: Option<RectI32>,
    // Tile prefetch throttle
    last_prefetch_ts: Option<Instant>,
    /// When `true` (`HeadlessRadarRenderer`), asset decodes run synchronously inline with zero
    /// background threads and zero Win32 HWND. Live `RadarMapController` keeps this `false`.
    sync_decode: bool,
    sync_decoded_any: AtomicBool,
}

impl RadarUiState {
    fn queue_tile_decode(&self, map_id: i32, z: i32, tx: i32, ty: i32) {
        let key = (map_id, z, tx, ty);
        if self.sync_decode {
            let already = {
                let b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.contains_tile(&key)
            };
            if !already
                && let Some(pm) = self
                    .assets
                    .get_color_tile_bytes(map_id, z, tx, ty)
                    .and_then(|bytes| decode_image_bytes_to_pixmap(&bytes))
            {
                let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.insert_tile(key, pm);
                self.sync_decoded_any.store(true, Ordering::Relaxed);
            }
            return;
        }
        let view_gen = self.active_generation.load(Ordering::Acquire);
        let should_send = {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            if b.contains_tile(&key) || b.pending_tiles.contains(&key) {
                false
            } else {
                b.pending_tiles.insert(key);
                true
            }
        };
        if should_send
            && self
                .decode_tx
                .try_send(DecodeReq::Tile(map_id, z, tx, ty, view_gen))
                .is_err()
        {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            b.pending_tiles.remove(&key);
        }
    }

    fn queue_icon_decode(&self, key: IconKey, icon_gen: u64) {
        if let IconKey::Label(_, lid) = &key
            && *lid <= 0
        {
            return;
        }
        if let IconKey::Url(url) = &key
            && url.trim().is_empty()
        {
            return;
        }
        if self.sync_decode {
            let skip = {
                let b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.icons.contains(&key)
                    || b.icon_miss_gen.get(&key).is_some_and(|&(g, at)| {
                        g == icon_gen && at.elapsed() < ICON_MISS_RETRY_AFTER
                    })
            };
            if !skip {
                let raw_bytes = match &key {
                    IconKey::Label(map_id, label_id) => {
                        self.assets.get_icon_bytes_or_request(*map_id, *label_id)
                    }
                    IconKey::Url(url) => self.assets.get_icon_url_bytes_or_request(url),
                };
                let decoded = raw_bytes.and_then(|bytes| decode_circular_category_icon(&bytes));
                let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pm) = decoded {
                    b.icon_miss_gen.remove(&key);
                    b.insert_icon(key, pm);
                    self.sync_decoded_any.store(true, Ordering::Relaxed);
                } else {
                    b.record_icon_miss(key, icon_gen);
                }
            }
            return;
        }
        let view_gen = self.active_generation.load(Ordering::Acquire);
        let should_send = {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            if b.icons.contains(&key)
                || b.pending_icons.contains(&key)
                || b.icon_miss_gen.get(&key).is_some_and(|&(g, at)| {
                    g == icon_gen && at.elapsed() < ICON_MISS_RETRY_AFTER
                })
            {
                false
            } else {
                b.pending_icons.insert(key.clone());
                true
            }
        };
        if should_send
            && self
                .decode_tx
                .try_send(DecodeReq::Icon(key.clone(), icon_gen, view_gen))
                .is_err()
        {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            b.pending_icons.remove(&key);
        }
    }

    fn ensure_ui_sprites_queued(&self, icon_gen: u64) {
        for &kind in MarkerUiKind::ALL {
            if self.sync_decode {
                let skip = {
                    let b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                    b.ui_sprites.contains_key(&kind)
                        || b.ui_miss_gen.get(&kind).copied() == Some(icon_gen)
                };
                if !skip {
                    let decoded = self
                        .assets
                        .get_marker_ui_asset_or_request(kind.key())
                        .and_then(|bytes| decode_image_bytes_to_pixmap(&bytes));
                    let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pm) = decoded {
                        b.ui_miss_gen.remove(&kind);
                        b.ui_sprites.insert(kind, pm);
                        self.sync_decoded_any.store(true, Ordering::Relaxed);
                    } else {
                        b.ui_miss_gen.insert(kind, icon_gen);
                    }
                }
                continue;
            }
            let view_gen = self.active_generation.load(Ordering::Acquire);
            let should_send = {
                let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                if b.ui_sprites.contains_key(&kind)
                    || b.pending_ui.contains(&kind)
                    || b.ui_miss_gen.get(&kind).copied() == Some(icon_gen)
                {
                    false
                } else {
                    b.pending_ui.insert(kind);
                    true
                }
            };
            if should_send
                && self
                    .decode_tx
                    .try_send(DecodeReq::UiSprite(kind, icon_gen, view_gen))
                    .is_err()
            {
                let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.pending_ui.remove(&kind);
            }
        }
    }

    fn queue_ug_decode(&self, map_id: i32, group_id: i32, floor_id: i32) {
        let key = (map_id, group_id, floor_id);
        if self.sync_decode {
            let already = {
                let b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.ug.contains(&key)
            };
            if !already
                && let Some(pm) = self
                    .assets
                    .get_ug_overlay_bytes(map_id, group_id, floor_id)
                    .and_then(|bytes| decode_image_bytes_to_pixmap(&bytes))
            {
                let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                b.insert_ug(key, pm);
                self.sync_decoded_any.store(true, Ordering::Relaxed);
            }
            return;
        }
        let view_gen = self.active_generation.load(Ordering::Acquire);
        let should_send = {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            if b.ug.contains(&key) || b.pending_ug.contains(&key) {
                false
            } else {
                b.pending_ug.insert(key);
                true
            }
        };
        if should_send
            && self
                .decode_tx
                .try_send(DecodeReq::Ug(map_id, group_id, floor_id, view_gen))
                .is_err()
        {
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            b.pending_ug.remove(&key);
        }
    }

    fn ensure_anim_timer(&mut self, ctx: &LayeredWindowCtx<'_>, want: bool) {
        let target_ms = adaptive_radar_tick_ms(self.ewma_render_ms);
        if want && (!self.anim_timer_active || self.anim_tick_ms != target_ms) {
            ctx.set_timer(TIMER_ID_RADAR_ANIM, target_ms);
            self.anim_timer_active = true;
            self.anim_tick_ms = target_ms;
        } else if !want && self.anim_timer_active {
            ctx.kill_timer(TIMER_ID_RADAR_ANIM);
            self.anim_timer_active = false;
            self.anim_tick_ms = 0;
            self.last_anim_ts = None;
        }
    }

    fn ensure_lease_timer(&mut self, ctx: &LayeredWindowCtx<'_>, want: bool) {
        if want && !self.lease_timer_active {
            ctx.set_timer(TIMER_ID_RADAR_LEASE, RADAR_LEASE_CHECK_MS);
            self.lease_timer_active = true;
        } else if !want && self.lease_timer_active {
            ctx.kill_timer(TIMER_ID_RADAR_LEASE);
            self.lease_timer_active = false;
        }
    }

    fn ensure_cached_map_meta(&mut self, map_id: i32, db: &Arc<MultimapDb>) -> Arc<CachedMapMeta> {
        if let Some(ref cached) = self.cached_map_meta
            && cached.map_id == map_id
            && Arc::ptr_eq(&cached.db, db)
        {
            return Arc::clone(cached);
        }
        let built = Arc::new(CachedMapMeta {
            map_id,
            db: Arc::clone(db),
            floor_meta: build_floor_vertical_meta(db, map_id),
            floor_overlays: db.floor_overlays_for_map(map_id),
        });
        self.cached_map_meta = Some(Arc::clone(&built));
        built
    }

    fn schedule_persist_layout(&mut self, ctx: &LayeredWindowCtx<'_>) {
        self.pending_persist = true;
        ctx.set_timer(TIMER_ID_RADAR_PERSIST, RADAR_PERSIST_DEBOUNCE_MS);
    }

    fn flush_pending_persist(&mut self, ctx: &LayeredWindowCtx<'_>) {
        if self.pending_persist {
            ctx.kill_timer(TIMER_ID_RADAR_PERSIST);
            self.pending_persist = false;
            self.persist_layout(None);
        }
    }

    fn hide_clean(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        self.ensure_anim_timer(ctx, false);
        self.ensure_lease_timer(ctx, false);
        if let Some(rect) = ctx.end_direct_drag() {
            if self.pending_persist {
                ctx.kill_timer(TIMER_ID_RADAR_PERSIST);
                self.pending_persist = false;
            }
            if rect.width > 0 && rect.height > 0 {
                self.persist_layout(Some(rect));
            }
        }
        self.flush_pending_persist(ctx);
        self.live_interaction_rect = None;
        self.last_presented_rect = None;
        self.last_presented_alpha = None;
        self.last_rendered_sig = None;
        ctx.hide();
    }

    /// Steps the position spring and heading smoothing `dt` seconds toward `scene` and returns
    /// the smoothed `(world_x, world_y, body_deg, cam_deg)` to draw. A map change or a jump past
    /// [`TELEPORT_SNAP_M`] snaps instead of gliding.
    fn step_motion(
        &mut self,
        scene: &RadarScene,
        scale_px_per_world: f64,
        dt: f64,
    ) -> (f64, f64, f64, f64) {
        let jumped = self.last_map_id != Some(scene.map_id)
            || self.smooth_wx.zip(self.smooth_wy).is_none_or(|(px, py)| {
                (scene.world_x - px).hypot(scene.world_y - py) > TELEPORT_SNAP_M
            });

        if jumped {
            self.smooth_wx = Some(scene.world_x);
            self.smooth_wy = Some(scene.world_y);
            self.smooth_vx = 0.0;
            self.smooth_vy = 0.0;
            self.smooth_body_deg = scene.body_heading.or(scene.camera_heading);
            self.smooth_cam_deg = scene.camera_heading.or(scene.body_heading);
            self.last_map_id = Some(scene.map_id);
        } else {
            let alpha_rot = 1.0 - (-dt * ROT_SMOOTH_RATE).exp();
            if let (Some(px), Some(py)) = (self.smooth_wx, self.smooth_wy) {
                let err_px = (scene.world_x - px).hypot(scene.world_y - py) * scale_px_per_world;
                let speed_px = self.smooth_vx.hypot(self.smooth_vy) * scale_px_per_world;
                if err_px < 0.22 && speed_px < 1.5 {
                    // Micro-deadband when effectively stationary: keeps pins rock-solid.
                    self.smooth_vx = 0.0;
                    self.smooth_vy = 0.0;
                } else {
                    let (nx, nvx) = step_critically_damped_axis(
                        px,
                        self.smooth_vx,
                        scene.world_x,
                        POS_SPRING_OMEGA,
                        dt,
                    );
                    let (ny, nvy) = step_critically_damped_axis(
                        py,
                        self.smooth_vy,
                        scene.world_y,
                        POS_SPRING_OMEGA,
                        dt,
                    );
                    self.smooth_wx = Some(nx);
                    self.smooth_wy = Some(ny);
                    self.smooth_vx = nvx;
                    self.smooth_vy = nvy;
                }
            }
            if let Some(target_body) = scene.body_heading.or(scene.camera_heading) {
                let cur = self.smooth_body_deg.unwrap_or(target_body);
                let delta = wrap_deg_signed(target_body - cur);
                self.smooth_body_deg = Some(wrap_deg_signed(cur + delta * alpha_rot));
            }
            if let Some(target_cam) = scene.camera_heading.or(scene.body_heading) {
                let cur = self.smooth_cam_deg.unwrap_or(target_cam);
                let delta = wrap_deg_signed(target_cam - cur);
                self.smooth_cam_deg = Some(wrap_deg_signed(cur + delta * alpha_rot));
            }
        }

        let rx = self.smooth_wx.unwrap_or(scene.world_x);
        let ry = self.smooth_wy.unwrap_or(scene.world_y);
        let body_deg = self.smooth_body_deg.unwrap_or(0.0);
        let cam_deg = self.smooth_cam_deg.unwrap_or(body_deg);
        (rx, ry, body_deg, cam_deg)
    }

    fn step_and_render(&mut self, ctx: &mut LayeredWindowCtx<'_>, force_redraw: bool) {
        let (frame, edit_mode, mut rel_rect, zoom, base_opacity, want_cap) = {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if radar_edit_timed_out(g.edit_mode, g.edit_started.elapsed()) {
                g.edit_mode = false;
            }
            let scene_fresh = g
                .lease_expires_at
                .is_some_and(|dl| Instant::now() <= dl);
            (
                choose_radar_frame_arc(
                    g.scene.as_ref(),
                    scene_fresh,
                    g.edit_mode,
                    g.edit_placeholder.as_ref(),
                ),
                g.edit_mode,
                g.rel_rect,
                g.zoom,
                g.opacity,
                g.capture_visible,
            )
        };

        if ctx.is_edit_mode() != edit_mode {
            // Ending edit mode mid-drag must not leave a stale drag behind: end it now.
            if !edit_mode
                && let Some(rect) = ctx.end_direct_drag()
            {
                if self.pending_persist {
                    ctx.kill_timer(TIMER_ID_RADAR_PERSIST);
                    self.pending_persist = false;
                }
                if rect.width > 0 && rect.height > 0 {
                    self.persist_layout(Some(rect));
                    // Refresh snapshot so this frame renders at the final persisted rect.
                    rel_rect = self
                        .shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rel_rect;
                }
            }
            if !edit_mode {
                self.live_interaction_rect = None;
            }
            ctx.set_edit_mode(edit_mode);
        }

        let (scene, status) = match frame {
            RadarFrame::Hide => {
                self.hide_clean(ctx);
                return;
            }
            RadarFrame::Live(scene) => {
                let cur_gen = self.active_generation.load(Ordering::Acquire);
                let cur_map = self.active_map_id.load(Ordering::Acquire);
                if cur_gen > 0 && scene.view_generation > 0 && scene.view_generation < cur_gen {
                    return;
                }
                if cur_map != 0
                    && scene.map_id != 0
                    && scene.map_id != PLACEHOLDER_MAP_ID
                    && scene.map_id != cur_map
                {
                    return;
                }
                (scene, None)
            }
            RadarFrame::Placeholder(scene, status) => (scene, Some(status)),
        };

        if self.last_map_id.is_some_and(|prev| {
            prev != scene.map_id
                && prev != PLACEHOLDER_MAP_ID
                && scene.map_id != PLACEHOLDER_MAP_ID
        }) {
            self.cached_map_meta = None;
            self.floor_pill_cache = None;
            self.last_rendered_sig = None;
        }

        // Resolve target window rect (live direct drag/resize ALWAYS overrides persisted rel_rect).
        // Use full monitor bounds (`rcMonitor`) rather than `rcWork` so Borderless Fullscreen
        // players can drag/size the Radar all the way to the bottom edge over the UID watermark.
        let bounds = query_monitor_bounds(
            scene.game_rect.x + scene.game_rect.width / 2,
            scene.game_rect.y + scene.game_rect.height / 2,
        );
        let rect = if let Some(live) = self.live_interaction_rect {
            live
        } else {
            resolve_radar_rect(scene.game_rect, rel_rect, Some(bounds))
        };

        // CV Safety Guard: force WDA_EXCLUDEFROMCAPTURE whenever Radar overlaps top-left minimap/Paimon.
        let eff_cap_visible = want_cap && !radar_overlaps_cv_zones(rect, scene.game_rect);
        let force_exclude = !eff_cap_visible;
        if self.last_forced_wda_exclude != Some(force_exclude) {
            ctx.set_capture_visible(eff_cap_visible);
            self.last_forced_wda_exclude = Some(force_exclude);
        }

        // Step 60 Hz frame-rate-independent C¹ critically-damped position spring & rotation EMA.
        let now = Instant::now();
        let dt = self
            .last_anim_ts
            .map(|prev| now.duration_since(prev).as_secs_f64().clamp(0.001, 0.1))
            .unwrap_or(1.0 / 60.0);
        self.last_anim_ts = Some(now);

        let scale_px_per_world = 2f64.powf(zoom).max(0.1);
        let (rx, ry, body_deg, cam_deg) = self.step_motion(&scene, scale_px_per_world, dt);

        // User-configured opacity is passed as `base_alpha`; `LayeredWindowHost` composes
        // `CURSOR_SHOWING` hover-fade smoothly via `compose_hover_alpha(base_alpha, hover_alpha)`.
        let base_alpha = (base_opacity * 255.0).round().clamp(30.0, 255.0) as u8;
        self.last_effective_alpha = base_alpha;

        // Check whether new disk tiles/icons arrived since last frame.
        let cur_tile_gen = self.assets.tile_generation();
        let cur_icon_gen = self.assets.icon_generation();
        let assets_bumped = {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let changed = g.last_tile_gen != cur_tile_gen || g.last_icon_gen != cur_icon_gen;
            g.last_tile_gen = cur_tile_gen;
            g.last_icon_gen = cur_icon_gen;
            changed
        };

        let pos_err_px = (scene.world_x - rx).hypot(scene.world_y - ry) * scale_px_per_world;
        let speed_px = self.smooth_vx.hypot(self.smooth_vy) * scale_px_per_world;
        let body_err = scene
            .body_heading
            .or(scene.camera_heading)
            .map(|t| wrap_deg_signed(t - body_deg).abs())
            .unwrap_or(0.0);
        let cam_err = scene
            .camera_heading
            .or(scene.body_heading)
            .map(|t| wrap_deg_signed(t - cam_deg).abs())
            .unwrap_or(0.0);
        let motion_animating =
            pos_err_px > 0.25 || speed_px > 1.5 || body_err > 0.15 || cam_err > 0.15;

        let rect_changed = self.last_presented_rect != Some(rect);
        let w = rect.width.max(32) as u32;
        let h = rect.height.max(32) as u32;
        let frame_sig = frame_render_signature(
            w,
            h,
            &scene,
            rx,
            ry,
            body_deg,
            cam_deg,
            zoom,
            edit_mode,
            status.as_deref(),
            cur_tile_gen,
            cur_icon_gen,
        );
        let need_draw = force_redraw
            || rect_changed
            || motion_animating
            || assets_bumped
            || !ctx.is_visible()
            || self.last_rendered_sig != Some(frame_sig);

        if need_draw {
            let t_render = Instant::now();
            self.render_frame_into_pixmap(
                w,
                h,
                &scene,
                rx,
                ry,
                body_deg,
                cam_deg,
                zoom,
                edit_mode,
                status.as_deref(),
            );
            let keep_pos = ctx.is_dragging() && self.live_interaction_rect.is_none();
            if let Some(ref pm) = self.pixmap
                && ctx
                    .present_premultiplied_rgba(
                        rect.x,
                        rect.y,
                        w as i32,
                        h as i32,
                        pm.data(),
                        base_alpha,
                        keep_pos,
                    )
                    .is_ok()
            {
                self.last_presented_rect = Some(rect);
                self.last_presented_alpha = Some(base_alpha);
                self.last_rendered_sig = Some(frame_sig);
            }
            let render_ms = t_render.elapsed().as_secs_f64() * 1000.0;
            if self.ewma_render_ms <= 0.0 {
                self.ewma_render_ms = render_ms;
            } else {
                self.ewma_render_ms = self.ewma_render_ms * 0.75 + render_ms * 0.25;
            }
        } else if ctx.is_visible()
            && self.last_presented_alpha != Some(base_alpha)
            && ctx.present_alpha(base_alpha)
        {
            self.last_presented_alpha = Some(base_alpha);
        }

        // Dynamic timers: 0% CPU when converged & stationary! The lease timer also runs in Edit
        // Mode, where it ends an expired edit session.
        self.ensure_anim_timer(ctx, motion_animating || assets_bumped);
        self.ensure_lease_timer(ctx, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_frame_into_pixmap(
        &mut self,
        w: u32,
        h: u32,
        scene: &RadarScene,
        rx: f64,
        ry: f64,
        body_deg: f64,
        cam_deg: f64,
        zoom: f64,
        edit_mode: bool,
        placeholder_status: Option<&str>,
    ) {
        let realloc = self
            .pixmap
            .as_ref()
            .is_none_or(|p| p.width() != w || p.height() != h);
        if realloc {
            self.pixmap = Pixmap::new(w, h);
        }
        let Some(mut pm) = self.pixmap.take() else {
            return;
        };

        let wf = w as f32;
        let hf = h as f32;
        let dpi_scale = crate::layered::compute_dpi_scale(scene.game_rect.height, 1080.0, 0.75, 2.0);
        let pad = 2.0f32;
        let radius = (12.0 * dpi_scale).clamp(8.0, 18.0);

        // Cached rounded-rectangle clip mask for the map interior.
        if self.clip_mask_size != (w, h) || self.clip_mask.is_none() {
            let mut m = Mask::new(w, h);
            if let Some(ref mut mask) = m
                && let Some(path) = build_rounded_rect_path(
                    pad,
                    pad,
                    (wf - pad * 2.0).max(8.0),
                    (hf - pad * 2.0).max(8.0),
                    radius,
                )
            {
                mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
            }
            self.clip_mask = m;
            self.clip_mask_size = (w, h);
        }

        // 1-2. Deep Teyvat slate ocean backdrop. When `clip_mask` is ready, fill uniformly so map
        // tiles blit with `clip_mask = None` (15-20x faster `blit_opaque_subrect_bilinear`), then
        // apply the rounded-rect clip mask and paint the outer drop shadow via `DestinationOver`.
        if self.clip_mask.is_some() {
            pm.fill(Color::from_rgba8(20, 26, 38, 246));
        } else {
            pm.fill(Color::TRANSPARENT);
            if let Some(shadow_path) =
                build_rounded_rect_path(0.5, 1.0, wf - 1.0, hf - 1.5, radius + 1.0)
            {
                let mut p = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                p.set_color_rgba8(6, 9, 16, 115);
                pm.fill_path(&shadow_path, &p, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(bg_path) =
                build_rounded_rect_path(pad, pad, wf - pad * 2.0, hf - pad * 2.0, radius)
            {
                let mut p = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                p.set_color_rgba8(20, 26, 38, 246);
                pm.fill_path(&bg_path, &p, FillRule::Winding, Transform::identity(), None);
            }
        }

        let cx = wf * 0.5;
        let cy = hf * 0.5;
        let scale_px_per_world = 2f64.powf(zoom) * (dpi_scale as f64);

        // 3. Draw North-Up HoYoLAB Color Tiles with zero-blank parent fallback.
        let cam = ViewportCamera::new(rx, ry, zoom, w, h, dpi_scale);
        let maps_db = self.assets.maps_db();
        let map_meta = self.ensure_cached_map_meta(scene.map_id, &maps_db);
        let mut tiles_to_prefetch: Vec<(i32, i32, i32)> = Vec::new();
        let mut fallback_mask = self.fallback_mask.take();
        let mut fallback_mask_size = self.fallback_mask_size;
        if let Some(mdata) = maps_db.map(scene.map_id)
            && let Some(ref d2) = mdata.detail_v2
            && !d2.map_version.trim().is_empty()
        {
            draw_map_tiles(
                &mut pm,
                &cam,
                scene.map_id,
                d2,
                &self.bank,
                &mut fallback_mask,
                &mut fallback_mask_size,
                None,
                |tz, tx, ty| self.queue_tile_decode(scene.map_id, tz, tx, ty),
            );

            let eff_zoom = zoom + (dpi_scale as f64).log2();
            let tz = (eff_zoom.ceil() as i32).clamp(d2.min_zoom, d2.max_zoom);
            let half_w_world = (wf as f64 * 0.5) / scale_px_per_world;
            let half_h_world = (hf as f64 * 0.5) / scale_px_per_world;
            let (max_tx, max_ty) = d2.max_tile_xy(tz);

            // Velocity-ahead predictive ring prefetch (throttled to ~2 Hz).
            if self
                .last_prefetch_ts
                .is_none_or(|t0| t0.elapsed() >= Duration::from_millis(450))
            {
                self.last_prefetch_ts = Some(Instant::now());
                let lead_wx = rx + scene.vx.clamp(-80.0, 80.0) * 1.4;
                let lead_wy = ry + scene.vy.clamp(-80.0, 80.0) * 1.4;
                let (ptx0, ptx1, pty0, pty1) = d2.tile_range_for_world_rect(
                    lead_wx - half_w_world * 1.35,
                    lead_wx + half_w_world * 1.35,
                    lead_wy - half_h_world * 1.35,
                    lead_wy + half_h_world * 1.35,
                    tz,
                );
                for py in pty0..=pty1.min(max_ty) {
                    for px in ptx0..=ptx1.min(max_tx) {
                        tiles_to_prefetch.push((tz, px, py));
                    }
                }
            }
        }
        self.fallback_mask = fallback_mask;
        self.fallback_mask_size = fallback_mask_size;
        if let Some(ref mask) = self.clip_mask {
            apply_clip_mask_premul(&mut pm, mask);
            // Soft outer drop shadow feather painted underneath the clipped rounded card.
            if let Some(shadow_path) =
                build_rounded_rect_path(0.5, 1.0, wf - 1.0, hf - 1.5, radius + 1.0)
            {
                let mut p = Paint {
                    anti_alias: true,
                    blend_mode: BlendMode::DestinationOver,
                    ..Default::default()
                };
                p.set_color_rgba8(6, 9, 16, 115);
                pm.fill_path(&shadow_path, &p, FillRule::Winding, Transform::identity(), None);
            }
        }
        if !tiles_to_prefetch.is_empty() {
            self.assets
                .prefetch_color_tiles_async(scene.map_id, &tiles_to_prefetch);
        }

        // 4. Underground floor overlay (dim surface 0.56 + honor `reflect_y`).
        if scene.is_underground {
            if let Some(dim_path) =
                build_rounded_rect_path(pad, pad, wf - pad * 2.0, hf - pad * 2.0, radius)
            {
                let mut p = Paint::default();
                p.set_color_rgba8(10, 12, 18, 143); // rgba(10,12,18,0.56)
                pm.fill_path(&dim_path, &p, FillRule::Winding, Transform::identity(), self.clip_mask.as_ref());
            }
            if let Some(rec) = resolve_floor_overlay(
                &map_meta.floor_overlays,
                scene.group_id,
                scene.floor_id,
                rx,
                ry,
            ) {
                let ug_pm = {
                    let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
                    b.ug.get(&(rec.map_id, rec.group_id, rec.floor_id))
                };
                if let Some(ug_img) = ug_pm {
                    draw_underground_overlay(&mut pm, &cam, rec, &ug_img, self.clip_mask.as_ref());
                } else {
                    self.queue_ug_decode(rec.map_id, rec.group_id, rec.floor_id);
                }
            }
        }

        // 5. Active Route legs drawn beneath waypoints & pins (matches M-Map section colors).
        draw_route_legs(&mut pm, &cam, &scene.route_legs, self.clip_mask.as_ref());

        // 6-7. Collect visible Primary Teleports/Statues/Domains and visible pins first, then
        // batch-lookup all needed icons + UI sprites under ONE `self.bank.lock()` per frame.
        let cur_icon_gen = self.assets.icon_generation();
        self.ensure_ui_sprites_queued(cur_icon_gen);
        let floor_meta = &map_meta.floor_meta;
        let mut target_rendered = false;
        let mut anchor_rendered = false;

        struct NormalWaypoint<'a> {
            wp: &'a gh_core::multimap::WaypointEntry,
            sx: f32,
            sy: f32,
        }
        struct DeferredWaypoint<'a> {
            wp: &'a gh_core::multimap::WaypointEntry,
            sx: f32,
            sy: f32,
            is_locked: bool,
            draw_beacon: bool,
            accent: [u8; 4],
        }
        let mut normal_wps: Vec<NormalWaypoint<'_>> = Vec::new();
        let mut deferred_wps: Vec<DeferredWaypoint<'_>> = Vec::new();
        if let Some(mdata) = maps_db.map(scene.map_id) {
            for wp in &mdata.waypoints {
                if !wp.is_primary || wp.label_id <= 0 {
                    continue;
                }
                let (sx, sy) = world_to_radar_px_scaled(
                    wp.x_pos,
                    wp.y_pos,
                    rx,
                    ry,
                    scale_px_per_world,
                    cx,
                    cy,
                );
                if sx < -28.0 || sx > wf + 28.0 || sy < -28.0 || sy > hf + 40.0 {
                    continue;
                }
                let matches_hint = |h: &RadarTargetHint| {
                    h.id == wp.id.to_string()
                        || ((wp.x_pos - h.lng).hypot(wp.y_pos - h.lat) <= 14.0
                            && (h.is_route_stop || h.is_locked))
                };
                let hit_target = scene.target.as_ref().is_some_and(matches_hint);
                let hit_anchor = scene.route_anchor.as_ref().is_some_and(matches_hint);
                if hit_target {
                    target_rendered = true;
                }
                if hit_anchor {
                    anchor_rendered = true;
                }
                if hit_target || hit_anchor {
                    let wp_is_locked =
                        hit_target && scene.target.as_ref().is_some_and(|t| t.is_locked);
                    let wp_is_route_stop =
                        hit_target && scene.target.as_ref().is_some_and(|t| t.is_route_stop);
                    let draw_beacon = hit_anchor || wp_is_locked || wp_is_route_stop;
                    let accent = if wp_is_locked && !hit_anchor && !wp_is_route_stop {
                        LOCKED_TARGET_GOLD
                    } else {
                        scene
                            .target
                            .as_ref()
                            .filter(|_| hit_target)
                            .and_then(|t| t.accent)
                            .or_else(|| scene.route_anchor.as_ref().and_then(|a| a.accent))
                            .unwrap_or(DEFAULT_RADAR_ROUTE_COLOR)
                    };
                    deferred_wps.push(DeferredWaypoint {
                        wp,
                        sx,
                        sy,
                        is_locked: wp_is_locked,
                        draw_beacon,
                        accent,
                    });
                } else {
                    normal_wps.push(NormalWaypoint { wp, sx, sy });
                }
            }
        }

        // Collect visible pins from `/lan_pins` + active Route stops, filtered live by `excluded_ids`.
        let player_fid_str = scene.floor_id.map(|f| f.to_string());
        let target_id = scene.target.as_ref().map(|t| t.id.as_str());
        let target_accent = scene
            .target
            .as_ref()
            .and_then(|t| t.accent)
            .unwrap_or(DEFAULT_RADAR_ROUTE_COLOR);
        let mut visible_pins: Vec<(&RadarPin, f32, f32, bool, bool, bool)> = Vec::new();
        let has_focus = !scene.focus_keys.is_empty();

        for pin in scene.pins.iter() {
            if pin.marked || scene.excluded_ids.contains(&pin.id) {
                continue;
            }
            let (sx, sy) = world_to_radar_px_scaled(
                pin.lng,
                pin.lat,
                rx,
                ry,
                scale_px_per_world,
                cx,
                cy,
            );
            if sx < -26.0 || sx > wf + 26.0 || sy < -26.0 || sy > hf + 42.0 {
                continue;
            }
            let same_floor = is_pin_same_floor(pin, scene.is_underground, player_fid_str.as_deref());
            let is_target = target_id == Some(pin.id.as_str());
            if is_target {
                target_rendered = true;
            }
            let focused = is_target
                || !has_focus
                || gh_core::nav_controller::pin_matches_focus_keys(
                    Some(pin.label_id as i64).filter(|&v| v > 0),
                    &pin.category,
                    &scene.focus_keys,
                );
            visible_pins.push((pin, sx, sy, same_floor, focused, is_target));
        }
        // Back-to-front ordering: unfocused/off-floor first, focused same-floor middle, active target last.
        visible_pins.sort_by_key(|(_, _, _, same_floor, focused, is_target)| {
            (*is_target as u8) * 4 + (*focused as u8) * 2 + (*same_floor as u8)
        });

        // Batch-lookup ui_sprites + all visible waypoint and pin icons under ONE `self.bank.lock()`.
        let mut label_icons: HashMap<i32, Option<Arc<Pixmap>>> = HashMap::new();
        let mut url_icons: HashMap<String, Option<Arc<Pixmap>>> = HashMap::new();
        let mut missed_icons: Vec<IconKey> = Vec::new();
        let ui_sprites = {
            let mut queued_misses: HashSet<IconKey> = HashSet::new();
            let mut b = self.bank.lock().unwrap_or_else(|e| e.into_inner());
            let is_recent_miss = |b: &DecodedAssetBank, k: &IconKey| {
                b.icon_miss_gen
                    .get(k)
                    .is_some_and(|&(g, at)| g == cur_icon_gen && at.elapsed() < ICON_MISS_RETRY_AFTER)
            };
            for lid in normal_wps
                .iter()
                .map(|w| w.wp.label_id)
                .chain(deferred_wps.iter().map(|w| w.wp.label_id))
            {
                if lid > 0 {
                    let lk = IconKey::Label(scene.map_id, lid);
                    let cached = label_icons
                        .entry(lid)
                        .or_insert_with(|| b.icons.get(&lk))
                        .is_some();
                    if !cached && !is_recent_miss(&b, &lk) && queued_misses.insert(lk.clone()) {
                        missed_icons.push(lk);
                    }
                }
            }
            for (pin, _, _, _, _, _) in &visible_pins {
                let label_key = (pin.label_id > 0).then_some(IconKey::Label(scene.map_id, pin.label_id));
                let mut found_label = false;
                if let Some(ref lk) = label_key {
                    let cached = label_icons
                        .entry(pin.label_id)
                        .or_insert_with(|| b.icons.get(lk))
                        .is_some();
                    if cached {
                        found_label = true;
                    } else if !is_recent_miss(&b, lk) && queued_misses.insert(lk.clone()) {
                        missed_icons.push(lk.clone());
                    }
                }
                if !found_label
                    && let Some(url) = pin.icon_url.as_deref().map(str::trim).filter(|u| !u.is_empty())
                {
                    let uk = IconKey::Url(url.to_owned());
                    let cached = url_icons
                        .entry(url.to_owned())
                        .or_insert_with(|| b.icons.get(&uk))
                        .is_some();
                    if !cached {
                        let label_missed = label_key.as_ref().is_none_or(|lk| is_recent_miss(&b, lk));
                        if label_missed && !is_recent_miss(&b, &uk) && queued_misses.insert(uk.clone()) {
                            missed_icons.push(uk);
                        }
                    }
                }
            }
            b.ui_sprites.clone()
        };
        for key in missed_icons {
            self.queue_icon_decode(key, cur_icon_gen);
        }

        // Draw Section 6: normal waypoints, then deferred highlighted target/anchor waypoints.
        for nw in normal_wps {
            let wp = nw.wp;
            let wp_fid = wp.point_group.as_ref().and_then(|pg| pg.floor_id).filter(|&f| f != 0);
            let wp_is_ug = wp.z_level != 0 || matches!(wp.icon_sign, 1 | 3) || wp_fid.is_some();
            // A layerless underground waypoint (cave badge, no floor) has no separate layer to
            // be on, so a surface player sees it at full strength, like `is_pin_same_floor`.
            let wp_same_floor = if !scene.is_underground && (!wp_is_ug || wp_fid.is_none()) {
                true
            } else if scene.is_underground != wp_is_ug {
                false
            } else {
                match (scene.floor_id, wp_fid) {
                    (Some(pf), Some(wfid)) => pf == wfid,
                    _ => true,
                }
            };
            let wp_icon = label_icons.get(&wp.label_id).and_then(|o| o.as_deref());
            let eff_sign = if wp.icon_sign != 0 {
                wp.icon_sign
            } else if wp_is_ug && wp.z_level == 0 {
                1
            } else {
                0
            };
            let wp_fid_str = wp_fid.map(|f| f.to_string());
            let floor_rel = resolve_floor_vertical_rel(
                scene.is_underground,
                scene.floor_id,
                wp_is_ug,
                wp_fid_str.as_deref(),
                floor_meta,
            );
            let opacity = if wp_same_floor { 0.95 } else { 0.40 };
            draw_hoyolab_marker(
                &mut pm,
                nw.sx,
                nw.sy,
                RADAR_WAYPOINT_SCALE * dpi_scale,
                wp_icon,
                &ui_sprites,
                false,
                false,
                eff_sign,
                wp.z_level,
                floor_rel,
                opacity,
                self.clip_mask.as_ref(),
            );
        }
        for dw in deferred_wps {
            let wp = dw.wp;
            let wp_fid = wp.point_group.as_ref().and_then(|pg| pg.floor_id).filter(|&f| f != 0);
            let wp_is_ug = wp.z_level != 0 || matches!(wp.icon_sign, 1 | 3) || wp_fid.is_some();
            let wp_fid_str = wp_fid.map(|f| f.to_string());
            let floor_rel = resolve_floor_vertical_rel(
                scene.is_underground,
                scene.floor_id,
                wp_is_ug,
                wp_fid_str.as_deref(),
                floor_meta,
            );
            let wp_icon = label_icons.get(&wp.label_id).and_then(|o| o.as_deref());
            let eff_sign = if wp.icon_sign != 0 {
                wp.icon_sign
            } else if wp_is_ug && wp.z_level == 0 {
                1
            } else {
                0
            };
            let hi_scale = RADAR_WAYPOINT_SCALE * 1.24 * dpi_scale;
            if dw.draw_beacon {
                draw_target_beacon_ring(
                    &mut pm,
                    dw.sx,
                    dw.sy,
                    16.5 * dpi_scale,
                    dw.accent,
                    dpi_scale,
                    self.clip_mask.as_ref(),
                );
            }
            draw_hoyolab_marker(
                &mut pm,
                dw.sx,
                dw.sy,
                hi_scale,
                wp_icon,
                &ui_sprites,
                true,
                dw.is_locked,
                eff_sign,
                wp.z_level,
                floor_rel,
                1.0,
                self.clip_mask.as_ref(),
            );
        }

        // Draw Section 7: visible pins back-to-front.
        for (pin, sx, sy, same_floor, focused, is_target) in visible_pins {
            let is_user_locked = is_target
                && scene.target.as_ref().is_some_and(|t| t.is_locked);
            let is_route_stop = is_target
                && scene.target.as_ref().is_some_and(|t| t.is_route_stop);
            let icon_pm = if pin.label_id > 0 {
                label_icons.get(&pin.label_id).and_then(|o| o.as_deref())
            } else {
                None
            }
            .or_else(|| {
                pin.icon_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .and_then(|u| url_icons.get(u).and_then(|o| o.as_deref()))
            });
            let eff_sign = if pin.icon_sign != 0 {
                pin.icon_sign
            } else if pin.is_underground && pin.z_level == 0 {
                1
            } else {
                0
            };
            let opacity = if is_target || (same_floor && focused) {
                1.0
            } else if same_floor {
                0.45
            } else if focused {
                0.42
            } else {
                0.26
            };
            let scale = if is_target {
                RADAR_PIN_SCALE * 1.18 * dpi_scale
            } else {
                RADAR_PIN_SCALE * dpi_scale
            };
            if is_route_stop {
                draw_target_beacon_ring(
                    &mut pm,
                    sx,
                    sy,
                    17.5 * dpi_scale,
                    target_accent,
                    dpi_scale,
                    self.clip_mask.as_ref(),
                );
            } else if is_user_locked {
                draw_target_beacon_ring(
                    &mut pm,
                    sx,
                    sy,
                    17.5 * dpi_scale,
                    LOCKED_TARGET_GOLD,
                    dpi_scale,
                    self.clip_mask.as_ref(),
                );
            }
            let floor_rel = resolve_floor_vertical_rel(
                scene.is_underground,
                scene.floor_id,
                pin.is_underground,
                pin.floor_id.as_deref(),
                floor_meta,
            );
            draw_hoyolab_marker(
                &mut pm,
                sx,
                sy,
                scale,
                icon_pm,
                &ui_sprites,
                is_target,
                is_user_locked,
                eff_sign,
                pin.z_level,
                floor_rel,
                opacity,
                self.clip_mask.as_ref(),
            );
        }

        // 7a. Translucent route continuity thread over dense pin clusters while keeping icons readable.
        draw_route_continuity_threads(&mut pm, &cam, &scene.route_legs, self.clip_mask.as_ref());

        // 7b. On-screen glowing beacon for non-pin route targets/anchors (e.g. walking waypoints or custom teleports).
        let draw_hint_beacon = |pm: &mut Pixmap, hint: &RadarTargetHint, radius: f32| {
            let (tx, ty) = world_to_radar_px_scaled(
                hint.lng,
                hint.lat,
                rx,
                ry,
                scale_px_per_world,
                cx,
                cy,
            );
            if tx >= 6.0 && tx <= wf - 6.0 && ty >= 6.0 && ty <= hf - 6.0 {
                let accent = hint.accent.unwrap_or(DEFAULT_RADAR_ROUTE_COLOR);
                draw_target_beacon_ring(
                    pm,
                    tx,
                    ty,
                    radius * dpi_scale,
                    accent,
                    dpi_scale,
                    self.clip_mask.as_ref(),
                );
                if let Some(core) = PathBuilder::from_circle(tx, ty, 3.8 * dpi_scale) {
                    let mut cp = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    cp.set_color_rgba8(255, 255, 255, 245);
                    pm.fill_path(&core, &cp, FillRule::Winding, Transform::identity(), self.clip_mask.as_ref());
                }
            }
        };
        if !anchor_rendered
            && let Some(ref anc) = scene.route_anchor
        {
            draw_hint_beacon(&mut pm, anc, 14.5);
        }
        if !target_rendered
            && let Some(ref tgt) = scene.target
            && tgt.is_route_stop
        {
            draw_hint_beacon(&mut pm, tgt, 15.5);
        }

        // Off-screen locked/active target edge pointer tucked neatly inside card border.
        if let Some(ref tgt) = scene.target {
            let (tx, ty) = world_to_radar_px_scaled(
                tgt.lng,
                tgt.lat,
                rx,
                ry,
                scale_px_per_world,
                cx,
                cy,
            );
            let margin = 16.0;
            if tx < margin || tx > wf - margin || ty < margin || ty > hf - margin {
                draw_offscreen_target_edge_arrow(
                    &mut pm,
                    cx,
                    cy,
                    tx,
                    ty,
                    wf,
                    hf,
                    tgt.is_locked || tgt.is_route_stop,
                    self.clip_mask.as_ref(),
                );
            }
        }

        // 7b. Optional Video Follow-Play Streamer Beacon (breadcrumb trail + rose-magenta tether + dart).
        if let Some(ref st) = scene.streamer
            && st.map_id == scene.map_id
        {
            let (sx, sy) = world_to_radar_px_scaled(
                st.world_x,
                st.world_y,
                rx,
                ry,
                scale_px_per_world,
                cx,
                cy,
            );
            // Draw recent streamer breadcrumb trail so players can see the exact ridge/cave entry.
            if st.trail.len() >= 2 {
                let n = st.trail.len();
                for i in 0..n - 1 {
                    let (ax, ay) = world_to_radar_px_scaled(
                        st.trail[i].0,
                        st.trail[i].1,
                        rx,
                        ry,
                        scale_px_per_world,
                        cx,
                        cy,
                    );
                    let (bx, by) = world_to_radar_px_scaled(
                        st.trail[i + 1].0,
                        st.trail[i + 1].1,
                        rx,
                        ry,
                        scale_px_per_world,
                        cx,
                        cy,
                    );
                    let t_frac = (i + 1) as f32 / (n - 1) as f32;
                    let alpha = (38.0 + 130.0 * t_frac).round().clamp(30.0, 175.0) as u8;
                    let mut seg = PathBuilder::new();
                    seg.move_to(ax, ay);
                    seg.line_to(bx, by);
                    if let Some(path) = seg.finish() {
                        let mut bp = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        bp.set_color_rgba8(244, 114, 182, alpha);
                        let bs = Stroke {
                            width: ((1.4 + 1.4 * t_frac) * dpi_scale).clamp(1.2, 3.2),
                            line_cap: LineCap::Round,
                            ..Stroke::default()
                        };
                        pm.stroke_path(
                            &path,
                            &bp,
                            &bs,
                            Transform::identity(),
                            self.clip_mask.as_ref(),
                        );
                    }
                }
            }
            let margin = 16.0;
            let on_screen = sx >= margin && sx <= wf - margin && sy >= margin && sy <= hf - margin;
            let mut tp = PathBuilder::new();
            tp.move_to(cx, cy);
            tp.line_to(sx.clamp(pad + 6.0, wf - pad - 6.0), sy.clamp(pad + 6.0, hf - pad - 6.0));
            if let Some(tether) = tp.finish() {
                let mut lp = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                lp.set_color_rgba8(244, 114, 182, 135);
                let ls = Stroke {
                    width: (1.5 * dpi_scale).clamp(1.2, 2.5),
                    dash: tiny_skia::StrokeDash::new(vec![5.0 * dpi_scale, 4.0 * dpi_scale], 0.0),
                    ..Stroke::default()
                };
                pm.stroke_path(&tether, &lp, &ls, Transform::identity(), self.clip_mask.as_ref());
            }
            if on_screen {
                if let Some(ring) = PathBuilder::from_circle(sx, sy, 11.5 * dpi_scale) {
                    let mut gp = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    gp.set_color_rgba8(244, 114, 182, 72);
                    pm.fill_path(&ring, &gp, FillRule::Winding, Transform::identity(), self.clip_mask.as_ref());
                }
                let ang = st
                    .heading_deg
                    .map(|deg| (deg as f32).to_radians())
                    .unwrap_or_else(|| (sy - cy).atan2(sx - cx) + std::f32::consts::FRAC_PI_2);
                crate::star_dart::draw_star_dart(
                    &mut pm,
                    sx,
                    sy,
                    9.5 * dpi_scale,
                    ang,
                    crate::star_dart::StarDartStyle::STREAMER,
                    Transform::identity(),
                    self.clip_mask.as_ref(),
                );
            } else {
                let dx = sx - cx;
                let dy = sy - cy;
                let dist = dx.hypot(dy);
                if dist >= 1.0 {
                    let ux = dx / dist;
                    let uy = dy / dist;
                    let half_w = (wf * 0.5 - 15.0).max(12.0);
                    let half_h = (hf * 0.5 - 15.0).max(12.0);
                    let tx_t = if ux.abs() > 1e-4 { half_w / ux.abs() } else { f32::INFINITY };
                    let ty_t = if uy.abs() > 1e-4 { half_h / uy.abs() } else { f32::INFINITY };
                    let t = tx_t.min(ty_t);
                    let ang = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
                    crate::star_dart::draw_star_dart(
                        &mut pm,
                        cx + ux * t,
                        cy + uy * t,
                        8.5 * dpi_scale,
                        ang,
                        crate::star_dart::StarDartStyle::STREAMER,
                        Transform::identity(),
                        self.clip_mask.as_ref(),
                    );
                }
            }
        }

        // 8. Center Player Arrow + Camera FOV Cone (60 Hz, matches Genshin minimap). The Edit Mode
        //    placeholder has no player, so it says why instead.
        if let Some(status) = placeholder_status {
            self.draw_placeholder_status(&mut pm, wf, hf, status, dpi_scale);
        } else {
            draw_player_fov_and_arrow(
                &mut pm,
                cx,
                cy,
                cam_deg,
                body_deg,
                dpi_scale,
                self.clip_mask.as_ref(),
            );
        }

        // 9. Subtle inner edge vignette so map dissolves softly into rounded corners.
        draw_inner_vignette(&mut pm, pad, wf, hf, radius, self.clip_mask.as_ref());

        // 10. Ultra-thin Teyvat Celestial Hairline border + 4 delicate corner accents.
        draw_celestial_frame(&mut pm, pad, wf, hf, radius, dpi_scale, edit_mode);

        // 11. Minimalist contextual micro-badges (`N` pip, underground floor pill, Edit Mode overlay).
        self.draw_micro_badges(&mut pm, w, wf, hf, pad, dpi_scale, scene, zoom, edit_mode);

        self.pixmap = Some(pm);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_micro_badges(
        &mut self,
        pm: &mut Pixmap,
        w: u32,
        wf: f32,
        hf: f32,
        pad: f32,
        dpi_scale: f32,
        scene: &RadarScene,
        zoom: f64,
        edit_mode: bool,
    ) {
        let dpi_q = (dpi_scale * 100.0).round() as u16;
        if self.badge_cache_dpi_q != dpi_q {
            self.n_badge_cache = None;
            self.floor_pill_cache = None;
            self.badge_cache_dpi_q = dpi_q;
        }

        // `N` compass micro-pill at top-center (North-Up orientation cue; dark pill keeps >=10:1 over snow).
        let w_is_odd = (w & 1) == 1;
        let cache_hit = self
            .n_badge_cache
            .as_ref()
            .is_some_and(|(odd, _)| *odd == w_is_odd);
        if !cache_hit {
            let n_font_px = (11.0 * dpi_scale).max(11.0);
            let n_pill_w = (20.0 * dpi_scale).round();
            let n_pill_h = (17.0 * dpi_scale).round();
            let n_pad = 2.0f32;
            let cw = (n_pill_w + n_pad * 2.0).ceil() as u32;
            let ch = (n_pill_h + n_pad * 2.0).ceil() as u32;
            if let Some(mut n_pm) = Pixmap::new(cw, ch) {
                if let Some(bg) =
                    build_rounded_rect_path(n_pad, n_pad, n_pill_w, n_pill_h, 5.0 * dpi_scale)
                {
                    let mut p = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    p.set_color_rgba8(20, 24, 34, 210);
                    n_pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                    let mut rim = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    rim.set_color_rgba8(211, 188, 142, 165);
                    let st = Stroke {
                        width: (1.0 * dpi_scale).max(1.0),
                        ..Stroke::default()
                    };
                    n_pm.stroke_path(&bg, &rim, &st, Transform::identity(), None);
                }
                let n_style = TextStyle::new(n_font_px, FontWeightRole::Bold, [242, 236, 224, 245])
                    .with_line_height((13.0 * dpi_scale).max(13.0));
                let nm = self.fonts.measure_text("N", n_style, None, Wrap::None, Ellipsize::None);
                let text_y = n_pad + (n_pill_h - nm.visual_height.max(n_font_px * 0.72)) * 0.5
                    - nm.visual_top_offset;
                let bx = if w_is_odd { n_pad + 0.5 } else { n_pad };
                let _ = self.fonts.draw_text(
                    &mut n_pm.as_mut(),
                    "N",
                    bx,
                    text_y,
                    Some(n_pill_w),
                    TextAlign::Center,
                    Wrap::None,
                    Ellipsize::None,
                    n_style,
                    TextEffect::None,
                );
                self.n_badge_cache = Some((w_is_odd, n_pm));
            }
        }
        if let Some((_, ref n_pm)) = self.n_badge_cache {
            let paint = PixmapPaint::default();
            pm.draw_pixmap(
                (w as i32) / 2 - (n_pm.width() as i32) / 2,
                pad.round() as i32 + (3.0 * dpi_scale).round() as i32,
                n_pm.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        }

        // Underground floor pill (top-left) ONLY when underground (cached per `floor_short` & DPI).
        if scene.is_underground && !scene.floor_short.is_empty() {
            let pill_hit = self
                .floor_pill_cache
                .as_ref()
                .is_some_and(|(txt, _)| txt == &scene.floor_short);
            if !pill_hit {
                let fl_px = (11.0 * dpi_scale).max(11.0);
                let fl_style = TextStyle::new(fl_px, FontWeightRole::Bold, [211, 188, 142, 245])
                    .with_line_height((14.0 * dpi_scale).max(14.0));
                let measured = self.fonts.measure_text(
                    &scene.floor_short,
                    fl_style,
                    None,
                    Wrap::None,
                    Ellipsize::None,
                );
                let pill_w = (measured.width + 14.0 * dpi_scale)
                    .clamp(30.0 * dpi_scale, 118.0 * dpi_scale);
                let pill_h = (19.0 * dpi_scale).round();
                let p_pad = 2.0f32;
                let cw = (pill_w.ceil() as u32) + 4;
                let ch = (pill_h.ceil() as u32) + 4;
                if let Some(mut pill_pm) = Pixmap::new(cw, ch) {
                    if let Some(bg) =
                        build_rounded_rect_path(p_pad, p_pad, pill_w, pill_h, 6.0 * dpi_scale)
                    {
                        let mut p = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        p.set_color_rgba8(14, 18, 28, 205);
                        pill_pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                        let mut rim = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        rim.set_color_rgba8(211, 188, 142, 155);
                        let st = Stroke {
                            width: (1.0 * dpi_scale).max(1.0),
                            ..Stroke::default()
                        };
                        pill_pm.stroke_path(
                            &bg,
                            &rim,
                            &st,
                            Transform::identity(),
                            None,
                        );
                    }
                    let fl_line = self.fonts.truncate_line(
                        &scene.floor_short,
                        fl_style,
                        (pill_w - 8.0 * dpi_scale).max(12.0),
                    );
                    let lm = self.fonts.measure_text(
                        &fl_line,
                        fl_style,
                        None,
                        Wrap::None,
                        Ellipsize::None,
                    );
                    let ty = p_pad + (pill_h - lm.visual_height.max(fl_px * 0.72)) * 0.5
                        - lm.visual_top_offset;
                    let _ = self.fonts.draw_text(
                        &mut pill_pm.as_mut(),
                        &fl_line,
                        p_pad,
                        ty,
                        Some(pill_w),
                        TextAlign::Center,
                        Wrap::None,
                        Ellipsize::None,
                        fl_style,
                        TextEffect::None,
                    );
                    self.floor_pill_cache = Some((scene.floor_short.clone(), pill_pm));
                }
            }
            if let Some((_, ref pill_pm)) = self.floor_pill_cache {
                let px = pad + 8.0 * dpi_scale;
                let py = pad + 6.0 * dpi_scale;
                let paint = PixmapPaint::default();
                pm.draw_pixmap(
                    (px - 2.0).round() as i32,
                    (py - 2.0).round() as i32,
                    pill_pm.as_ref(),
                    &paint,
                    Transform::identity(),
                    None,
                );
            }
        }

        // Video Follow-Play status micro-pill (top-right) when Follow-Play has an active streamer.
        if !edit_mode
            && let Some(ref st) = scene.streamer
        {
            let base_txt = if st.cooldown_s > 0 {
                format!("⏳ {}s", st.cooldown_s)
            } else if st.paused {
                match st.distance_m {
                    Some(d) => format!("⏸ {}m", d.round() as i32),
                    None => "⏸".to_owned(),
                }
            } else {
                match st.distance_m {
                    Some(d) => format!("▶ {}m", d.round() as i32),
                    None => "▶".to_owned(),
                }
            };
            let badge_txt = if let Some(ref tp) = st.nearest_tp_label
                && !tp.is_empty()
            {
                format!("{base_txt} ↗ {tp}")
            } else if st.is_underground {
                format!("{base_txt} · UG")
            } else {
                base_txt
            };
            let accent = if st.cooldown_s > 0 {
                [245, 217, 155, 245]
            } else if st.paused {
                [251, 191, 36, 250]
            } else {
                [244, 114, 182, 250]
            };
            let vf_px = (10.5 * dpi_scale).max(10.5);
            let vf_style = TextStyle::new(vf_px, FontWeightRole::Bold, accent)
                .with_line_height((13.0 * dpi_scale).max(13.0));
            let max_pill_w = ((wf - pad * 2.0 - 16.0 * dpi_scale) * 0.62)
                .clamp(68.0 * dpi_scale, 184.0 * dpi_scale);
            let vm = self
                .fonts
                .measure_text(&badge_txt, vf_style, None, Wrap::None, Ellipsize::None);
            let pill_w = (vm.width + 12.0 * dpi_scale).clamp(32.0 * dpi_scale, max_pill_w);
            let pill_h = (18.0 * dpi_scale).round();
            let px = (wf - pad - 8.0 * dpi_scale - pill_w).max(pad + 8.0 * dpi_scale);
            let py = pad + 6.0 * dpi_scale;
            if let Some(bg) = build_rounded_rect_path(px, py, pill_w, pill_h, 6.0 * dpi_scale) {
                let mut p = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                p.set_color_rgba8(14, 18, 28, 210);
                pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                let mut rim = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                rim.set_color_rgba8(accent[0], accent[1], accent[2], 175);
                let st_rim = Stroke {
                    width: (1.0 * dpi_scale).max(1.0),
                    ..Stroke::default()
                };
                pm.stroke_path(&bg, &rim, &st_rim, Transform::identity(), None);
            }
            let ty = py + (pill_h - vm.visual_height.max(vf_px * 0.72)) * 0.5 - vm.visual_top_offset;
            let _ = self.fonts.draw_text(
                &mut pm.as_mut(),
                &badge_txt,
                px,
                ty,
                Some(pill_w),
                TextAlign::Center,
                Wrap::None,
                Ellipsize::None,
                vf_style,
                TextEffect::None,
            );
        }

        // Edit Mode size/zoom badge + 1-line hint.
        if edit_mode {
            let zoom_mult = 2f64.powf(zoom - DEFAULT_RADAR_ZOOM);
            let dim_text = format!(
                "{} × {}  ·  {:.2}×",
                wf.round() as i32,
                hf.round() as i32,
                zoom_mult
            );
            let pill_w = (156.0 * dpi_scale).min(wf - 20.0 * dpi_scale);
            let pill_h = (22.0 * dpi_scale).round();
            let px = (wf - pill_w) * 0.5;
            let py = pad + (24.0 * dpi_scale).round();
            if let Some(bg) = build_rounded_rect_path(px, py, pill_w, pill_h, 7.0 * dpi_scale) {
                let mut p = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                p.set_color_rgba8(14, 18, 28, 220);
                pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
            }
            let dim_px = (11.5 * dpi_scale).max(11.5);
            let dim_style = TextStyle::new(dim_px, FontWeightRole::Bold, [242, 236, 224, 245])
                .with_line_height((15.0 * dpi_scale).max(15.0));
            let dim_line = self
                .fonts
                .truncate_line(&dim_text, dim_style, (pill_w - 8.0 * dpi_scale).max(20.0));
            let dm = self
                .fonts
                .measure_text(&dim_line, dim_style, None, Wrap::None, Ellipsize::None);
            let dim_y = py + (pill_h - dm.visual_height.max(dim_px * 0.72)) * 0.5
                - dm.visual_top_offset;
            let _ = self.fonts.draw_text(
                &mut pm.as_mut(),
                &dim_line,
                px,
                dim_y,
                Some(pill_w),
                TextAlign::Center,
                Wrap::None,
                Ellipsize::None,
                dim_style,
                TextEffect::None,
            );

            if !scene.edit_hint.is_empty() && hf >= 140.0 * dpi_scale {
                let side = 8.0 * dpi_scale;
                let hint_w = (wf - side * 2.0).max(40.0);
                let hint_h = (21.0 * dpi_scale).round();
                let hy = hf - hint_h - (7.0 * dpi_scale).round();
                if let Some(bg) =
                    build_rounded_rect_path(side, hy, hint_w, hint_h, 6.0 * dpi_scale)
                {
                    let mut p = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    p.set_color_rgba8(14, 18, 28, 215);
                    pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                }
                let hint_px = (11.0 * dpi_scale).max(11.0);
                let hint_style =
                    TextStyle::new(hint_px, FontWeightRole::Regular, [236, 229, 216, 240])
                        .with_line_height((14.0 * dpi_scale).max(14.0));
                let hint_line = self.fonts.truncate_line(
                    &scene.edit_hint,
                    hint_style,
                    (hint_w - 10.0 * dpi_scale).max(24.0),
                );
                let hm = self.fonts.measure_text(
                    &hint_line,
                    hint_style,
                    None,
                    Wrap::None,
                    Ellipsize::None,
                );
                let hint_y = hy + (hint_h - hm.visual_height.max(hint_px * 0.72)) * 0.5
                    - hm.visual_top_offset;
                let _ = self.fonts.draw_text(
                    &mut pm.as_mut(),
                    &hint_line,
                    side + 5.0 * dpi_scale,
                    hint_y,
                    Some((hint_w - 10.0 * dpi_scale).max(20.0)),
                    TextAlign::Center,
                    Wrap::None,
                    Ellipsize::None,
                    hint_style,
                    TextEffect::None,
                );
            }
        }
    }

    fn draw_placeholder_status(
        &mut self,
        pm: &mut Pixmap,
        wf: f32,
        hf: f32,
        status: &str,
        dpi_scale: f32,
    ) {
        let s = dpi_scale.clamp(0.75, 2.0);
        let style = TextStyle::new((13.0 * s).max(11.0), FontWeightRole::Bold, [242, 236, 224, 236])
            .with_line_height((17.0 * s).max(14.0));
        let fx = TextEffect::Shadow {
            offset_x: 1,
            offset_y: 1,
            color: [6, 9, 16, 210],
        };
        let max_w = (wf - 32.0 * s).max(40.0);
        let _ = self.fonts.draw_text(
            &mut pm.as_mut(),
            status,
            (wf - max_w) * 0.5,
            hf * 0.5 - 9.0 * s,
            Some(max_w),
            TextAlign::Center,
            Wrap::Word,
            Ellipsize::None,
            style,
            fx,
        );
    }

    fn persist_layout(&self, rect: Option<RectI32>) {
        let (rel, zoom, opacity) = {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(w_rect), Some(anchor)) = (
                rect,
                layout_anchor_rect(g.scene.as_deref(), g.edit_placeholder.as_ref()),
            ) && let Some(new_rel) = radar_rect_to_relative(w_rect, anchor)
            {
                g.rel_rect = Some(new_rel);
            }
            (g.rel_rect, g.zoom, g.opacity)
        };
        if let Some(ref cb) = self.on_layout_saved {
            let cb = Arc::clone(cb);
            // Dispatch off UI thread so config_io_lock / config.write() cannot block WM_EXITSIZEMOVE
            // or deadlock with config_watcher / shutdown_radar joining the UI thread.
            let _ = thread::Builder::new()
                .name("GH_RadarLayoutCb".to_owned())
                .spawn(move || cb(rel, zoom, opacity));
        }
    }
    fn handle_coalesced_paint(
        &mut self,
        ctx: &mut LayeredWindowCtx<'_>,
        is_asset_msg: bool,
        wparam: usize,
    ) {
        match self.update_coalescer.begin_paint() {
            CoalesceAction::DeferMs(ms) => {
                ctx.set_timer(TIMER_ID_COALESCE_FLUSH, ms);
            }
            CoalesceAction::Paint => {
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                let had_update = self.update_dirty.swap(false, Ordering::AcqRel);
                let raw_asset = self.asset_dirty_gen_plus1.swap(0, Ordering::AcqRel);
                let cur_gen = self.active_generation.load(Ordering::Acquire);
                let fresh_asset = if raw_asset > 0 {
                    (raw_asset - 1) >= cur_gen
                } else if is_asset_msg {
                    (wparam as u64) >= cur_gen
                } else {
                    false
                };
                if is_asset_msg && !had_update && !fresh_asset {
                    return;
                }
                self.step_and_render(ctx, fresh_asset);
            }
        }
    }
}

impl LayeredHandler for RadarUiState {
    fn on_app_message(
        &mut self,
        ctx: &mut LayeredWindowCtx<'_>,
        msg: u32,
        wparam: usize,
        _lparam: isize,
    ) -> Option<isize> {
        match msg {
            WM_APP_RADAR_UPDATE => {
                self.handle_coalesced_paint(ctx, false, wparam);
                Some(0)
            }
            WM_APP_RADAR_ASSET_READY => {
                self.handle_coalesced_paint(ctx, true, wparam);
                Some(0)
            }
            WM_APP_RADAR_HIDE => {
                // The tracker asks to hide on every tick without a position (menus, pause, map
                // open). Edit Mode keeps the Radar up through that, like the Mini-HUD.
                let editing = self.shared.lock().unwrap_or_else(|e| e.into_inner()).edit_mode;
                if !editing {
                    self.hide_clean(ctx);
                }
                Some(0)
            }
            WM_APP_RADAR_EDIT => {
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.update_coalescer.consume_immediate();
                let want = self.shared.lock().unwrap_or_else(|e| e.into_inner()).edit_mode;
                // If edit mode is being turned off while a drag/resize is in flight, end the
                // drag now (clearing host drag state and persisting the final rect) instead of
                // leaving a stale drag behind on Windows.
                if !want
                    && let Some(rect) = ctx.end_direct_drag()
                {
                    if self.pending_persist {
                        ctx.kill_timer(TIMER_ID_RADAR_PERSIST);
                        self.pending_persist = false;
                    }
                    if rect.width > 0 && rect.height > 0 {
                        self.persist_layout(Some(rect));
                    }
                }
                if !want {
                    self.live_interaction_rect = None;
                }
                ctx.set_edit_mode(want);
                self.step_and_render(ctx, true);
                Some(0)
            }
            _ => None,
        }
    }

    fn on_timer(&mut self, ctx: &mut LayeredWindowCtx<'_>, timer_id: usize) {
        if timer_id == TIMER_ID_COALESCE_FLUSH {
            ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
            self.handle_coalesced_paint(ctx, false, 0);
        } else if timer_id == TIMER_ID_RADAR_ANIM {
            self.step_and_render(ctx, false);
        } else if timer_id == TIMER_ID_RADAR_LEASE {
            let (edit_mode, edit_expired, expired) = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.edit_mode,
                    radar_edit_timed_out(g.edit_mode, g.edit_started.elapsed()),
                    g.lease_expires_at
                        .is_none_or(|dl| Instant::now() > dl),
                )
            };
            if edit_expired {
                // Ends Edit Mode and shows the live scene or hides.
                self.step_and_render(ctx, true);
            } else if !edit_mode && expired {
                self.hide_clean(ctx);
            }
        } else if timer_id == TIMER_ID_RADAR_PERSIST {
            self.flush_pending_persist(ctx);
        }
    }

    fn on_moving(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        self.live_interaction_rect = Some(window_rect);
        self.last_presented_rect = Some(window_rect);
        let _ = ctx.present_position(window_rect.x, window_rect.y, self.last_effective_alpha);
    }

    fn on_sizing(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        self.live_interaction_rect = Some(window_rect);
        self.step_and_render(ctx, true);
    }

    fn on_drag_end(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        self.live_interaction_rect = None;
        if self.pending_persist {
            ctx.kill_timer(TIMER_ID_RADAR_PERSIST);
            self.pending_persist = false;
        }
        if window_rect.width > 0 && window_rect.height > 0 {
            self.persist_layout(Some(window_rect));
        }
        self.step_and_render(ctx, true);
    }

    fn on_wheel(&mut self, ctx: &mut LayeredWindowCtx<'_>, delta: i16, ctrl_held: bool) {
        if delta == 0 {
            return;
        }
        let step_sign = if delta > 0 { 1.0 } else { -1.0 };
        {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl_held {
                g.opacity = ((g.opacity + step_sign * 0.04)
                    .clamp(RADAR_OPACITY_MIN, RADAR_OPACITY_MAX)
                    * 100.0)
                    .round()
                    / 100.0;
            } else {
                let raw_notches = (delta as f64 / 120.0).clamp(-3.0, 3.0);
                let notches = if raw_notches.abs() < 0.25 {
                    step_sign * 0.25
                } else {
                    raw_notches
                };
                g.zoom = ((g.zoom + notches * RADAR_ZOOM_WHEEL_STEP)
                    .clamp(RADAR_ZOOM_MIN, RADAR_ZOOM_MAX)
                    * 100.0)
                    .round()
                    / 100.0;
            }
        }
        self.schedule_persist_layout(ctx);
        self.step_and_render(ctx, true);
    }

    fn on_destroy(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
        self.ensure_anim_timer(ctx, false);
        self.ensure_lease_timer(ctx, false);
        self.flush_pending_persist(ctx);
        self.pixmap = None;
        self.clip_mask = None;
        self.clip_mask_size = (0, 0);
        self.fallback_mask = None;
        self.fallback_mask_size = (0, 0);
        self.cached_map_meta = None;
        self.n_badge_cache = None;
        self.floor_pill_cache = None;
        self.last_presented_rect = None;
        self.last_presented_alpha = None;
        self.last_rendered_sig = None;
        self.bank.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

// ---------------------------------------------------------------------------
// Public Controller Handle (Created ONLY when Radar is ON, Dropped when OFF!)
// ---------------------------------------------------------------------------

pub struct RadarMapController {
    host: Arc<LayeredWindowHost>,
    shared: Arc<Mutex<RadarShared>>,
    bank: Arc<Mutex<DecodedAssetBank>>,
    assets: Arc<dyn RadarAssetSource>,
    update_coalescer: Arc<UiCoalescer>,
    update_dirty: Arc<AtomicBool>,
    asset_dirty_gen_plus1: Arc<AtomicU64>,
    active_generation: Arc<AtomicU64>,
    active_map_id: Arc<AtomicI32>,
    decode_tx: Mutex<Option<mpsc::SyncSender<DecodeReq>>>,
    decode_thread: Mutex<Option<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl RadarMapController {
    pub fn new(
        assets: Arc<dyn RadarAssetSource>,
        rel_rect: Option<[f64; 4]>,
        zoom: f64,
        opacity: f64,
        capture_visible: bool,
        on_layout_saved: Option<RadarLayoutCallback>,
    ) -> Self {
        Self::new_with_offset(
            assets,
            rel_rect,
            zoom,
            opacity,
            capture_visible,
            on_layout_saved,
            (0, 0),
        )
    }

    pub fn new_with_offset(
        assets: Arc<dyn RadarAssetSource>,
        rel_rect: Option<[f64; 4]>,
        zoom: f64,
        opacity: f64,
        capture_visible: bool,
        on_layout_saved: Option<RadarLayoutCallback>,
        screen_offset: (i32, i32),
    ) -> Self {
        let host = Arc::new(LayeredWindowHost::new(radar_window_config(screen_offset)));
        let shared = Arc::new(Mutex::new(RadarShared::new(
            rel_rect,
            zoom,
            opacity,
            capture_visible,
            assets.as_ref(),
        )));
        let bank = Arc::new(Mutex::new(DecodedAssetBank::with_limits(
            MAX_TILE_LRU,
            MAX_TILE_CACHE_BYTES,
            MAX_ICON_LRU,
            MAX_ICON_CACHE_BYTES,
            MAX_UG_LRU,
            MAX_UG_CACHE_BYTES,
        )));
        let update_coalescer = Arc::new(UiCoalescer::new(Duration::from_millis(
            RADAR_ANIM_TICK_MS as u64,
        )));
        let update_dirty = Arc::new(AtomicBool::new(false));
        let asset_dirty_gen_plus1 = Arc::new(AtomicU64::new(0));
        let active_generation = Arc::new(AtomicU64::new(0));
        let active_map_id = Arc::new(AtomicI32::new(0));
        let (decode_tx, decode_rx) = mpsc::sync_channel::<DecodeReq>(96);

        let assets_dec = Arc::clone(&assets);
        let bank_dec = Arc::clone(&bank);
        let host_dec = Arc::clone(&host);
        let coalescer_dec = Arc::clone(&update_coalescer);
        let asset_dirty_dec = Arc::clone(&asset_dirty_gen_plus1);
        let active_gen_dec = Arc::clone(&active_generation);
        let active_map_dec = Arc::clone(&active_map_id);
        let decode_handle = thread::Builder::new()
            .name("GH_RadarDecode".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                let is_stale = |req_view_gen: u64, req_map: Option<i32>| -> bool {
                    let cur_gen = active_gen_dec.load(Ordering::Acquire);
                    if req_view_gen < cur_gen {
                        return true;
                    }
                    if let Some(mid) = req_map {
                        let cur_map = active_map_dec.load(Ordering::Acquire);
                        if cur_map != 0 && mid != cur_map {
                            return true;
                        }
                    }
                    false
                };
                let notify_asset_ready = |req_view_gen: u64| {
                    asset_dirty_dec.fetch_max(req_view_gen.saturating_add(1), Ordering::AcqRel);
                    let _ = coalescer_dec.request(|| {
                        host_dec.post_message(WM_APP_RADAR_ASSET_READY, req_view_gen as usize, 0)
                    });
                };
                for req in decode_rx {
                    match req {
                        DecodeReq::Shutdown => break,
                        DecodeReq::Tile(mid, z, tx, ty, view_gen) => {
                            if is_stale(view_gen, Some(mid)) {
                                bank_dec
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .pending_tiles
                                    .remove(&(mid, z, tx, ty));
                                continue;
                            }
                            let decoded = assets_dec
                                .get_color_tile_bytes(mid, z, tx, ty)
                                .and_then(|b| decode_image_bytes_to_pixmap(&b));
                            let mut b = bank_dec.lock().unwrap_or_else(|e| e.into_inner());
                            b.pending_tiles.remove(&(mid, z, tx, ty));
                            if !is_stale(view_gen, Some(mid))
                                && let Some(pm) = decoded
                            {
                                b.insert_tile((mid, z, tx, ty), pm);
                                drop(b);
                                notify_asset_ready(view_gen);
                            }
                        }
                        DecodeReq::Icon(key, req_gen, view_gen) => {
                            let req_map = match &key {
                                IconKey::Label(mid, _) => Some(*mid),
                                IconKey::Url(_) => None,
                            };
                            if is_stale(view_gen, req_map) {
                                bank_dec
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .pending_icons
                                    .remove(&key);
                                continue;
                            }
                            let raw_bytes = match &key {
                                IconKey::Label(mid, lid) => {
                                    assets_dec.get_icon_bytes_or_request(*mid, *lid)
                                }
                                IconKey::Url(url) => assets_dec.get_icon_url_bytes_or_request(url),
                            };
                            let decoded = raw_bytes
                                .and_then(|b| decode_circular_category_icon(&b));
                            let mut b = bank_dec.lock().unwrap_or_else(|e| e.into_inner());
                            b.pending_icons.remove(&key);
                            if !is_stale(view_gen, req_map) {
                                if let Some(pm) = decoded {
                                    b.icon_miss_gen.remove(&key);
                                    b.insert_icon(key, pm);
                                    drop(b);
                                    notify_asset_ready(view_gen);
                                } else {
                                    b.record_icon_miss(key, req_gen);
                                }
                            }
                        }
                        DecodeReq::UiSprite(kind, req_gen, view_gen) => {
                            let decoded = assets_dec
                                .get_marker_ui_asset_or_request(kind.key())
                                .and_then(|b| decode_image_bytes_to_pixmap(&b));
                            let mut b = bank_dec.lock().unwrap_or_else(|e| e.into_inner());
                            b.pending_ui.remove(&kind);
                            if let Some(pm) = decoded {
                                b.ui_miss_gen.remove(&kind);
                                b.ui_sprites.insert(kind, pm);
                                drop(b);
                                if !is_stale(view_gen, None) {
                                    notify_asset_ready(view_gen);
                                }
                            } else {
                                b.ui_miss_gen.insert(kind, req_gen);
                            }
                        }
                        DecodeReq::Ug(mid, gid, fid, view_gen) => {
                            if is_stale(view_gen, Some(mid)) {
                                bank_dec
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .pending_ug
                                    .remove(&(mid, gid, fid));
                                continue;
                            }
                            let decoded = assets_dec
                                .get_ug_overlay_bytes(mid, gid, fid)
                                .and_then(|b| decode_image_bytes_to_pixmap(&b));
                            let mut b = bank_dec.lock().unwrap_or_else(|e| e.into_inner());
                            b.pending_ug.remove(&(mid, gid, fid));
                            if !is_stale(view_gen, Some(mid))
                                && let Some(pm) = decoded
                            {
                                b.insert_ug((mid, gid, fid), pm);
                                drop(b);
                                notify_asset_ready(view_gen);
                            }
                        }
                    }
                }
            })
            .ok();

        let ui_state = RadarUiState {
            shared: Arc::clone(&shared),
            assets: Arc::clone(&assets),
            bank: Arc::clone(&bank),
            decode_tx: decode_tx.clone(),
            update_coalescer: Arc::clone(&update_coalescer),
            update_dirty: Arc::clone(&update_dirty),
            asset_dirty_gen_plus1: Arc::clone(&asset_dirty_gen_plus1),
            active_generation: Arc::clone(&active_generation),
            active_map_id: Arc::clone(&active_map_id),
            on_layout_saved,
            fonts: HudFonts::new(),
            pixmap: None,
            clip_mask: None,
            clip_mask_size: (0, 0),
            fallback_mask: None,
            fallback_mask_size: (0, 0),
            cached_map_meta: None,
            n_badge_cache: None,
            floor_pill_cache: None,
            badge_cache_dpi_q: 0,
            smooth_wx: None,
            smooth_wy: None,
            smooth_vx: 0.0,
            smooth_vy: 0.0,
            smooth_body_deg: None,
            smooth_cam_deg: None,
            last_map_id: None,
            last_anim_ts: None,
            anim_timer_active: false,
            anim_tick_ms: 0,
            ewma_render_ms: 0.0,
            lease_timer_active: false,
            pending_persist: false,
            last_presented_rect: None,
            last_presented_alpha: None,
            last_rendered_sig: None,
            last_forced_wda_exclude: None,
            last_effective_alpha: 240,
            live_interaction_rect: None,
            last_prefetch_ts: None,
            sync_decode: false,
            sync_decoded_any: AtomicBool::new(false),
        };
        let _ = host.ensure_started(move || ui_state);

        Self {
            host,
            shared,
            bank,
            assets,
            update_coalescer,
            update_dirty,
            asset_dirty_gen_plus1,
            active_generation,
            active_map_id,
            decode_tx: Mutex::new(Some(decode_tx)),
            decode_thread: Mutex::new(decode_handle),
            closed: AtomicBool::new(false),
        }
    }

    /// A Radar that keeps the scenes and layout it is given but opens no window and starts no
    /// thread. Draw it with [`Self::render_offscreen`], for example into replayed video frames.
    pub fn new_headless(
        assets: Arc<dyn RadarAssetSource>,
        rel_rect: Option<[f64; 4]>,
        zoom: f64,
        opacity: f64,
    ) -> Self {
        let shared = RadarShared::new(rel_rect, zoom, opacity, false, assets.as_ref());
        Self {
            host: Arc::new(LayeredWindowHost::new(radar_window_config((0, 0)))),
            shared: Arc::new(Mutex::new(shared)),
            bank: Arc::new(Mutex::new(DecodedAssetBank::with_limits(
                MAX_TILE_LRU,
                MAX_TILE_CACHE_BYTES,
                MAX_ICON_LRU,
                MAX_ICON_CACHE_BYTES,
                MAX_UG_LRU,
                MAX_UG_CACHE_BYTES,
            ))),
            assets,
            update_coalescer: Arc::new(UiCoalescer::new(Duration::from_millis(
                RADAR_ANIM_TICK_MS as u64,
            ))),
            update_dirty: Arc::new(AtomicBool::new(false)),
            asset_dirty_gen_plus1: Arc::new(AtomicU64::new(0)),
            active_generation: Arc::new(AtomicU64::new(0)),
            active_map_id: Arc::new(AtomicI32::new(0)),
            decode_tx: Mutex::new(None),
            decode_thread: Mutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    fn request_update(&self) {
        if self.host.is_thread_running() {
            self.update_dirty.store(true, Ordering::Release);
            let _ = self
                .update_coalescer
                .request(|| self.host.post_message(WM_APP_RADAR_UPDATE, 0, 0));
        }
    }

    /// Monotonically advances the active radar generation so older-generation scenes and
    /// in-flight asset decodes are rejected before painting.
    pub fn bump_generation(&self) -> u64 {
        self.active_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    pub fn active_generation(&self) -> u64 {
        self.active_generation.load(Ordering::Acquire)
    }

    pub fn active_map_id(&self) -> i32 {
        self.active_map_id.load(Ordering::Acquire)
    }

    pub fn set_hover_fade_enabled(&self, enabled: bool) -> bool {
        self.host.set_hover_fade_enabled(enabled)
    }

    pub fn set_combat_faded(&self, faded: bool) -> bool {
        self.host.set_combat_faded(faded)
    }

    pub fn is_combat_faded(&self) -> bool {
        self.host.combat_faded()
    }

    /// A renderer that draws this Radar without its window, for [`Self::render_offscreen`].
    pub fn offscreen(&self) -> RadarOffscreen {
        RadarOffscreen {
            renderer: HeadlessRadarRenderer::new(Arc::clone(&self.assets)),
            seen_scene_seq: 0,
            scene_fresh_at_s: None,
            last_now_s: None,
        }
    }

    /// Draws what this Radar shows now as an image, timed by `now_s` (seconds on the caller's
    /// clock) instead of the window's timers: the same scene lease, motion smoothing, layout and
    /// opacity as the window, with the cursor away from it. The frame sits at the Radar's place
    /// in the scene's game window, which also bounds it. `None` while the window would be hidden.
    pub fn render_offscreen(
        &self,
        off: &mut RadarOffscreen,
        now_s: f64,
    ) -> Option<HudOffscreenFrame> {
        let (frame, edit_mode, rel_rect, zoom, opacity) = {
            let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if g.scene_seq != off.seen_scene_seq {
                off.seen_scene_seq = g.scene_seq;
                off.scene_fresh_at_s = Some(now_s);
            }
            let scene_fresh = g.last_scene_at.is_some()
                && off
                    .scene_fresh_at_s
                    .is_some_and(|t0| now_s - t0 <= RADAR_LEASE_MS as f64 / 1000.0);
            (
                choose_radar_frame_arc(
                    g.scene.as_ref(),
                    scene_fresh,
                    g.edit_mode,
                    g.edit_placeholder.as_ref(),
                ),
                g.edit_mode,
                g.rel_rect,
                g.zoom,
                g.opacity,
            )
        };
        let (scene, status) = match frame {
            RadarFrame::Hide => return None,
            RadarFrame::Live(scene) => (scene, None),
            RadarFrame::Placeholder(scene, status) => (scene, Some(status)),
        };

        let game = scene.game_rect;
        let bounds = (game.x, game.y, game.x + game.width, game.y + game.height);
        let rect = resolve_radar_rect(game, rel_rect, Some(bounds));
        let dt = off
            .last_now_s
            .map(|prev| (now_s - prev).clamp(0.001, 0.1))
            .unwrap_or(1.0 / 60.0);
        off.last_now_s = Some(now_s);
        let pose = off
            .renderer
            .ui
            .step_motion(&scene, 2f64.powf(zoom).max(0.1), dt);

        let (w, h) = (rect.width.max(32) as u32, rect.height.max(32) as u32);
        let pm =
            off.renderer
                .render_pose(&scene, w, h, zoom, edit_mode, pose, status.as_deref())?;
        let alpha = (opacity * 255.0).round().clamp(30.0, 255.0) as u8;
        Some(HudOffscreenFrame {
            x: rect.x,
            y: rect.y,
            width: w,
            height: h,
            rgba: pm.data().to_vec(),
            alpha,
            flash: None,
            flash_id: None,
        })
    }

    pub fn update(&self, mut scene: RadarScene) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let mut clear_bank = false;
        let accepted = {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let cur_gen = self.active_generation.load(Ordering::Acquire);
            if cur_gen > 0 && scene.view_generation > 0 && scene.view_generation < cur_gen {
                false
            } else {
                let prev_map = self.active_map_id.load(Ordering::Acquire);
                let map_changed = prev_map != 0
                    && scene.map_id != 0
                    && scene.map_id != PLACEHOLDER_MAP_ID
                    && prev_map != scene.map_id;
                if map_changed {
                    let next_gen = cur_gen.saturating_add(1).max(scene.view_generation);
                    self.active_generation.store(next_gen, Ordering::Release);
                    // Stamp the accepted cross-map scene with the newly bumped generation so
                    // UI-thread rendering does not self-reject the first frame after teleport.
                    scene.view_generation = next_gen;
                    clear_bank = true;
                } else if scene.view_generation > cur_gen {
                    self.active_generation
                        .store(scene.view_generation, Ordering::Release);
                }
                if scene.map_id != 0 && scene.map_id != PLACEHOLDER_MAP_ID {
                    self.active_map_id.store(scene.map_id, Ordering::Release);
                }
                g.capture_visible = scene.capture_visible;
                g.scene = Some(Arc::new(scene));
                let now = Instant::now();
                g.last_scene_at = Some(now);
                g.lease_expires_at = Some(now + Duration::from_millis(RADAR_LEASE_MS));
                g.scene_seq = g.scene_seq.wrapping_add(1);
                true
            }
        };
        if !accepted {
            return;
        }
        if clear_bank {
            self.asset_dirty_gen_plus1.store(0, Ordering::Release);
            self.bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_map_assets();
        }
        self.request_update();
    }

    /// Extends the live scene lease while the game window stays visible unfocused,
    /// without queuing a repaint or waking the render thread (zero idle CPU overhead).
    pub fn renew_lease(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if g.scene.is_some() && g.last_scene_at.is_some() {
            let now = Instant::now();
            g.last_scene_at = Some(now);
            g.lease_expires_at = Some(now + Duration::from_millis(RADAR_UNFOCUSED_LEASE_MS));
            g.scene_seq = g.scene_seq.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn hide(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let was_active = {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let had = g.last_scene_at.is_some();
            g.last_scene_at = None;
            g.lease_expires_at = None;
            had
        };
        if was_active {
            self.asset_dirty_gen_plus1.store(0, Ordering::Release);
            self.bump_generation();
            if self.host.is_thread_running() {
                let _ = self.host.post_message(WM_APP_RADAR_HIDE, 0, 0);
            }
        }
    }

    pub fn set_edit_mode(&self, enabled: bool) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            g.edit_mode = enabled;
            g.edit_started = Instant::now();
        }
        if self.host.is_thread_running() {
            let _ = self.host.post_message(WM_APP_RADAR_EDIT, 0, 0);
        }
    }

    /// Refreshes localized edit-mode hint and placeholder status live (e.g. after switching language).
    pub fn refresh_edit_texts(&self, edit_hint: String, status: String) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut scene) = g.scene {
                let mut next = (**scene).clone();
                next.edit_hint = edit_hint.clone();
                g.scene = Some(Arc::new(next));
            }
            if let Some(ref mut ph) = g.edit_placeholder {
                ph.edit_hint = edit_hint;
                ph.status = status;
            }
        }
        self.request_update();
    }

    /// Sets the empty card Edit Mode shows while the Radar has no scene yet. Call before
    /// [`Self::set_edit_mode`]`(true)` so the first edit frame already has it.
    pub fn set_edit_placeholder(&self, placeholder: Option<RadarEditPlaceholder>) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .edit_placeholder = placeholder;
        self.request_update();
    }

    /// `true` while the tracker keeps feeding scenes (in game, no menu open); `false` on first
    /// run, in menus, or once frames stop.
    pub fn has_live_scene(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lease_expires_at
                .is_some_and(|dl| Instant::now() <= dl)
    }

    pub fn is_edit_mode(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .edit_mode
    }

    pub fn set_layout_params(&self, rel_rect: Option<[f64; 4]>, zoom: f64, opacity: f64) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            g.rel_rect = rel_rect;
            g.zoom = zoom.clamp(RADAR_ZOOM_MIN, RADAR_ZOOM_MAX);
            g.opacity = opacity.clamp(RADAR_OPACITY_MIN, RADAR_OPACITY_MAX);
        }
        self.request_update();
    }

    pub fn set_capture_visible(&self, visible: bool) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            g.capture_visible = visible;
        }
        self.request_update();
    }

    pub fn is_visible(&self) -> bool {
        self.host.is_visible()
    }

    pub fn is_running(&self) -> bool {
        !self.closed.load(Ordering::Acquire) && self.host.is_thread_running()
    }

    pub fn raw_hwnd(&self) -> Option<isize> {
        self.host.raw_hwnd()
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.host.raw_hwnd()
    }

    /// Tears down the Win32 layered window, UI thread, decoder thread, and all RGBA LRU caches
    /// cleanly so turning Radar OFF leaves 0 threads, 0 HWND, and 0 MB cached RAM behind.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(tx) = self
            .decode_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.try_send(DecodeReq::Shutdown);
        }
        self.host.close();
        if let Some(handle) = self
            .decode_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            join_with_timeout(handle, Duration::from_millis(1500));
        }
        self.bank.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        g.scene = None;
        g.last_scene_at = None;
        g.lease_expires_at = None;
        g.edit_placeholder = None;
    }
}

impl Drop for RadarMapController {
    fn drop(&mut self) {
        self.close();
    }
}

/// Pure, zero-HWND, synchronous Radar renderer for headless QA visual verification (`gh-sim`).
///
/// Reuses the exact production `RadarUiState::render_frame_into_pixmap` drawing pipeline while
/// decoding offline tiles/overlays/icons inline from [`RadarAssetSource`] without spawning any
/// Win32 window or background thread.
pub struct HeadlessRadarRenderer {
    ui: RadarUiState,
}

/// Off-screen drawing state of one [`RadarMapController`] (see
/// [`RadarMapController::render_offscreen`]): the motion smoothing and scene lease, timed on the
/// caller's clock.
pub struct RadarOffscreen {
    renderer: HeadlessRadarRenderer,
    seen_scene_seq: u64,
    scene_fresh_at_s: Option<f64>,
    last_now_s: Option<f64>,
}

impl HeadlessRadarRenderer {
    pub fn new(assets: Arc<dyn RadarAssetSource>) -> Self {
        let shared = Arc::new(Mutex::new(RadarShared {
            scene: None,
            scene_seq: 0,
            edit_mode: false,
            edit_started: Instant::now(),
            edit_placeholder: None,
            rel_rect: None,
            zoom: DEFAULT_RADAR_ZOOM,
            opacity: 0.94,
            capture_visible: false,
            last_scene_at: None,
            lease_expires_at: None,
            last_tile_gen: 0,
            last_icon_gen: 0,
        }));
        let bank = Arc::new(Mutex::new(DecodedAssetBank::with_limits(
            MAX_TILE_LRU,
            MAX_TILE_CACHE_BYTES,
            MAX_ICON_LRU,
            MAX_ICON_CACHE_BYTES,
            MAX_UG_LRU,
            MAX_UG_CACHE_BYTES,
        )));
        let (decode_tx, _decode_rx) = mpsc::sync_channel::<DecodeReq>(1);
        let ui = RadarUiState {
            shared,
            assets,
            bank,
            decode_tx,
            update_coalescer: Arc::new(UiCoalescer::new(Duration::ZERO)),
            update_dirty: Arc::new(AtomicBool::new(false)),
            asset_dirty_gen_plus1: Arc::new(AtomicU64::new(0)),
            active_generation: Arc::new(AtomicU64::new(0)),
            active_map_id: Arc::new(AtomicI32::new(0)),
            on_layout_saved: None,
            fonts: HudFonts::new(),
            pixmap: None,
            clip_mask: None,
            clip_mask_size: (0, 0),
            fallback_mask: None,
            fallback_mask_size: (0, 0),
            cached_map_meta: None,
            n_badge_cache: None,
            floor_pill_cache: None,
            badge_cache_dpi_q: 0,
            smooth_wx: None,
            smooth_wy: None,
            smooth_vx: 0.0,
            smooth_vy: 0.0,
            smooth_body_deg: None,
            smooth_cam_deg: None,
            last_map_id: None,
            last_anim_ts: None,
            anim_timer_active: false,
            anim_tick_ms: 0,
            ewma_render_ms: 0.0,
            lease_timer_active: false,
            pending_persist: false,
            last_presented_rect: None,
            last_presented_alpha: None,
            last_rendered_sig: None,
            last_forced_wda_exclude: None,
            last_effective_alpha: 240,
            live_interaction_rect: None,
            last_prefetch_ts: None,
            sync_decode: true,
            sync_decoded_any: AtomicBool::new(false),
        };
        Self { ui }
    }

    /// Renders `scene` synchronously into a `w × h` premultiplied RGBA [`Pixmap`].
    /// Any missing tiles/overlays/icons available from [`RadarAssetSource`] are decoded inline
    /// before the returned pixmap is finalized so the first frame is already populated.
    pub fn render_scene(
        &mut self,
        scene: &RadarScene,
        w: u32,
        h: u32,
        zoom: f64,
        edit_mode: bool,
    ) -> Option<&Pixmap> {
        let zoom_clamped = zoom.clamp(RADAR_ZOOM_MIN, RADAR_ZOOM_MAX);
        let body_deg = scene.body_heading.or(scene.camera_heading).unwrap_or(0.0);
        let cam_deg = scene.camera_heading.or(scene.body_heading).unwrap_or(body_deg);
        let pose = (scene.world_x, scene.world_y, body_deg, cam_deg);
        self.render_pose(scene, w, h, zoom_clamped, edit_mode, pose, None)
    }

    /// Renders `scene` centred on `pose` = `(world_x, world_y, body_deg, cam_deg)`, decoding
    /// missing assets inline and drawing again once they arrive.
    #[allow(clippy::too_many_arguments)]
    fn render_pose(
        &mut self,
        scene: &RadarScene,
        w: u32,
        h: u32,
        zoom: f64,
        edit_mode: bool,
        pose: (f64, f64, f64, f64),
        placeholder_status: Option<&str>,
    ) -> Option<&Pixmap> {
        let (rx, ry, body_deg, cam_deg) = pose;
        self.ui.sync_decoded_any.store(false, Ordering::Relaxed);
        self.ui.render_frame_into_pixmap(
            w,
            h,
            scene,
            rx,
            ry,
            body_deg,
            cam_deg,
            zoom,
            edit_mode,
            placeholder_status,
        );
        if self.ui.sync_decoded_any.swap(false, Ordering::Relaxed) {
            self.ui.render_frame_into_pixmap(
                w,
                h,
                scene,
                rx,
                ry,
                body_deg,
                cam_deg,
                zoom,
                edit_mode,
                placeholder_status,
            );
        }
        self.ui.pixmap.as_ref()
    }

    /// Convenience wrapper returning `(width, height, premultiplied_rgba_bytes)` so callers
    /// (such as `gh-sim`) do not need a direct `tiny-skia` dependency.
    pub fn render_scene_rgba(
        &mut self,
        scene: &RadarScene,
        w: u32,
        h: u32,
        zoom: f64,
        edit_mode: bool,
    ) -> Option<(u32, u32, &[u8])> {
        let pm = self.render_scene(scene, w, h, zoom, edit_mode)?;
        Some((pm.width(), pm.height(), pm.data()))
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_offscreen_target_edge_arrow(
    pm: &mut Pixmap,
    cx: f32,
    cy: f32,
    tx: f32,
    ty: f32,
    wf: f32,
    hf: f32,
    is_locked: bool,
    mask: Option<&Mask>,
) {
    let dx = tx - cx;
    let dy = ty - cy;
    let dist = dx.hypot(dy);
    if dist < 1.0 {
        return;
    }
    let ux = dx / dist;
    let uy = dy / dist;
    let half_w = (wf * 0.5 - 15.0).max(12.0);
    let half_h = (hf * 0.5 - 15.0).max(12.0);
    let tx_t = if ux.abs() > 1e-4 {
        half_w / ux.abs()
    } else {
        f32::INFINITY
    };
    let ty_t = if uy.abs() > 1e-4 {
        half_h / uy.abs()
    } else {
        f32::INFINITY
    };
    let t = tx_t.min(ty_t);
    let ex = cx + ux * t;
    let ey = cy + uy * t;

    let ang = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
    let style = if is_locked {
        crate::star_dart::StarDartStyle::EDGE_GOLD
    } else {
        crate::star_dart::StarDartStyle::EDGE_CYAN
    };
    crate::star_dart::draw_star_dart(pm, ex, ey, 8.5, ang, style, Transform::identity(), mask);
}

/// Applies a rounded-rect alpha `Mask` in-place to premultiplied RGBA8 pixels, preserving the
/// `rgb <= a` premultiplied invariant while skipping opaque interior pixels (`m == 255`).
fn apply_clip_mask_premul(pm: &mut Pixmap, mask: &Mask) {
    let mdata = mask.data();
    let pdata = pm.data_mut();
    for (px, &m) in pdata.as_chunks_mut::<4>().0.iter_mut().zip(mdata.iter()) {
        if m == 255 {
            continue;
        }
        if m == 0 {
            *px = [0, 0, 0, 0];
        } else {
            let mv = u16::from(m);
            px[0] = ((u16::from(px[0]) * mv + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * mv + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * mv + 127) / 255) as u8;
            px[3] = ((u16::from(px[3]) * mv + 127) / 255) as u8;
        }
    }
}

fn draw_inner_vignette(pm: &mut Pixmap, pad: f32, wf: f32, hf: f32, radius: f32, mask: Option<&Mask>) {
    if let Some(vig_path) =
        build_rounded_rect_path(pad + 1.0, pad + 1.0, wf - (pad + 1.0) * 2.0, hf - (pad + 1.0) * 2.0, radius)
    {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(8, 12, 22, 42);
        let st = Stroke {
            width: 8.0,
            ..Stroke::default()
        };
        pm.stroke_path(&vig_path, &p, &st, Transform::identity(), mask);
    }
}

fn draw_celestial_frame(
    pm: &mut Pixmap,
    pad: f32,
    wf: f32,
    hf: f32,
    radius: f32,
    dpi_scale: f32,
    edit_mode: bool,
) {
    // Inner subtle dark liner
    let liner_off = 0.8 * dpi_scale;
    if let Some(inner_path) = build_rounded_rect_path(
        pad + liner_off,
        pad + liner_off,
        (wf - (pad + liner_off) * 2.0).max(4.0),
        (hf - (pad + liner_off) * 2.0).max(4.0),
        (radius - 0.5 * dpi_scale).max(1.0),
    ) {
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(10, 14, 22, 175);
        let st = Stroke {
            width: 1.1 * dpi_scale,
            ..Stroke::default()
        };
        pm.stroke_path(&inner_path, &p, &st, Transform::identity(), None);
    }

    // Outer dark halo + warm champagne-gold Genshin hairline (#D3BC8E) for snow/cave contrast
    if let Some(border_path) =
        build_rounded_rect_path(pad, pad, (wf - pad * 2.0).max(4.0), (hf - pad * 2.0).max(4.0), radius)
    {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(6, 9, 16, 155);
        let hs = Stroke {
            width: (if edit_mode { 3.2 } else { 2.3 }) * dpi_scale,
            ..Stroke::default()
        };
        pm.stroke_path(&border_path, &hp, &hs, Transform::identity(), None);

        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if edit_mode {
            p.set_color_rgba8(245, 208, 128, 235);
            let st = Stroke {
                width: 1.8 * dpi_scale,
                dash: tiny_skia::StrokeDash::new(vec![7.0 * dpi_scale, 4.0 * dpi_scale], 0.0),
                ..Stroke::default()
            };
            pm.stroke_path(&border_path, &p, &st, Transform::identity(), None);
        } else {
            p.set_color_rgba8(211, 188, 142, 172);
            let st = Stroke {
                width: 1.15 * dpi_scale,
                ..Stroke::default()
            };
            pm.stroke_path(&border_path, &p, &st, Transform::identity(), None);
        }
    }

    // 4 delicate corner accent ticks (or prominent resize handles in Edit Mode).
    let tick = (if edit_mode { 11.0 } else { 6.0 }) * dpi_scale;
    let inset = pad + 4.5 * dpi_scale;
    let corners = [
        (inset, inset, 1.0f32, 1.0f32),
        (wf - inset, inset, -1.0, 1.0),
        (inset, hf - inset, 1.0, -1.0),
        (wf - inset, hf - inset, -1.0, -1.0),
    ];
    let mut p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    if edit_mode {
        p.set_color_rgba8(251, 191, 36, 235);
    } else {
        p.set_color_rgba8(236, 229, 216, 155);
    }
    let st = Stroke {
        width: (if edit_mode { 2.2 } else { 1.15 }) * dpi_scale,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    for (x, y, dx, dy) in corners {
        let mut pb = PathBuilder::new();
        pb.move_to(x + dx * tick, y);
        pb.line_to(x, y);
        pb.line_to(x, y + dy * tick);
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &p, &st, Transform::identity(), None);
        }
    }
}

/// Parses a `/lan_pins` JSON payload into a compact `Vec<RadarPin>` (called ONCE per snapshot,
/// and skipped completely when Radar is OFF).
const MAX_RADAR_PAYLOAD_PINS: usize = 10_000;
const MAX_RADAR_ICON_URLS: usize = 1_024;

fn cap_radar_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

pub fn parse_radar_pins_payload(val: &serde_json::Value) -> (i32, Vec<RadarPin>) {
    let map_id = val
        .get("map_id")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(2) as i32;
    if map_id <= 0 {
        return (map_id, Vec::new());
    }
    let icon_urls: Vec<Option<String>> = val
        .get("icon_urls")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_RADAR_ICON_URLS)
                .map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| s.starts_with("https://"))
                        .map(|s| cap_radar_str(s, 512))
                })
                .collect()
        })
        .unwrap_or_default();
    let names: Vec<String> = val
        .get("names")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_RADAR_ICON_URLS)
                .map(|v| {
                    v.as_str()
                        .map(|s| cap_radar_str(s.trim(), 128))
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let categories: Vec<String> = val
        .get("categories")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_RADAR_ICON_URLS)
                .map(|v| {
                    v.as_str()
                        .or_else(|| v.get("name").and_then(serde_json::Value::as_str))
                        .map(|s| cap_radar_str(s.trim(), 128))
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let Some(arr) = val.get("pins").and_then(serde_json::Value::as_array) else {
        return (map_id, Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len().min(2048));
    for item in arr.iter().take(MAX_RADAR_PAYLOAD_PINS) {
        let Some(row) = item.as_array() else {
            continue;
        };
        if row.len() < 8 {
            continue;
        }
        let id = match &row[0] {
            serde_json::Value::String(s) => cap_radar_str(s, 128),
            serde_json::Value::Number(n) => cap_radar_str(&n.to_string(), 128),
            _ => continue,
        };
        let Some(lat) = row[1].as_f64().filter(|v| v.is_finite()) else {
            continue;
        };
        let Some(lng) = row[2].as_f64().filter(|v| v.is_finite()) else {
            continue;
        };
        let label_id = row[3].as_i64().unwrap_or(0) as i32;
        let floor_id = match &row[4] {
            serde_json::Value::String(s) if !s.trim().is_empty() && s.trim() != "0" => {
                Some(cap_radar_str(s.trim(), 64))
            }
            serde_json::Value::Number(n) if n.as_i64().unwrap_or(0) != 0 => {
                Some(cap_radar_str(&n.to_string(), 64))
            }
            _ => None,
        };
        let marked = row[5].as_i64().unwrap_or(0) != 0 || row[5].as_bool().unwrap_or(false);
        let raw_is_underground =
            row[7].as_i64().unwrap_or(0) != 0 || row[7].as_bool().unwrap_or(false);
        let icon_sign = row
            .get(8)
            .and_then(serde_json::Value::as_i64)
            .map(|v| v as i32)
            .unwrap_or(if raw_is_underground { 1 } else { 0 });
        let z_level = row
            .get(9)
            .and_then(serde_json::Value::as_i64)
            .map(|v| v as i32)
            .unwrap_or(0);
        let is_underground =
            if raw_is_underground && floor_id.is_none() && z_level == 0 && icon_sign == 2 {
                false
            } else {
                raw_is_underground
            };
        let icon_url = match row.get(10) {
            Some(serde_json::Value::Number(n)) => n
                .as_i64()
                .and_then(|idx| usize::try_from(idx).ok())
                .and_then(|idx| icon_urls.get(idx).cloned().flatten()),
            Some(serde_json::Value::String(s)) if s.trim().starts_with("https://") => {
                Some(cap_radar_str(s.trim(), 512))
            }
            _ => None,
        };
        let category = match row.get(11) {
            Some(serde_json::Value::Number(n)) => n
                .as_i64()
                .and_then(|idx| usize::try_from(idx).ok())
                .and_then(|idx| categories.get(idx).cloned())
                .unwrap_or_default(),
            Some(serde_json::Value::String(s)) => cap_radar_str(s.trim(), 128),
            _ => row
                .get(6)
                .and_then(serde_json::Value::as_i64)
                .and_then(|idx| usize::try_from(idx).ok())
                .and_then(|idx| names.get(idx).cloned())
                .unwrap_or_default(),
        };
        out.push(RadarPin {
            id,
            lat,
            lng,
            label_id,
            icon_url,
            floor_id,
            marked,
            is_underground,
            icon_sign,
            z_level,
            category,
        });
    }
    (map_id, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map_viewport::clip_segment_to_rect;
    use gh_core::multimap::{DetailV2Meta, FloorEntry, FloorOverlayMeta, MapMeta, PointGroupEntry};
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::collections::BTreeMap;
    use std::io::Cursor;

    struct MockRadarAssets {
        db: Arc<MultimapDb>,
        tile_png: Vec<u8>,
        icon_png: Vec<u8>,
    }

    impl MockRadarAssets {
        fn new() -> Self {
            let mut maps = BTreeMap::new();
            maps.insert(
                2,
                MapMeta {
                    id: 2,
                    name: "Teyvat".to_owned(),
                    priority: 1,
                    detail_v2: Some(DetailV2Meta {
                        map_version: "vtest".to_owned(),
                        total_size: [16_384.0, 16_384.0],
                        padding: [0.0, 0.0],
                        origin: [8_192.0, 8_192.0],
                        original_map_size: None,
                        min_zoom: -4,
                        max_zoom: 0,
                    }),
                    point_groups: vec![PointGroupEntry {
                        id: 10,
                        map_id: 2,
                        name: "Cave".to_owned(),
                        g_floor_name: "G".to_owned(),
                        default_floor_index: 0,
                        floors: vec![FloorEntry {
                            id: 501,
                            floor_name: "B1".to_owned(),
                            floor_name_en: None,
                            floor_name_short: "B1".to_owned(),
                            overlay: Some(FloorOverlayMeta {
                                url: "https://act-webstatic.hoyoverse.com/ug.png".to_owned(),
                                l_x: -100.0,
                                l_y: -80.0,
                                r_x: 100.0,
                                r_y: 80.0,
                                reflect_y: Some(true),
                                ..Default::default()
                            }),
                            index: 0,
                        }],
                    }],
                    ..Default::default()
                },
            );
            let mut tile_buf = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(256, 256, Rgba([40, 120, 160, 255])))
                .write_to(&mut tile_buf, ImageFormat::Png)
                .unwrap();
            let mut icon_buf = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([255, 220, 80, 255])))
                .write_to(&mut icon_buf, ImageFormat::Png)
                .unwrap();
            Self {
                db: Arc::new(MultimapDb {
                    version: "4.0.0".to_owned(),
                    maps,
                }),
                tile_png: tile_buf.into_inner(),
                icon_png: icon_buf.into_inner(),
            }
        }
    }

    impl RadarAssetSource for MockRadarAssets {
        fn maps_db(&self) -> Arc<MultimapDb> {
            Arc::clone(&self.db)
        }
        fn tile_generation(&self) -> u64 {
            1
        }
        fn icon_generation(&self) -> u64 {
            1
        }
        fn get_color_tile_bytes(&self, _m: i32, _z: i32, _tx: i32, _ty: i32) -> Option<Vec<u8>> {
            Some(self.tile_png.clone())
        }
        fn prefetch_color_tiles_async(&self, _m: i32, _tiles: &[(i32, i32, i32)]) {}
        fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> {
            Some(self.tile_png.clone())
        }
        fn get_icon_bytes_or_request(&self, _m: i32, lid: i32) -> Option<Vec<u8>> {
            if lid == 9999 {
                None
            } else {
                Some(self.icon_png.clone())
            }
        }
        fn get_icon_url_bytes_or_request(&self, url: &str) -> Option<Vec<u8>> {
            if url.starts_with("https://assets.yuanshen.site/")
                || url.starts_with("https://game-cdn.appsample.com/")
            {
                Some(self.icon_png.clone())
            } else {
                None
            }
        }
        fn get_marker_ui_asset_or_request(&self, _key: &str) -> Option<Vec<u8>> {
            Some(self.icon_png.clone())
        }
    }

    #[test]
    fn default_bottom_right_rect_covers_uid_and_avoids_cv_zones() {
        for (gw, gh) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            let game = RectI32 {
                x: 0,
                y: 0,
                width: gw,
                height: gh,
            };
            let r = compute_default_radar_rect(game);
            assert!(
                !radar_overlaps_cv_zones(r, game),
                "bottom-right default must not overlap top-left CV zones at {gw}x{gh}"
            );
            // Covers Genshin UID region (~x >= 0.85*gw, y >= 0.97*gh)
            assert!(r.x <= (gw as f64 * 0.84) as i32);
            assert!(r.x + r.width >= (gw as f64 * 0.98) as i32);
            assert!(r.y + r.height >= (gh as f64 * 0.99) as i32);

            // Clamping against full monitor bounds (`rcMonitor`) preserves bottom-edge placement
            // over the taskbar/UID strip (unlike `rcWork`, which pushed it up by ~48 px).
            let flush_bottom = RectI32 {
                x: gw - 602,
                y: gh - 551,
                width: 602,
                height: 551,
            };
            let rel = radar_rect_to_relative(flush_bottom, game).expect("rel");
            let resolved = resolve_radar_rect(game, Some(rel), Some((0, 0, gw, gh)));
            assert_eq!(resolved.y + resolved.height, gh);
        }

        // Dragging Radar onto top-left minimap triggers CV overlap guard!
        let game = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let top_left = RectI32 {
            x: 40,
            y: 20,
            width: 300,
            height: 260,
        };
        assert!(radar_overlaps_cv_zones(top_left, game));

        // Outside Desktop minimap (x <= 277 + 16), inside Gamepad minimap (x = 117..299): must still trigger!
        let gp_overlap = RectI32 {
            x: 295,
            y: 50,
            width: 260,
            height: 220,
        };
        assert!(radar_overlaps_cv_zones(gp_overlap, game));
    }

    #[test]
    fn north_up_projection_and_underground_reflect_y_box_match_hoyolab() {
        let (sx, sy) = world_to_radar_px(100.0, -50.0, 0.0, 0.0, 0.0, 200.0, 150.0);
        assert!((sx - 300.0).abs() < 1e-4);
        assert!((sy - 100.0).abs() < 1e-4);

        let assets = MockRadarAssets::new();
        let rec = assets.db.floor_overlays_for_map(2).pop().unwrap();
        let (dx, dy, dw, dh, reflect_y) =
            underground_overlay_screen_box(&rec, 0.0, 0.0, 0.0, 200.0, 150.0).unwrap();
        assert!(reflect_y);
        assert!((dx - 100.0).abs() < 1e-4);
        assert!((dy - 70.0).abs() < 1e-4);
        assert!((dw - 200.0).abs() < 1e-4);
        assert!((dh - 160.0).abs() < 1e-4);
    }

    #[test]
    fn parse_radar_pins_payload_sanitizes_layerless_icon_sign_2_only() {
        let payload = serde_json::json!({
            "map_id": 34,
            "names": ["Pin"],
            "pins": [
                ["68764", 113.25, 349.75, 194, null, 0, 0, 1, 2, 0],
                ["54086", -2363.5, -4729.75, 18, "78", 0, 0, 1, 2, 0],
                ["52932", -1026.47, -4544.98, 77, null, 0, 0, 1, 2, 2],
                ["90001", 10.0, 20.0, 17, null, 0, 0, 1, 1, 0],
                ["90002", 12.0, 22.0, 17, null, 0, 0, 1, 3, 0]
            ]
        });
        let (mid, pins) = parse_radar_pins_payload(&payload);
        assert_eq!(mid, 34);
        assert_eq!(pins.len(), 5);
        assert!(!pins[0].is_underground && pins[0].floor_id.is_none() && pins[0].icon_sign == 2);
        assert!(pins[1].is_underground && pins[1].floor_id.as_deref() == Some("78"));
        assert!(pins[2].is_underground && pins[2].z_level == 2);
        assert!(pins[3].is_underground && pins[3].icon_sign == 1);
        assert!(pins[4].is_underground && pins[4].icon_sign == 3);
    }

    #[test]
    fn parse_radar_pins_payload_and_hoyolab_marker_rendering_work() {
        let payload = serde_json::json!({
            "map_id": 2,
            "names": ["Chest"],
            "pins": [
                ["1001", -12.5, 44.2, 17, null, 0, 0, 0],
                ["1002", -15.0, 48.0, 17, "501", 1, 0, 1],
                ["1003", -20.0, 50.0, 17, "502", 0, 0, 1, 3, 2]
            ]
        });
        let (mid, pins) = parse_radar_pins_payload(&payload);
        assert_eq!(mid, 2);
        assert_eq!(pins.len(), 3);
        assert!(!pins[0].marked && !pins[0].is_underground && pins[0].icon_sign == 0 && pins[0].z_level == 0);
        assert!(pins[1].marked && pins[1].is_underground && pins[1].floor_id.as_deref() == Some("501") && pins[1].icon_sign == 1);
        assert!(pins[2].is_underground && pins[2].icon_sign == 3 && pins[2].z_level == 2);

        let assets = MockRadarAssets::new();
        let ico = decode_circular_category_icon(&assets.icon_png).expect("circular icon");
        assert_eq!((ico.width(), ico.height()), (48, 48));
        // Corner pixel outside circular clip must stay transparent.
        assert_eq!(ico.data()[3], 0);

        let mut sprites = HashMap::new();
        for &kind in MarkerUiKind::ALL {
            sprites.insert(kind, Arc::clone(&ico));
        }
        let mut canvas = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut canvas,
            48.0,
            64.0,
            RADAR_PIN_SCALE,
            Some(&ico),
            &sprites,
            true,
            true,
            1,
            2,
            None,
            1.0,
            None,
        );
        assert!(canvas.data().as_chunks::<4>().0.iter().any(|px| px[3] > 0));

        // Critically-damped spring converges monotonically without overshooting target.
        let (mut pos, mut vel) = (0.0f64, 0.0f64);
        for _ in 0..40 {
            (pos, vel) = step_critically_damped_axis(pos, vel, 100.0, POS_SPRING_OMEGA, 1.0 / 60.0);
            assert!(pos <= 100.0001, "critically damped spring must not overshoot: {pos}");
        }
        assert!((pos - 100.0).abs() < 0.5, "should converge closely: {pos}");
    }

    #[test]
    fn radar_controller_offscreen_render_and_zero_overhead_teardown() {
        let assets = Arc::new(MockRadarAssets::new());
        let ctrl = RadarMapController::new_with_offset(
            assets,
            None,
            DEFAULT_RADAR_ZOOM,
            gh_core::config::DEFAULT_RADAR_OPACITY,
            false,
            None,
            crate::layered::OFFSCREEN_TEST_OFFSET,
        );
        assert!(ctrl.is_running());

        ctrl.update(RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 10.0,
            world_y: -20.0,
            vx: 5.0,
            vy: 0.0,
            body_heading: Some(45.0),
            camera_heading: Some(60.0),
            is_underground: true,
            group_id: Some(10),
            floor_id: Some(501),
            floor_short: "B1".to_owned(),
            pins: Arc::new(vec![RadarPin {
                id: "99".to_owned(),
                lat: -10.0,
                lng: 30.0,
                label_id: 17,
                icon_url: None,
                floor_id: Some("501".to_owned()),
                marked: false,
                is_underground: true,
                icon_sign: 1,
                z_level: 0,
                category: String::new(),
            }]),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: Some(RadarTargetHint {
                id: "99".to_owned(),
                lat: -10.0,
                lng: 30.0,
                is_locked: true,
                is_underground: true,
                floor_id: Some("501".to_owned()),
                is_route_stop: true,
                accent: Some([253, 224, 71, 235]),
            }),
            route_anchor: None,
            route_legs: Arc::new(vec![RadarRouteLeg {
                from_lat: -20.0,
                from_lng: 10.0,
                to_lat: -10.0,
                to_lng: 30.0,
                done: false,
                step_index: 0,
                color: [253, 224, 71, 235],
                emphasized: true,
            }]),
            streamer: None,
            capture_visible: false,
            edit_hint: "Edit".to_owned(),
        });
        assert!(
            ctrl.host.wait_until_state(Duration::from_secs(15), || ctrl.is_visible()),
            "timed out waiting for offscreen radar to present"
        );
        ctrl.close();
        assert!(!ctrl.is_running());
        assert_eq!(ctrl.raw_hwnd(), None);
        assert!(!ctrl.is_visible());
    }

    #[test]
    fn headless_radar_renderer_draws_non_empty_pixmap_without_hwnd() {
        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 100.0,
            world_y: -50.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(45.0),
            camera_heading: Some(60.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let (w, h, rgba) = renderer
            .render_scene_rgba(&scene, 420, 300, 0.0, false)
            .expect("headless radar must render pixmap");
        assert_eq!((w, h), (420, 300));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let opaque_pixels = rgba.as_chunks::<4>().0.iter().filter(|px| px[3] > 200).count();
        assert!(
            opaque_pixels > (w * h / 2) as usize,
            "expected solid radar card interior, got only {opaque_pixels} opaque pixels"
        );
    }

    #[test]
    fn parse_radar_pins_payload_handles_appsample_namespaced_multitype_and_floors() {
        let payload = serde_json::json!({
            "map_id": 2,
            "provider_id": "appsample",
            "names": ["Remarkable Chest", "Mini Puzzle", "Prime Ice Construct", "Exquisite Chest"],
            "pins": [
                ["appsample:107208", -7535.55, -4967.48, 269, "349", 0, 0, 1, 1, 0],
                ["appsample:107396", -7550.10, -4970.20, 77, "349", 0, 1, 1, 1, 0],
                ["appsample:107348", -7610.25, -4985.10, 836, "351", 0, 2, 1, 1, 0],
                ["appsample:2907", -1995.0, 1505.0, 44, null, 0, 3, 0, 0, 0]
            ]
        });
        let (mid, pins) = parse_radar_pins_payload(&payload);
        assert_eq!(mid, 2);
        assert_eq!(pins.len(), 4);

        assert_eq!(pins[0].id, "appsample:107208");
        assert_eq!(pins[0].label_id, 269);
        assert_eq!(pins[0].floor_id.as_deref(), Some("349"));
        assert!(pins[0].is_underground && pins[0].icon_sign == 1);

        assert_eq!(pins[1].label_id, 77);
        assert_eq!(pins[2].label_id, 836);
        assert_eq!(pins[2].floor_id.as_deref(), Some("351"));

        assert_eq!(pins[3].label_id, 44);
        assert_eq!(pins[3].floor_id, None);
        assert!(!pins[3].is_underground && pins[3].icon_sign == 0);

        // Underground player on floor "349": pins on "349" match; floor "351" & surface differ.
        assert!(is_pin_same_floor(&pins[0], true, Some("349")));
        assert!(is_pin_same_floor(&pins[1], true, Some("349")));
        assert!(!is_pin_same_floor(&pins[2], true, Some("349")));
        assert!(!is_pin_same_floor(&pins[3], true, Some("349")));
    }

    #[test]
    fn is_pin_same_floor_treats_layerless_ug_pin_as_surface_same_floor() {
        let mk = |is_underground: bool, floor_id: Option<&str>| RadarPin {
            id: "p1".to_owned(),
            lat: 582.0,
            lng: 224.0,
            label_id: 1,
            floor_id: floor_id.map(str::to_owned),
            marked: false,
            icon_url: None,
            is_underground,
            icon_sign: if is_underground { 1 } else { 0 },
            z_level: 0,
            category: String::new(),
        };
        let layerless_ug = mk(true, None);
        let blank_fid_ug = mk(true, Some("  "));
        let layered_ug = mk(true, Some("221"));
        let surface_pin = mk(false, None);

        // Layerless UG pin counts as same floor for a surface player (and keeps its UG badge).
        assert!(layerless_ug.is_underground && layerless_ug.icon_sign == 1);
        assert!(is_pin_same_floor(&layerless_ug, false, None));
        assert!(is_pin_same_floor(&blank_fid_ug, false, None));

        // All other cases remain unchanged.
        assert!(!is_pin_same_floor(&layered_ug, false, None));
        assert!(!is_pin_same_floor(&surface_pin, true, Some("221")));
        assert!(is_pin_same_floor(&surface_pin, false, None));
        assert!(is_pin_same_floor(&layered_ug, true, Some("221")));
        assert!(!is_pin_same_floor(&layered_ug, true, Some("349")));
        assert!(is_pin_same_floor(&layerless_ug, true, Some("221")));
    }

    #[test]
    fn route_legs_secondary_section_keeps_high_contrast_pixels() {
        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: None,
            camera_heading: None,
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(vec![
                RadarRouteLeg {
                    from_lat: -40.0,
                    from_lng: -90.0,
                    to_lat: -40.0,
                    to_lng: 90.0,
                    done: false,
                    step_index: 0,
                    color: [253, 224, 71, 235],
                    emphasized: true,
                },
                RadarRouteLeg {
                    from_lat: 55.0,
                    from_lng: -90.0,
                    to_lat: 55.0,
                    to_lng: 90.0,
                    done: false,
                    step_index: 1,
                    color: [56, 189, 248, 125],
                    emphasized: false,
                },
            ]),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let (w, h, rgba) = renderer
            .render_scene_rgba(&scene, 420, 300, 0.0, false)
            .expect("headless radar with 2-section route must render");
        assert_eq!((w, h), (420, 300));
        let yellow_px = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 210 && px[1] > 180 && px[2] < 110 && px[3] > 220)
            .count();
        let blue_px = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 90 && px[1] > 150 && px[2] > 210 && px[3] > 220)
            .count();
        assert!(yellow_px > 200, "expected bold S1 yellow leg, got {yellow_px} px");
        assert!(
            blue_px > 120,
            "expected vivid S2 blue leg even when input alpha=125, got {blue_px} px"
        );
    }

    #[test]
    fn route_legs_done_segments_stay_continuous_with_casing_and_clipped_chevron() {
        assert_eq!(
            clip_segment_to_rect([20.0, 30.0], [100.0, 30.0], [8.0, 8.0, 412.0, 292.0]),
            Some((20.0, 30.0, 100.0, 30.0))
        );
        let half_clipped =
            clip_segment_to_rect([170.0, 150.0], [810.0, 150.0], [8.0, 8.0, 412.0, 292.0])
                .expect("half-offscreen leg should clip cleanly");
        assert!((half_clipped.0 - 170.0).abs() < 1e-3 && (half_clipped.2 - 412.0).abs() < 1e-3);
        let both_outside_crossing =
            clip_segment_to_rect([-100.0, 100.0], [600.0, 100.0], [8.0, 8.0, 412.0, 292.0])
                .expect("crossing segment with both endpoints off-screen must clip inside");
        assert!(
            (both_outside_crossing.0 - 8.0).abs() < 1e-3
                && (both_outside_crossing.2 - 412.0).abs() < 1e-3
        );
        assert_eq!(
            clip_segment_to_rect([500.0, 10.0], [600.0, 50.0], [8.0, 8.0, 412.0, 292.0]),
            None
        );

        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: None,
            camera_heading: None,
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(vec![
                RadarRouteLeg {
                    from_lat: -75.0,
                    from_lng: -100.0,
                    to_lat: -75.0,
                    to_lng: 100.0,
                    done: true,
                    step_index: 0,
                    color: [253, 224, 71, 235],
                    emphasized: true,
                },
                RadarRouteLeg {
                    from_lat: 75.0,
                    from_lng: -100.0,
                    to_lat: 75.0,
                    to_lng: 100.0,
                    done: true,
                    step_index: 1,
                    color: [251, 146, 60, 125],
                    emphasized: false,
                },
                RadarRouteLeg {
                    from_lat: 25.0,
                    from_lng: 40.0,
                    to_lat: 25.0,
                    to_lng: 600.0,
                    done: false,
                    step_index: 2,
                    color: [74, 222, 128, 235],
                    emphasized: true,
                },
            ]),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let (w, _h, rgba) = renderer
            .render_scene_rgba(&scene, 420, 300, 0.0, false)
            .expect("headless radar with done + clipped route legs must render");
        let px_at = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y as u32 * w + x as u32) * 4) as usize;
            [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
        };

        let luma = |p: [u8; 4]| -> i32 { p[0] as i32 + p[1] as i32 + p[2] as i32 };

        // Sample 20 evenly spaced points along both horizontal done=true legs (avoiding endpoints).
        for step in 0..20 {
            let x = 125 + step * 9; // x in 125..296 (well inside 110..310)
            let bg_above_emph = px_at(x, 65);
            let p_emph = px_at(x, 75);
            assert!(
                p_emph[0] > 150 && p_emph[1] > 145 && (p_emph[0] as i32 - p_emph[2] as i32) > 40,
                "done emphasized leg had gap/low contrast at ({x}, 75): {p_emph:?}"
            );
            // Outer dark casing (2.0..2.8px from y=75, i.e., row 72) must measurably darken the map tile.
            let casing_emph = px_at(x, 72);
            assert!(
                luma(casing_emph) + 40 < luma(bg_above_emph),
                "done emphasized leg missing dark casing at ({x}, 72): casing={casing_emph:?}, bg={bg_above_emph:?}"
            );

            let bg_below_sec = px_at(x, 235);
            let p_sec = px_at(x, 225);
            assert!(
                p_sec[0] > 135 && (p_sec[0] as i32 - p_sec[2] as i32) > 35,
                "done secondary leg had gap/low contrast at ({x}, 225): {p_sec:?}"
            );
            let casing_sec = px_at(x, 223);
            assert!(
                luma(casing_sec) + 25 < luma(bg_below_sec),
                "done secondary leg missing dark casing at ({x}, 223): casing={casing_sec:?}, bg={bg_below_sec:?}"
            );
        }

        // Clipped midpoint for (250, 175) -> (412, 175) sits at x=331, y=175; check green chevron + line pixels.
        let mut green_wing_hits = 0usize;
        for yy in 171..=179 {
            for xx in 325..=335 {
                let p = px_at(xx, yy);
                if p[1] > 170 && p[1] > p[0] + 70 && p[1] > p[2] + 35 {
                    green_wing_hits += 1;
                }
            }
        }
        assert!(
            green_wing_hits >= 10,
            "expected green chevron + line pixels around clipped midpoint (331, 175), got {green_wing_hits}"
        );
    }

    #[test]
    fn radar_renders_cleanly_at_max_zoom_surface_and_underground() {
        let mut assets_inner = MockRadarAssets::new();
        // Replace UG overlay bounds with a large 2000x2000 extent (~13920x13920 dst_px at z=2.8)
        // to ensure tiny-skia scale/clip transforms work cleanly at max zoom.
        let mut maps = (*assets_inner.db.maps.get(&2).unwrap()).clone();
        maps.point_groups[0].floors[0].overlay = Some(FloorOverlayMeta {
            url: "https://act-webstatic.hoyoverse.com/ug_large.png".to_owned(),
            l_x: -1000.0,
            l_y: -1000.0,
            r_x: 1000.0,
            r_y: 1000.0,
            reflect_y: Some(true),
            ..Default::default()
        });
        let mut new_maps = BTreeMap::new();
        new_maps.insert(2, maps);
        assets_inner.db = Arc::new(MultimapDb {
            version: "4.0.0".to_owned(),
            maps: new_maps,
        });
        let assets: Arc<dyn RadarAssetSource> = Arc::new(assets_inner);

        let (x_a, _) = world_to_radar_px(0.0, 0.0, 0.0, 0.0, RADAR_ZOOM_MAX, 210.0, 150.0);
        let (x_b, _) = world_to_radar_px(3.0, 0.0, 0.0, 0.0, RADAR_ZOOM_MAX, 210.0, 150.0);
        assert!(
            (x_b - x_a).abs() >= 20.0,
            "3.0 world units apart at RADAR_ZOOM_MAX must separate by >= 20 px, got {}",
            (x_b - x_a).abs()
        );

        let ctrl = RadarMapController::new_with_offset(
            Arc::clone(&assets),
            None,
            RADAR_ZOOM_MAX + 5.0,
            gh_core::config::DEFAULT_RADAR_OPACITY,
            false,
            None,
            crate::layered::OFFSCREEN_TEST_OFFSET,
        );
        assert!(
            (ctrl.shared.lock().unwrap().zoom - RADAR_ZOOM_MAX).abs() < 1e-6,
            "RadarMapController::new must clamp zoom above RADAR_ZOOM_MAX"
        );
        ctrl.close();

        let mut renderer = HeadlessRadarRenderer::new(Arc::clone(&assets));

        let mut scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(vec![RadarPin {
                id: "1".to_owned(),
                lat: 0.0,
                lng: 3.0,
                label_id: 17,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: String::new(),
            }]),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };

        let (_, _, rgba_surface) = renderer
            .render_scene_rgba(&scene, 420, 300, RADAR_ZOOM_MAX + 5.0, false)
            .expect("surface radar render at max zoom");
        assert!(rgba_surface.as_chunks::<4>().0.iter().any(|px| px[3] > 0));

        scene.is_underground = true;
        scene.group_id = Some(10);
        scene.floor_id = Some(501);
        scene.floor_short = "B1".to_owned();
        let (_, _, rgba_ug) = renderer
            .render_scene_rgba(&scene, 420, 300, RADAR_ZOOM_MAX, false)
            .expect("underground radar render at max zoom");
        assert!(rgba_ug.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
    }

    #[test]
    fn parse_radar_pins_reads_icon_urls_and_renders_provider_and_fallback_icons() {
        let payload = serde_json::json!({
            "map_id": 2,
            "icon_urls": [
                "https://assets.yuanshen.site/icons/26.png",
                "https://game-cdn.appsample.com/gim/markers/custom_chest.png?v=3"
            ],
            "pins": [
                ["kongying:1", 0.0, 4.0, 0, null, 0, 0, 0, 0, 0, 0],
                ["appsample:2", 2.0, -4.0, 0, null, 0, 0, 0, 0, 0, "https://game-cdn.appsample.com/gim/markers/custom_chest.png?v=3"],
                ["missing:3", -2.0, 0.0, 9999, null, 0, 0, 0, 0, 0, -1]
            ]
        });
        let (mid, pins) = parse_radar_pins_payload(&payload);
        assert_eq!(mid, 2);
        assert_eq!(pins.len(), 3);
        assert_eq!(
            pins[0].icon_url.as_deref(),
            Some("https://assets.yuanshen.site/icons/26.png")
        );
        assert_eq!(
            pins[1].icon_url.as_deref(),
            Some("https://game-cdn.appsample.com/gim/markers/custom_chest.png?v=3")
        );
        assert!(pins[2].icon_url.is_none());

        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(pins),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let (w, h, rgba) = renderer
            .render_scene_rgba(&scene, 420, 300, RADAR_ZOOM_MAX, false)
            .expect("provider pin icons render");
        assert_eq!(w, 420);
        assert_eq!(h, 300);
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
    }

    fn test_placeholder() -> RadarEditPlaceholder {
        RadarEditPlaceholder {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            edit_hint: "Edit hint".to_owned(),
            status: "No position yet".to_owned(),
        }
    }

    /// Issue #8: Alt+F7 showed nothing until the tracker had a position, so first-time users
    /// (login screen, menus, pause) thought the Radar could not be moved or resized.
    #[test]
    fn edit_mode_keeps_radar_up_without_live_position() {
        let ph = test_placeholder();
        let mut live = placeholder_scene(&ph);
        live.map_id = 2;
        live.game_rect.width = 2560;

        // Edit Mode before any scene: the placeholder card, anchored to its game rect.
        match choose_radar_frame(None, false, true, Some(&ph)) {
            RadarFrame::Placeholder(scene, status) => {
                assert_eq!(scene.game_rect, ph.game_rect);
                assert_eq!(scene.map_id, PLACEHOLDER_MAP_ID);
                assert_eq!(scene.edit_hint, ph.edit_hint);
                assert_eq!(status, ph.status);
            }
            other => panic!("expected placeholder, got {other:?}"),
        }
        // Edit Mode with a stale scene (menu opened after playing): keep the last map.
        assert!(matches!(
            choose_radar_frame(Some(&live), false, true, Some(&ph)),
            RadarFrame::Live(ref s) if s.map_id == 2
        ));
        // Outside Edit Mode only a fresh scene shows; the placeholder never does.
        assert!(matches!(choose_radar_frame(None, false, false, Some(&ph)), RadarFrame::Hide));
        assert!(matches!(choose_radar_frame(Some(&live), false, false, Some(&ph)), RadarFrame::Hide));
        assert!(matches!(choose_radar_frame(Some(&live), true, false, None), RadarFrame::Live(_)));
        assert!(matches!(choose_radar_frame(None, false, true, None), RadarFrame::Hide));

        // A drag on the placeholder is saved against the placeholder's game window.
        assert_eq!(layout_anchor_rect(None, Some(&ph)), Some(ph.game_rect));
        assert_eq!(layout_anchor_rect(Some(&live), Some(&ph)), Some(live.game_rect));
        assert_eq!(layout_anchor_rect(None, None), None);
    }

    #[test]
    fn radar_edit_mode_times_out_like_mini_hud() {
        let limit = Duration::from_secs_f64(crate::nav_hud::EDIT_TIMEOUT_S);
        assert!(!radar_edit_timed_out(true, limit - Duration::from_secs(1)));
        assert!(radar_edit_timed_out(true, limit + Duration::from_secs(1)));
        assert!(!radar_edit_timed_out(false, limit * 10));
    }

    /// Component check on a real offscreen window: Edit Mode with no scene presents the
    /// placeholder, the tracker's per-tick hide requests do not take it down, and leaving Edit
    /// Mode hides it.
    #[test]
    fn radar_controller_edit_placeholder_survives_hide_requests() {
        let assets = Arc::new(MockRadarAssets::new());
        let ctrl = RadarMapController::new_with_offset(
            assets,
            None,
            DEFAULT_RADAR_ZOOM,
            gh_core::config::DEFAULT_RADAR_OPACITY,
            false,
            None,
            crate::layered::OFFSCREEN_TEST_OFFSET,
        );
        assert!(ctrl.is_running());
        assert!(!ctrl.has_live_scene());

        ctrl.set_edit_placeholder(Some(test_placeholder()));
        ctrl.set_edit_mode(true);
        assert!(
            ctrl.host.wait_until_state(Duration::from_secs(15), || ctrl.is_visible()),
            "Edit Mode without a scene must present the placeholder card"
        );

        ctrl.hide();
        assert!(
            !ctrl
                .host
                .wait_until_state(Duration::from_millis(400), || !ctrl.is_visible()),
            "a hide request in Edit Mode must not take the Radar down"
        );

        ctrl.set_edit_mode(false);
        assert!(
            ctrl.host.wait_until_state(Duration::from_secs(15), || !ctrl.is_visible()),
            "leaving Edit Mode without a scene must hide the Radar"
        );
        ctrl.close();
        assert!(!ctrl.is_running());
    }

    #[test]
    fn stale_wm_app_radar_edit_wparam_does_not_clobber_edit_mode() {
        let assets = Arc::new(MockRadarAssets::new());
        let ctrl = RadarMapController::new_with_offset(
            assets,
            None,
            DEFAULT_RADAR_ZOOM,
            gh_core::config::DEFAULT_RADAR_OPACITY,
            false,
            None,
            crate::layered::OFFSCREEN_TEST_OFFSET,
        );
        assert!(ctrl.is_running());

        ctrl.set_edit_mode(true);
        ctrl.set_edit_mode(false);
        assert!(ctrl.host.post_message(WM_APP_RADAR_EDIT, 1, 0));

        let before = ctrl.host.wda_refresh_count();
        assert!(ctrl.host.set_capture_visible(false));
        assert!(
            ctrl.host
                .wait_until_state(Duration::from_secs(5), || ctrl.host.wda_refresh_count() > before),
            "FIFO barrier message should be processed on the radar UI thread"
        );
        assert!(
            !ctrl.is_edit_mode(),
            "stale WM_APP_RADAR_EDIT(1) must not re-enable shared edit_mode"
        );
        assert!(
            !ctrl.host.is_edit_mode(),
            "stale WM_APP_RADAR_EDIT(1) must not re-enable host edit_mode"
        );

        ctrl.close();
        assert!(!ctrl.is_running());
    }

    const OFFSCREEN_GAME: RectI32 = RectI32 {
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
    };

    fn offscreen_scene(world_x: f64, world_y: f64) -> RadarScene {
        RadarScene {
            game_rect: OFFSCREEN_GAME,
            map_id: 2,
            view_generation: 0,
            world_x,
            world_y,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(45.0),
            camera_heading: Some(60.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(vec![RadarPin {
                id: "p1".to_owned(),
                lat: world_y + 20.0,
                lng: world_x + 10.0,
                label_id: 17,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: String::new(),
            }]),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        }
    }

    fn headless_radar(rel: Option<[f64; 4]>, opacity: f64) -> RadarMapController {
        RadarMapController::new_headless(Arc::new(MockRadarAssets::new()), rel, 0.24, opacity)
    }

    #[test]
    fn headless_radar_draws_where_its_window_would_and_keeps_the_lease_on_the_callers_clock() {
        let rel = [0.0059, 0.5556, 0.216, 0.3861];
        let ctrl = headless_radar(Some(rel), 0.6);
        let mut off = ctrl.offscreen();
        assert!(
            ctrl.render_offscreen(&mut off, 0.0).is_none(),
            "nothing to draw before a scene"
        );

        ctrl.update(offscreen_scene(100.0, -50.0));
        assert!(
            !ctrl.is_running() && ctrl.raw_hwnd().is_none(),
            "a headless Radar must not open a window"
        );
        let frame = ctrl
            .render_offscreen(&mut off, 10.0)
            .expect("a fresh scene draws");
        let want = resolve_radar_rect(OFFSCREEN_GAME, Some(rel), Some((0, 0, 1280, 720)));
        assert_eq!(
            (frame.x, frame.y, frame.width as i32, frame.height as i32),
            (want.x, want.y, want.width, want.height)
        );
        assert_eq!(
            frame.alpha, 153,
            "the window shows the Radar at its opacity, 0.6 × 255"
        );
        assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
        assert!(frame.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));

        // The window drops a scene RADAR_LEASE_MS (0.4 s) after the last update; here that time
        // is the caller's, not the wall clock's.
        assert!(ctrl.render_offscreen(&mut off, 10.35).is_some());
        assert!(ctrl.render_offscreen(&mut off, 10.45).is_none());
        ctrl.update(offscreen_scene(100.0, -50.0));
        assert!(ctrl.render_offscreen(&mut off, 10.5).is_some());
        ctrl.hide();
        assert!(
            ctrl.render_offscreen(&mut off, 10.55).is_none(),
            "hide() takes the Radar down at once"
        );
        ctrl.close();
    }

    #[test]
    fn offscreen_radar_glides_by_the_callers_time_step_and_snaps_teleports() {
        // One step of `dt` seconds after a 4 m move: how far the drawn centre gets.
        let glide = |dt: f64| {
            let ctrl = headless_radar(None, 0.94);
            let mut off = ctrl.offscreen();
            ctrl.update(offscreen_scene(100.0, -50.0));
            ctrl.render_offscreen(&mut off, 1.0).unwrap();
            assert_eq!(
                off.renderer.ui.smooth_wx,
                Some(100.0),
                "the first scene snaps"
            );
            ctrl.update(offscreen_scene(104.0, -50.0));
            ctrl.render_offscreen(&mut off, 1.0 + dt).unwrap();
            let moved = off.renderer.ui.smooth_wx.unwrap() - 100.0;
            (ctrl, off, moved)
        };
        let (_, _, short_step) = glide(0.01);
        let (ctrl, mut off, long_step) = glide(0.05);
        assert!(
            0.0 < short_step && short_step < long_step && long_step < 4.0,
            "a 50 ms step glides further than a 10 ms one, and neither jumps: {short_step} vs {long_step}"
        );

        for i in 2..40 {
            ctrl.update(offscreen_scene(104.0, -50.0));
            ctrl.render_offscreen(&mut off, 1.0 + 0.05 * i as f64)
                .unwrap();
        }
        // It stops inside the 0.22 px dead band that keeps pins still.
        let settled = off.renderer.ui.smooth_wx.unwrap();
        let err_px = (settled - 104.0).abs() * 2f64.powf(0.24);
        assert!(
            err_px < 0.22,
            "settles on the scene: {settled} ({err_px} px off)"
        );

        let far = 104.0 + TELEPORT_SNAP_M + 1.0;
        ctrl.update(offscreen_scene(far, -50.0));
        ctrl.render_offscreen(&mut off, 3.05).unwrap();
        assert_eq!(
            off.renderer.ui.smooth_wx,
            Some(far),
            "a teleport snaps instead of gliding"
        );
    }

    #[test]
    fn radar_icon_lru_oversized_decode_and_waypoint_fallback_prevent_blank_pins() {
        // 1. Icon LRU must hold >64 distinct category icons without thrashing (user with many categories).
        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let many_pins: Vec<RadarPin> = (1..=80)
            .map(|lid| RadarPin {
                id: format!("cat_{lid}"),
                lat: (lid as f64 - 40.0) * 0.5,
                lng: ((lid % 10) as f64 - 5.0) * 1.5,
                label_id: lid,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: String::new(),
            })
            .collect();
        let scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(many_pins),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let _ = renderer
            .render_scene_rgba(&scene, 420, 300, RADAR_ZOOM_MAX, false)
            .expect("render 80 distinct category icons");
        {
            let bank = renderer.ui.bank.lock().unwrap();
            assert!(
                bank.icons.entries.len() >= 80,
                "icon LRU must retain >= 80 distinct category icons without eviction, got {}",
                bank.icons.entries.len()
            );
        }

        // 2. Oversized 1200x1200 icon PNG must still decode into a circular pixmap.
        let big_rgba = RgbaImage::from_pixel(1200, 1200, Rgba([240, 180, 60, 255]));
        let mut big_buf = Cursor::new(Vec::new());
        big_rgba.write_to(&mut big_buf, ImageFormat::Png).unwrap();
        assert!(
            decode_circular_category_icon(&big_buf.into_inner()).is_some(),
            "1200x1200 cached icon must decode instead of returning None (blank pin)"
        );

        // 3. draw_hoyolab_marker with icon_pm = None (e.g. waypoint whose icon hasn't loaded yet)
        //    must still render a visible center glyph rather than a blank dark circle.
        let mut pm_plain = Pixmap::new(64, 64).unwrap();
        let empty_sprites = HashMap::new();
        draw_hoyolab_marker(
            &mut pm_plain,
            32.0,
            32.0,
            1.0,
            None,
            &empty_sprites,
            false,
            false,
            0,
            0,
            None,
            1.0,
            None,
        );
        // Sample the center pixel (32, 32) directly on the world anchor:
        // The dark medallion fill is RGBA(36, 43, 58, 235); a fallback glyph must be brighter.
        let idx = (32 * 64 + 32) * 4;
        let center_px = &pm_plain.data()[idx..idx + 4];
        let luma = (center_px[0] as u32 + center_px[1] as u32 + center_px[2] as u32) / 3;
        assert!(
            luma > 90,
            "draw_hoyolab_marker(icon_pm=None) must draw a visible fallback glyph at pin head center, got rgba={center_px:?} (luma={luma})"
        );
    }

    #[test]
    fn locked_marker_is_visually_distinct_from_unlocked_closest_marker() {
        let is_vivid_gold = |px: &[u8]| px[0] > 220 && px[1] > 180 && px[2] < 120 && px[3] > 200;
        let count_gold = |data: &[u8], w: i32, h: i32, x0: i32, x1: i32, y0: i32, y1: i32| -> usize {
            let mut hits = 0usize;
            for y in y0.max(0)..y1.min(h) {
                for x in x0.max(0)..x1.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    if is_vivid_gold(&data[i..i + 4]) {
                        hits += 1;
                    }
                }
            }
            hits
        };

        let mk_circular = |rgba: [u8; 4]| {
            let mut buf = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(48, 48, Rgba(rgba)))
                .write_to(&mut buf, ImageFormat::Png)
                .unwrap();
            decode_circular_category_icon(&buf.into_inner()).expect("decode circular icon")
        };

        // 1. Direct `draw_hoyolab_marker` comparison using non-gold sprites/icons so gold pixels
        //    strictly trace the new locked-target reticle and padlock crown.
        let cyan_ico = mk_circular([56, 189, 248, 255]);
        let slate_sprite = mk_circular([44, 51, 66, 255]);
        let white_sprite = mk_circular([244, 239, 232, 255]);
        let mut sprites = HashMap::new();
        for &kind in MarkerUiKind::ALL {
            sprites.insert(kind, Arc::clone(&slate_sprite));
        }
        sprites.insert(MarkerUiKind::SelectedFrame, Arc::clone(&white_sprite));

        let (sx, sy, u) = (48.0f32, 48.0f32, 1.0f32);
        let head_cy = sy;

        let mut pm_auto = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut pm_auto,
            sx,
            sy,
            u,
            Some(&cyan_ico),
            &sprites,
            true,
            false,
            0,
            0,
            None,
            1.0,
            None,
        );

        let mut pm_locked = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut pm_locked,
            sx,
            sy,
            u,
            Some(&cyan_ico),
            &sprites,
            true,
            true,
            0,
            0,
            None,
            1.0,
            None,
        );

        assert_ne!(pm_auto.data(), pm_locked.data());

        let crown_cy = (head_cy - 17.5 * u).round() as i32;
        let auto_crown_gold = count_gold(pm_auto.data(), 96, 96, 40, 56, crown_cy - 8, crown_cy + 8);
        let locked_crown_gold =
            count_gold(pm_locked.data(), 96, 96, 40, 56, crown_cy - 8, crown_cy + 8);
        assert_eq!(
            auto_crown_gold, 0,
            "unlocked marker must have 0 gold pixels in crown region"
        );
        assert!(
            locked_crown_gold >= 20,
            "locked marker must draw gold padlock crown badge (got {locked_crown_gold})"
        );

        let tl_x = (sx - 21.5 * u).floor() as i32;
        let tl_y = (head_cy - 21.5 * u).floor() as i32;
        let locked_tl_corner_gold = count_gold(pm_locked.data(), 96, 96, tl_x, tl_x + 12, tl_y, tl_y + 12);
        assert!(
            locked_tl_corner_gold >= 10,
            "locked marker must draw gold top-left corner reticle (got {locked_tl_corner_gold})"
        );

        // 2. End-to-end `HeadlessRadarRenderer::render_scene` with `is_route_stop = false`
        struct BluePinAssets {
            base: MockRadarAssets,
            blue_icon_png: Vec<u8>,
        }
        impl RadarAssetSource for BluePinAssets {
            fn maps_db(&self) -> Arc<MultimapDb> {
                self.base.maps_db()
            }
            fn tile_generation(&self) -> u64 {
                self.base.tile_generation()
            }
            fn icon_generation(&self) -> u64 {
                self.base.icon_generation()
            }
            fn get_color_tile_bytes(&self, m: i32, z: i32, tx: i32, ty: i32) -> Option<Vec<u8>> {
                self.base.get_color_tile_bytes(m, z, tx, ty)
            }
            fn prefetch_color_tiles_async(&self, _m: i32, _tiles: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, m: i32, g: i32, f: i32) -> Option<Vec<u8>> {
                self.base.get_ug_overlay_bytes(m, g, f)
            }
            fn get_icon_bytes_or_request(&self, _m: i32, _lid: i32) -> Option<Vec<u8>> {
                Some(self.blue_icon_png.clone())
            }
            fn get_icon_url_bytes_or_request(&self, _url: &str) -> Option<Vec<u8>> {
                None
            }
            fn get_marker_ui_asset_or_request(&self, _key: &str) -> Option<Vec<u8>> {
                None
            }
        }

        let mut blue_buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([60, 140, 220, 255])))
            .write_to(&mut blue_buf, ImageFormat::Png)
            .unwrap();
        let assets: Arc<dyn RadarAssetSource> = Arc::new(BluePinAssets {
            base: MockRadarAssets::new(),
            blue_icon_png: blue_buf.into_inner(),
        });
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let pin = RadarPin {
            id: "777".to_owned(),
            lat: -45.0,
            lng: 120.0,
            label_id: 17,
            icon_url: None,
            floor_id: None,
            marked: false,
            is_underground: false,
            icon_sign: 0,
            z_level: 0,
            category: String::new(),
        };
        let make_scene = |locked: bool| RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 100.0,
            world_y: -50.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(vec![pin.clone()]),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: Some(RadarTargetHint {
                id: "777".to_owned(),
                lat: -45.0,
                lng: 120.0,
                is_locked: locked,
                is_underground: false,
                floor_id: None,
                is_route_stop: false,
                accent: None,
            }),
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };

        let (w, h, rgba_auto) = renderer
            .render_scene_rgba(&make_scene(false), 320, 240, 0.0, false)
            .expect("render auto scene");
        let rgba_auto = rgba_auto.to_vec();
        let (w2, h2, rgba_locked) = renderer
            .render_scene_rgba(&make_scene(true), 320, 240, 0.0, false)
            .expect("render locked scene");
        assert_eq!(
            (w, h),
            (w2, h2)
        );
        assert_ne!(rgba_auto, rgba_locked);

        let (tx, ty) = world_to_radar_px(
            pin.lng,
            pin.lat,
            100.0,
            -50.0,
            DEFAULT_RADAR_ZOOM,
            w as f32 * 0.5,
            h as f32 * 0.5,
        );
        let box_x0 = (tx - 26.0).floor() as i32;
        let box_x1 = (tx + 26.0).ceil() as i32;
        let box_y0 = (ty - 28.0).floor() as i32;
        let box_y1 = (ty + 28.0).ceil() as i32;
        let scene_auto_gold = count_gold(&rgba_auto, w as i32, h as i32, box_x0, box_x1, box_y0, box_y1);
        let scene_locked_gold =
            count_gold(rgba_locked, w as i32, h as i32, box_x0, box_x1, box_y0, box_y1);
        assert_eq!(
            scene_auto_gold, 0,
            "unlocked target in RadarScene should have 0 vivid gold pixels (got {scene_auto_gold})"
        );
        assert!(
            scene_locked_gold >= 30,
            "locked target in RadarScene must draw vivid gold halo/reticle/padlock (got {scene_locked_gold})"
        );
    }

    #[test]
    fn resolve_floor_vertical_rel_matches_surface_same_group_and_cross_group() {
        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                priority: 1,
                point_groups: vec![
                    PointGroupEntry {
                        id: 239,
                        map_id: 2,
                        name: "Crystal-Tree Grotto".to_owned(),
                        g_floor_name: "G".to_owned(),
                        default_floor_index: 0,
                        floors: vec![
                            FloorEntry {
                                id: 354,
                                floor_name: "Rift".to_owned(),
                                floor_name_short: "B1".to_owned(),
                                index: 0,
                                ..Default::default()
                            },
                            FloorEntry {
                                id: 356,
                                floor_name: "Crystal-Tree Grotto".to_owned(),
                                floor_name_short: "B2".to_owned(),
                                index: 1,
                                ..Default::default()
                            },
                            FloorEntry {
                                id: 357,
                                floor_name: "Waterway".to_owned(),
                                floor_name_short: "B3".to_owned(),
                                index: 2,
                                ..Default::default()
                            },
                        ],
                    },
                    PointGroupEntry {
                        id: 243,
                        map_id: 2,
                        name: "Other Cave".to_owned(),
                        g_floor_name: "G".to_owned(),
                        default_floor_index: 0,
                        floors: vec![
                            FloorEntry {
                                id: 364,
                                floor_name: "Upper".to_owned(),
                                floor_name_short: "L1".to_owned(),
                                index: 0,
                                ..Default::default()
                            },
                            FloorEntry {
                                id: 363,
                                floor_name: "Lower".to_owned(),
                                floor_name_short: "L2".to_owned(),
                                index: 1,
                                ..Default::default()
                            },
                        ],
                    },
                ],
                ..Default::default()
            },
        );
        // Map 37 style: floors[0] has short "B3" (F3, highest) while floors[2] has short "B1" (F1, lowest).
        maps.insert(
            37,
            MapMeta {
                id: 37,
                name: "Temple".to_owned(),
                priority: 1,
                point_groups: vec![PointGroupEntry {
                    id: 203,
                    map_id: 37,
                    name: "Avyakta Chamber".to_owned(),
                    g_floor_name: "G".to_owned(),
                    default_floor_index: 0,
                    floors: vec![
                        FloorEntry {
                            id: 294,
                            floor_name: "F3".to_owned(),
                            floor_name_short: "B3".to_owned(),
                            index: 0,
                            ..Default::default()
                        },
                        FloorEntry {
                            id: 293,
                            floor_name: "F2".to_owned(),
                            floor_name_short: "B2".to_owned(),
                            index: 1,
                            ..Default::default()
                        },
                        FloorEntry {
                            id: 292,
                            floor_name: "F1".to_owned(),
                            floor_name_short: "B1".to_owned(),
                            index: 2,
                            ..Default::default()
                        },
                    ],
                }],
                ..Default::default()
            },
        );
        let db = MultimapDb {
            version: "4.0.0".to_owned(),
            maps,
        };
        let meta2 = build_floor_vertical_meta(&db, 2);
        let meta37 = build_floor_vertical_meta(&db, 37);

        // Surface <-> Underground
        assert_eq!(
            resolve_floor_vertical_rel(false, None, true, Some("354"), &meta2),
            Some(FloorVerticalRel::Below)
        );
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(356), false, None, &meta2),
            Some(FloorVerticalRel::Above)
        );
        // Surface vs layerless underground pin -> None (same floor)
        assert_eq!(
            resolve_floor_vertical_rel(false, None, true, None, &meta2),
            None
        );
        // Same floor -> None
        assert_eq!(
            resolve_floor_vertical_rel(false, None, false, None, &meta2),
            None
        );
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(356), true, Some("356"), &meta2),
            None
        );
        // Same group: B3 (357) -> B2 (356) is Above; B1 (354) -> B3 (357) is Below
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(357), true, Some("356"), &meta2),
            Some(FloorVerticalRel::Above)
        );
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(354), true, Some("357"), &meta2),
            Some(FloorVerticalRel::Below)
        );
        // Cross-group -> Different
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(356), true, Some("364"), &meta2),
            Some(FloorVerticalRel::Different)
        );
        // Map 37 inverted short labels: index 0 (294 / F3) is ABOVE index 2 (292 / F1)
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(292), true, Some("294"), &meta37),
            Some(FloorVerticalRel::Above)
        );
        assert_eq!(
            resolve_floor_vertical_rel(true, Some(294), true, Some("292"), &meta37),
            Some(FloorVerticalRel::Below)
        );
    }

    #[test]
    fn radar_renders_distinct_top_right_vertical_floor_badges() {
        struct BluePinAssets {
            base: MockRadarAssets,
            blue_icon_png: Vec<u8>,
        }
        impl RadarAssetSource for BluePinAssets {
            fn maps_db(&self) -> Arc<MultimapDb> {
                self.base.maps_db()
            }
            fn tile_generation(&self) -> u64 {
                self.base.tile_generation()
            }
            fn icon_generation(&self) -> u64 {
                self.base.icon_generation()
            }
            fn get_color_tile_bytes(&self, m: i32, z: i32, tx: i32, ty: i32) -> Option<Vec<u8>> {
                self.base.get_color_tile_bytes(m, z, tx, ty)
            }
            fn prefetch_color_tiles_async(&self, _m: i32, _tiles: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, m: i32, g: i32, f: i32) -> Option<Vec<u8>> {
                self.base.get_ug_overlay_bytes(m, g, f)
            }
            fn get_icon_bytes_or_request(&self, _m: i32, _lid: i32) -> Option<Vec<u8>> {
                Some(self.blue_icon_png.clone())
            }
            fn get_icon_url_bytes_or_request(&self, _url: &str) -> Option<Vec<u8>> {
                None
            }
            fn get_marker_ui_asset_or_request(&self, _key: &str) -> Option<Vec<u8>> {
                None
            }
        }

        let mut base = MockRadarAssets::new();
        if let Some(m2) = Arc::get_mut(&mut base.db).and_then(|db| db.maps.get_mut(&2)) {
            m2.point_groups[0].floors.push(FloorEntry {
                id: 502,
                floor_name: "B2".to_owned(),
                floor_name_en: None,
                floor_name_short: "B2".to_owned(),
                overlay: None,
                index: 1,
            });
        }
        let mut blue_buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([60, 140, 220, 255])))
            .write_to(&mut blue_buf, ImageFormat::Png)
            .unwrap();
        let assets: Arc<dyn RadarAssetSource> = Arc::new(BluePinAssets {
            base,
            blue_icon_png: blue_buf.into_inner(),
        });
        let mut renderer = HeadlessRadarRenderer::new(assets);
        let mk_scene = |player_ug: bool, player_fid: Option<i32>, pin: RadarPin, target_locked: bool| {
            let tid = pin.id.clone();
            let t_ug = pin.is_underground;
            let t_fid = pin.floor_id.clone();
            RadarScene {
                game_rect: RectI32 {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                map_id: 2,
                view_generation: 0,
                world_x: 0.0,
                world_y: 0.0,
                vx: 0.0,
                vy: 0.0,
                body_heading: Some(0.0),
                camera_heading: Some(0.0),
                is_underground: player_ug,
                group_id: if player_ug { Some(10) } else { None },
                floor_id: player_fid,
                floor_short: String::new(),
                pins: Arc::new(vec![pin]),
                excluded_ids: Arc::new(HashSet::new()),
                focus_keys: Arc::new(HashSet::new()),
                target: target_locked.then_some(RadarTargetHint {
                    id: tid,
                    lat: 0.0,
                    lng: 40.0,
                    is_locked: true,
                    is_underground: t_ug,
                    floor_id: t_fid,
                    is_route_stop: false,
                    accent: None,
                }),
                route_anchor: None,
                route_legs: Arc::new(Vec::new()),
                streamer: None,
                capture_visible: false,
                edit_hint: String::new(),
            }
        };

        let pin_surface = RadarPin {
            id: "p_surf".to_owned(),
            lat: 0.0,
            lng: 40.0,
            label_id: 17,
            icon_url: None,
            floor_id: None,
            marked: false,
            is_underground: false,
            icon_sign: 0,
            z_level: 0,
            category: String::new(),
        };
        let mut pin_b2 = pin_surface.clone();
        pin_b2.id = "p_b2".to_owned();
        pin_b2.is_underground = true;
        pin_b2.floor_id = Some("502".to_owned());

        let (w, h, rgba_same) = renderer
            .render_scene_rgba(&mk_scene(false, None, pin_surface.clone(), false), 320, 240, 0.0, false)
            .expect("render same");
        let rgba_same = rgba_same.to_vec();
        let (_, _, rgba_above) = renderer
            .render_scene_rgba(&mk_scene(true, Some(501), pin_surface.clone(), false), 320, 240, 0.0, false)
            .expect("render above");
        let rgba_above = rgba_above.to_vec();
        let (_, _, rgba_below) = renderer
            .render_scene_rgba(&mk_scene(true, Some(501), pin_b2.clone(), false), 320, 240, 0.0, false)
            .expect("render below");
        let rgba_below = rgba_below.to_vec();
        let (_, _, rgba_locked_below) = renderer
            .render_scene_rgba(&mk_scene(true, Some(501), pin_b2.clone(), true), 320, 240, 0.0, false)
            .expect("render locked below");
        let rgba_locked_below = rgba_locked_below.to_vec();

        assert_ne!(rgba_same, rgba_above);
        assert_ne!(rgba_same, rgba_below);
        assert_ne!(rgba_above, rgba_below);

        let count_color = |data: &[u8], pred: fn(&[u8]) -> bool, x0: i32, x1: i32, y0: i32, y1: i32| -> usize {
            let mut n = 0usize;
            for y in y0.max(0)..y1.min(h as i32) {
                for x in x0.max(0)..x1.min(w as i32) {
                    let i = ((y * w as i32 + x) * 4) as usize;
                    if pred(&data[i..i + 4]) {
                        n += 1;
                    }
                }
            }
            n
        };
        let is_emerald = |px: &[u8]| (px[1] as u16) > (px[0] as u16 + 70) && (px[1] as u16) > (px[2] as u16 + 40) && px[1] >= 180 && px[3] > 200;
        let is_coral = |px: &[u8]| (px[0] as u16) > (px[2] as u16 + 85) && (px[0] as u16) > (px[1] as u16 + 45) && px[0] >= 140 && px[3] > 200;
        let is_gold = |px: &[u8]| px[0] > 220 && px[1] > 180 && px[2] < 120 && px[3] > 200;

        let (px_x, px_y) = world_to_radar_px(
            40.0,
            0.0,
            0.0,
            0.0,
            0.0,
            w as f32 * 0.5,
            h as f32 * 0.5,
        );
        let tr_x0 = (px_x + 2.0).floor() as i32;
        let tr_x1 = (px_x + 22.0).ceil() as i32;
        let tr_y0 = (px_y - 22.0).floor() as i32;
        let tr_y1 = (px_y + 2.0).ceil() as i32;

        let above_emerald = count_color(&rgba_above, is_emerald, tr_x0, tr_x1, tr_y0, tr_y1);
        let same_emerald = count_color(&rgba_same, is_emerald, tr_x0, tr_x1, tr_y0, tr_y1);
        assert!(above_emerald > same_emerald + 12, "above badge emerald={above_emerald} vs same={same_emerald}");

        let below_coral = count_color(&rgba_below, is_coral, tr_x0, tr_x1, tr_y0, tr_y1);
        let same_coral = count_color(&rgba_same, is_coral, tr_x0, tr_x1, tr_y0, tr_y1);
        assert!(below_coral > same_coral + 12, "below badge coral={below_coral} vs same={same_coral}");

        // Locked + Below draws BOTH top-center gold padlock crown and top-right coral badge without collision.
        let crown_gold = count_color(
            &rgba_locked_below,
            is_gold,
            (px_x - 8.0).floor() as i32,
            (px_x + 8.0).ceil() as i32,
            (px_y - 26.0).floor() as i32,
            (px_y - 8.0).ceil() as i32,
        );
        let locked_coral = count_color(&rgba_locked_below, is_coral, tr_x0, tr_x1, tr_y0, tr_y1);
        assert!(crown_gold >= 12, "expected gold padlock crown at top-center, got {crown_gold}");
        assert!(locked_coral >= 12, "expected coral ▼ badge at top-right while locked, got {locked_coral}");
    }

    #[test]
    fn marker_is_centered_directly_on_world_anchor_without_teardrop_north_offset() {
        let sprites = HashMap::new();
        let (sx, sy, u) = (48.0f32, 48.0f32, 1.0f32);

        let mut pm_unselected = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut pm_unselected,
            sx,
            sy,
            u,
            None,
            &sprites,
            false,
            false,
            0,
            0,
            None,
            1.0,
            None,
        );
        let data_u = pm_unselected.data();
        let mut north_opaque = 0usize;
        let mut south_opaque = 0usize;
        for y in 32..=47 {
            for x in 0..96 {
                let i = ((y * 96 + x) * 4) as usize;
                if data_u[i + 3] > 0 {
                    north_opaque += 1;
                }
            }
        }
        for y in 48..=63 {
            for x in 0..96 {
                let i = ((y * 96 + x) * 4) as usize;
                if data_u[i + 3] > 0 {
                    south_opaque += 1;
                }
            }
        }
        assert!(north_opaque > 200 && south_opaque > 200);
        assert!(
            north_opaque.abs_diff(south_opaque) <= 16,
            "marker must be vertically symmetric around y=48 (north={north_opaque}, south={south_opaque})"
        );
        let elevated_top_opaque = (0..24)
            .flat_map(|y| (0..96).map(move |x| (y * 96 + x) * 4))
            .filter(|&i| data_u[i + 3] > 0)
            .count();
        assert_eq!(
            elevated_top_opaque, 0,
            "unselected center-anchored marker must have zero pixels in elevated teardrop band y<24"
        );

        let is_vivid_gold = |px: &[u8]| px[0] > 220 && px[1] > 180 && px[2] < 120 && px[3] > 200;

        let mut pm_auto = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut pm_auto,
            sx,
            sy,
            u,
            None,
            &sprites,
            true,
            false,
            0,
            0,
            None,
            1.0,
            None,
        );
        let auto_gold = pm_auto
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| is_vivid_gold(*px))
            .count();
        assert_eq!(auto_gold, 0, "unlocked selected marker must emit 0 vivid gold pixels");

        let mut pm_locked = Pixmap::new(96, 96).unwrap();
        draw_hoyolab_marker(
            &mut pm_locked,
            sx,
            sy,
            u,
            None,
            &sprites,
            true,
            true,
            0,
            0,
            None,
            1.0,
            None,
        );
        let locked_gold = pm_locked
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| is_vivid_gold(*px))
            .count();
        assert!(
            locked_gold >= 30,
            "locked selected marker must emit vivid gold reticle/crown pixels, got {locked_gold}"
        );
    }

    #[test]
    fn radar_headless_reuses_map_meta_and_micro_badge_caches() {
        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut r = HeadlessRadarRenderer::new(assets);
        let mut scene = RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 100.0,
            world_y: 120.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(45.0),
            camera_heading: Some(45.0),
            is_underground: true,
            group_id: Some(1),
            floor_id: Some(10),
            floor_short: "B1".to_owned(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };

        let sig1 = frame_render_signature(
            320,
            260,
            &scene,
            scene.world_x,
            scene.world_y,
            45.0,
            45.0,
            DEFAULT_RADAR_ZOOM,
            false,
            None,
            1,
            1,
        );
        let _ = r
            .render_scene(&scene, 320, 260, DEFAULT_RADAR_ZOOM, false)
            .expect("first render");
        let meta_ptr_1 = Arc::as_ptr(r.ui.cached_map_meta.as_ref().expect("map meta cached"));
        let n_ptr_1 = r
            .ui
            .n_badge_cache
            .as_ref()
            .expect("n badge cached")
            .1
            .data()
            .as_ptr();
        let pill_ptr_1 = r
            .ui
            .floor_pill_cache
            .as_ref()
            .expect("floor pill cached")
            .1
            .data()
            .as_ptr();

        // Identical scene and floor_short: signature, Arc<CachedMapMeta>, and both micro-badge buffers stay reused.
        let sig2 = frame_render_signature(
            320,
            260,
            &scene,
            scene.world_x,
            scene.world_y,
            45.0,
            45.0,
            DEFAULT_RADAR_ZOOM,
            false,
            None,
            1,
            1,
        );
        assert_eq!(sig1, sig2);
        let _ = r
            .render_scene(&scene, 320, 260, DEFAULT_RADAR_ZOOM, false)
            .expect("second render");
        let meta_ptr_2 = Arc::as_ptr(r.ui.cached_map_meta.as_ref().expect("map meta still cached"));
        let n_ptr_2 = r.ui.n_badge_cache.as_ref().unwrap().1.data().as_ptr();
        let pill_ptr_2 = r.ui.floor_pill_cache.as_ref().unwrap().1.data().as_ptr();
        assert!(std::ptr::eq(meta_ptr_1, meta_ptr_2));
        assert!(std::ptr::eq(n_ptr_1, n_ptr_2));
        assert!(std::ptr::eq(pill_ptr_1, pill_ptr_2));

        // Changing floor_short updates signature and floor pill cache while keeping map_meta and N badge cached.
        scene.floor_short = "B2".to_owned();
        let sig3 = frame_render_signature(
            320,
            260,
            &scene,
            scene.world_x,
            scene.world_y,
            45.0,
            45.0,
            DEFAULT_RADAR_ZOOM,
            false,
            None,
            1,
            1,
        );
        assert_ne!(sig1, sig3);
        let _ = r
            .render_scene(&scene, 320, 260, DEFAULT_RADAR_ZOOM, false)
            .expect("third render");
        assert!(std::ptr::eq(
            meta_ptr_1,
            Arc::as_ptr(r.ui.cached_map_meta.as_ref().unwrap())
        ));
        assert!(std::ptr::eq(
            n_ptr_1,
            r.ui.n_badge_cache.as_ref().unwrap().1.data().as_ptr()
        ));
        assert_eq!(r.ui.floor_pill_cache.as_ref().unwrap().0, "B2");
    }

    #[test]
    fn underground_overlay_screen_box_matches_scaled_projection() {
        let rec = FloorOverlayRecord {
            map_id: 2,
            group_id: 1,
            floor_id: 10,
            floor_index: 0,
            floor_short: "B1".to_owned(),
            floor_name: "B1".to_owned(),
            overlay: gh_core::multimap::FloorOverlayMeta {
                url: "https://example.invalid/ov.png".to_owned(),
                l_x: -100.0,
                r_x: 100.0,
                l_y: -80.0,
                r_y: 80.0,
                reflect_y: Some(true),
                ..Default::default()
            },
            lx: -100.0,
            rx: 100.0,
            ly: -80.0,
            ry: 80.0,
        };
        let zoom = 0.37f64;
        let a = underground_overlay_screen_box(&rec, 12.5, -7.25, zoom, 160.0, 130.0);
        let b = underground_overlay_screen_box_scaled(
            &rec,
            12.5,
            -7.25,
            2f64.powf(zoom),
            160.0,
            130.0,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn focus_keys_dim_unstarred_pins_while_keeping_starred_and_target_opaque() {
        let payload = serde_json::json!({
            "map_id": 2,
            "names": ["Anemoculus", "Common Chest"],
            "categories": ["Oculus", "Chest"],
            "pins": [
                ["p_star", 0.0, 20.0, 5, null, 0, 0, 0, 0, 0, -1, 0],
                ["p_dim", 0.0, -20.0, 17, null, 0, 1, 0, 0, 0, -1, 1]
            ]
        });
        let (_, pins) = parse_radar_pins_payload(&payload);
        assert_eq!(pins[0].category, "Oculus");
        assert_eq!(pins[1].category, "Chest");

        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut r = HeadlessRadarRenderer::new(assets);
        let base_scene = |focus_keys: HashSet<String>| RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: String::new(),
            pins: Arc::new(pins.clone()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(focus_keys),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };

        let mut focus = HashSet::new();
        focus.insert("id:5".to_owned());
        let (_, _, rgba_all) = r
            .render_scene_rgba(&base_scene(HashSet::new()), 320, 240, 0.0, false)
            .expect("render unfiltered");
        let rgba_all = rgba_all.to_vec();
        let (_, _, rgba_foc) = r
            .render_scene_rgba(&base_scene(focus), 320, 240, 0.0, false)
            .expect("render focused");
        assert_ne!(rgba_all, rgba_foc, "focus_keys must visibly dim unfocused pins");
    }

    #[test]
    fn radar_badges_scale_at_4k_and_measure_wide_floor_labels() {
        let assets: Arc<dyn RadarAssetSource> = Arc::new(MockRadarAssets::new());
        let mut r = HeadlessRadarRenderer::new(assets);
        let mk_scene = |gw: i32, gh: i32, floor: &str| RadarScene {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: gw,
                height: gh,
            },
            map_id: 2,
            view_generation: 0,
            world_x: 0.0,
            world_y: 0.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: true,
            group_id: Some(1),
            floor_id: Some(10),
            floor_short: floor.to_owned(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: "Hold Alt + drag to move".to_owned(),
        };

        let _ = r
            .render_scene(&mk_scene(1920, 1080, "B1"), 420, 300, DEFAULT_RADAR_ZOOM, true)
            .expect("1080p render");
        let n_1080_w = r.ui.n_badge_cache.as_ref().expect("n badge").1.width();
        let pill_1080_w = r.ui.floor_pill_cache.as_ref().expect("floor pill").1.width();

        let _ = r
            .render_scene(&mk_scene(3840, 2160, "B1"), 840, 600, DEFAULT_RADAR_ZOOM, true)
            .expect("4k render");
        let n_4k_w = r.ui.n_badge_cache.as_ref().expect("n badge 4k").1.width();
        let pill_4k_w = r.ui.floor_pill_cache.as_ref().expect("floor pill 4k").1.width();
        assert!(
            n_4k_w > n_1080_w * 3 / 2,
            "expected 4K N badge wider than 1080p ({n_4k_w} vs {n_1080_w})"
        );
        assert!(
            pill_4k_w > pill_1080_w * 3 / 2,
            "expected 4K floor pill wider than 1080p ({pill_4k_w} vs {pill_1080_w})"
        );

        let _ = r
            .render_scene(&mk_scene(1920, 1080, "Подз. B2"), 420, 300, DEFAULT_RADAR_ZOOM, false)
            .expect("wide cyrillic floor render");
        let pill_ru_w = r.ui.floor_pill_cache.as_ref().expect("ru pill").1.width();
        assert!(
            pill_ru_w > pill_1080_w + 16,
            "expected measured floor pill to widen for Cyrillic label ({pill_ru_w} vs {pill_1080_w})"
        );

        let _ = r
            .render_scene(&mk_scene(1920, 1080, "地下2階"), 420, 300, DEFAULT_RADAR_ZOOM, false)
            .expect("cjk floor render");
        let pill_ja_w = r.ui.floor_pill_cache.as_ref().expect("ja pill").1.width();
        assert!(
            pill_ja_w > pill_1080_w + 10,
            "expected measured floor pill to widen for Japanese label ({pill_ja_w} vs {pill_1080_w})"
        );
    }

    #[test]
    fn radar_renders_streamer_beacon_and_follow_play_badge_without_panic() {
        let mut r = HeadlessRadarRenderer::new(Arc::new(MockRadarAssets::new()));
        let mut scene = RadarScene {
            game_rect: RectI32 { x: 0, y: 0, width: 1920, height: 1080 },
            map_id: 2,
            view_generation: 0,
            world_x: 100.0,
            world_y: 200.0,
            vx: 0.0,
            vy: 0.0,
            body_heading: Some(0.0),
            camera_heading: Some(0.0),
            is_underground: false,
            group_id: None,
            floor_id: None,
            floor_short: "G".to_owned(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            capture_visible: false,
            edit_hint: String::new(),
        };
        let base_bytes = r
            .render_scene(&scene, 320, 240, DEFAULT_RADAR_ZOOM, false)
            .expect("base render")
            .data()
            .to_vec();
        let sig_none = frame_render_signature(320, 240, &scene, 100.0, 200.0, 0.0, 0.0, DEFAULT_RADAR_ZOOM, false, None, 0, 0);

        // On-screen streamer (watching) must change rendered pixels and render signature.
        scene.streamer = Some(RadarStreamerMarker {
            map_id: 2,
            world_x: 125.0,
            world_y: 215.0,
            heading_deg: Some(45.0),
            paused: false,
            cooldown_s: 0,
            distance_m: Some(29.0),
            is_underground: false,
            nearest_tp_label: None,
            trail: vec![(105.0, 202.0), (115.0, 208.0), (125.0, 215.0)],
        });
        let sig_on = frame_render_signature(320, 240, &scene, 100.0, 200.0, 0.0, 0.0, DEFAULT_RADAR_ZOOM, false, None, 0, 0);
        assert_ne!(sig_none, sig_on);
        let on_bytes = r
            .render_scene(&scene, 320, 240, DEFAULT_RADAR_ZOOM, false)
            .expect("streamer on-screen render")
            .data()
            .to_vec();
        assert_ne!(base_bytes, on_bytes, "streamer beacon + top-right pill must draw pixels");

        // Off-screen streamer (auto-paused) draws edge arrow + paused pill cleanly.
        scene.streamer = Some(RadarStreamerMarker {
            map_id: 2,
            world_x: 900.0,
            world_y: 900.0,
            heading_deg: None,
            paused: true,
            cooldown_s: 0,
            distance_m: Some(1060.0),
            is_underground: true,
            nearest_tp_label: Some("Natlan".to_owned()),
            trail: Vec::new(),
        });
        let off_bytes = r
            .render_scene(&scene, 320, 240, DEFAULT_RADAR_ZOOM, false)
            .expect("streamer off-screen render")
            .data()
            .to_vec();
        assert_ne!(base_bytes, off_bytes);
    }

    #[test]
    fn radar_view_generation_omitted_from_signature_and_rejects_stale_cross_map_updates() {
        let mut s1 = offscreen_scene(100.0, -50.0);
        s1.view_generation = 1;
        let mut s2 = s1.clone();
        s2.view_generation = 99;
        let sig1 = frame_render_signature(
            320,
            240,
            &s1,
            100.0,
            -50.0,
            45.0,
            60.0,
            DEFAULT_RADAR_ZOOM,
            false,
            None,
            1,
            1,
        );
        let sig2 = frame_render_signature(
            320,
            240,
            &s2,
            100.0,
            -50.0,
            45.0,
            60.0,
            DEFAULT_RADAR_ZOOM,
            false,
            None,
            1,
            1,
        );
        assert_eq!(
            sig1, sig2,
            "view_generation must not invalidate frame_render_signature"
        );

        let ctrl = headless_radar(None, 0.94);
        ctrl.update(s1.clone());
        assert_eq!(ctrl.active_generation(), 1);
        assert_eq!(ctrl.active_map_id(), 2);

        // Seed stale decoded tile/icon/ug entries for map 2.
        {
            let dummy = Arc::new(Pixmap::new(4, 4).unwrap());
            let mut b = ctrl.bank.lock().unwrap();
            b.tiles.insert((2, 0, 0, 0), Arc::clone(&dummy));
            b.icons.insert(IconKey::Label(2, 17), Arc::clone(&dummy));
            b.ug.insert((2, 10, 501), dummy);
        }

        // Cross-map transition to map 7 using the caller's existing active_generation (mirrors
        // `AppState::push_radar_frame`): `update` must re-stamp the stored scene to the bumped
        // generation so UI rendering does not self-reject the first cross-map frame.
        let mut s_map7 = offscreen_scene(20.0, 30.0);
        s_map7.map_id = 7;
        s_map7.view_generation = ctrl.active_generation();
        ctrl.update(s_map7.clone());
        assert_eq!(ctrl.active_generation(), 2);
        assert_eq!(ctrl.active_map_id(), 7);
        assert_eq!(
            ctrl.shared
                .lock()
                .unwrap()
                .scene
                .as_ref()
                .map(|s| (s.map_id, s.view_generation)),
            Some((7, 2))
        );
        {
            let b = ctrl.bank.lock().unwrap();
            assert!(!b.tiles.contains(&(2, 0, 0, 0)));
            assert!(!b.icons.contains(&IconKey::Label(2, 17)));
            assert!(!b.ug.contains(&(2, 10, 501)));
        }

        // Late stale update from map 2 (gen 1 < active gen 2) must be rejected.
        ctrl.update(s1);
        assert_eq!(ctrl.active_map_id(), 7);
        assert_eq!(ctrl.active_generation(), 2);
        assert_eq!(
            ctrl.shared.lock().unwrap().scene.as_ref().map(|s| s.map_id),
            Some(7)
        );

        // hide() bumps active_generation once while active; repeated hide() is a no-op.
        ctrl.hide();
        assert_eq!(ctrl.active_generation(), 3);
        ctrl.hide();
        assert_eq!(ctrl.active_generation(), 3);

        // Stale gen 1/2 update arriving after hide() is rejected; gen 3 is accepted.
        s_map7.view_generation = 2;
        ctrl.update(s_map7.clone());
        assert!(!ctrl.has_live_scene());
        s_map7.view_generation = 3;
        ctrl.update(s_map7);
        assert!(ctrl.has_live_scene());
        assert_eq!(ctrl.active_generation(), 3);
        ctrl.close();
    }

    #[test]
    fn radar_stale_asset_ready_message_does_not_resurrect_hidden_window() {
        let assets = Arc::new(MockRadarAssets::new());
        let ctrl = RadarMapController::new_with_offset(
            assets,
            None,
            DEFAULT_RADAR_ZOOM,
            gh_core::config::DEFAULT_RADAR_OPACITY,
            false,
            None,
            crate::layered::OFFSCREEN_TEST_OFFSET,
        );
        let mut s = offscreen_scene(10.0, -20.0);
        s.view_generation = 1;
        ctrl.update(s);
        assert!(
            ctrl.host
                .wait_until_state(Duration::from_secs(15), || ctrl.is_visible()),
            "radar should become visible"
        );
        ctrl.hide();
        assert!(
            ctrl.host
                .wait_until_state(Duration::from_secs(15), || !ctrl.is_visible()),
            "radar should hide cleanly"
        );
        assert_eq!(ctrl.active_generation(), 2);

        // Stale WM_APP_RADAR_ASSET_READY from generation 1 must be ignored.
        assert!(ctrl.host.post_message(WM_APP_RADAR_ASSET_READY, 1, 0));
        let before = ctrl.host.wda_refresh_count();
        assert!(ctrl.host.set_capture_visible(false));
        assert!(ctrl.host.wait_until_state(Duration::from_secs(5), || {
            ctrl.host.wda_refresh_count() > before
        }));
        assert!(!ctrl.is_visible(), "stale asset-ready must not show hidden radar");
        ctrl.close();
    }

    #[test]
    fn renew_lease_keeps_radar_alive_without_redraw_and_hide_still_drops() {
        let ctrl = headless_radar(None, 0.94);
        let mut off = ctrl.offscreen();

        // Renewal before any scene exists is a no-op.
        assert!(!ctrl.renew_lease());
        assert!(!ctrl.has_live_scene());

        ctrl.update(offscreen_scene(100.0, -50.0));
        assert!(ctrl.render_offscreen(&mut off, 10.0).is_some());
        ctrl.update_dirty.store(false, Ordering::Release);

        // Renewing every 250 ms keeps both wall-clock lease and offscreen lease alive past 400 ms,
        // without marking update_dirty (zero repaint / idle CPU).
        std::thread::sleep(Duration::from_millis(250));
        assert!(ctrl.renew_lease());
        assert!(!ctrl.update_dirty.load(Ordering::Acquire));
        assert!(ctrl.render_offscreen(&mut off, 10.25).is_some());

        std::thread::sleep(Duration::from_millis(250));
        assert!(ctrl.renew_lease());
        assert!(!ctrl.update_dirty.load(Ordering::Acquire));
        assert!(ctrl.has_live_scene());
        assert!(ctrl.render_offscreen(&mut off, 10.50).is_some());

        // hide() drops the lease immediately and subsequent renew_lease() does not resurrect it.
        ctrl.hide();
        assert!(!ctrl.has_live_scene());
        assert!(ctrl.render_offscreen(&mut off, 10.55).is_none());
        assert!(!ctrl.renew_lease());
        assert!(!ctrl.has_live_scene());
        ctrl.close();
    }

    #[test]
    fn adaptive_radar_tick_ms_keeps_60fps_when_fast_and_caps_weak_cpu_load() {
        assert_eq!(adaptive_radar_tick_ms(0.0), RADAR_ANIM_TICK_MS);
        assert_eq!(adaptive_radar_tick_ms(3.5), RADAR_ANIM_TICK_MS);
        assert_eq!(adaptive_radar_tick_ms(4.0), RADAR_ANIM_TICK_MS);
        assert_eq!(adaptive_radar_tick_ms(6.0), 24);
        assert_eq!(adaptive_radar_tick_ms(10.0), 40);
        assert_eq!(adaptive_radar_tick_ms(20.0), 50);
        assert_eq!(adaptive_radar_tick_ms(f64::NAN), RADAR_ANIM_TICK_MS);
    }
}
