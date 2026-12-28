//! Unified view model, HoYoLAB-style sidebar/drawer state, diacritic-folding search,
//! camera math, and hit testing for the single pure-Rust Native World Map window.

use crate::map_viewport::ViewportCamera;
use crate::radar_map::{RadarPin, RadarRouteLeg, RadarTargetHint};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

pub const DEFAULT_WM_W: f32 = 1280.0;
pub const DEFAULT_WM_H: f32 = 780.0;
pub const MIN_WM_W: f32 = 900.0;
pub const MIN_WM_H: f32 = 600.0;
pub const MAX_WM_PHYS_W: u32 = 3840;
pub const MAX_WM_PHYS_H: u32 = 2160;
pub const SIDEBAR_W: f32 = 340.0;
pub const SIDEBAR_MARGIN: f32 = 12.0;
pub const DRAWER_W: f32 = 360.0;
pub const DRAWER_TOP: f32 = 52.0;
pub const DRAWER_MARGIN: f32 = 12.0;
pub const WM_MIN_ZOOM: f64 = -3.5;
pub const WM_MAX_ZOOM: f64 = 2.2;
pub const WM_DEFAULT_ZOOM: f64 = -1.2;
pub const WM_ZOOM_STEP: f64 = 0.35;
pub const MAX_WORLD_MAP_VISIBLE_PINS: usize = 2_500;
pub const PIN_HIT_RADIUS_PX: f32 = 18.0;
pub const MAX_SEARCH_CHARS: usize = 128;
pub const MAX_DIAG_NOTE_CHARS: usize = 2000;
pub const MAX_PRESET_NAME_CHARS: usize = 48;

#[derive(Debug, Clone, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl LogicalRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Control,
    Hotkeys,
    RoutesDiag,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RightDrawerMode {
    #[default]
    None,
    PinDetail(String),
    Settings(SettingsTab),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    SearchPins,
    DiagNote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapChoice {
    pub map_id: i32,
    pub label: String,
    pub cached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinCategoryItem {
    pub label_id: u32,
    pub name: String,
    pub total_count: u32,
    pub collected_count: u32,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinCategoryGroup {
    pub group_id: u32,
    pub name: String,
    pub items: Vec<PinCategoryItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyRow {
    pub action: String,
    pub label: String,
    pub binding: String,
    /// `"ok" | "info" | "warn" | "error"`
    pub severity: String,
}

#[derive(Debug, Clone)]
pub struct WorldMapPinDetail {
    pub pin_id: String,
    pub map_id: i32,
    pub label_id: i32,
    pub title: String,
    pub category: String,
    pub lat: f64,
    pub lng: f64,
    pub is_underground: bool,
    pub floor_name: String,
    pub marked: bool,
    pub locked: bool,
    pub guide_loading: bool,
    pub guide_text: String,
    pub guide_image_bytes: Option<Arc<[u8]>>,
    pub guide_video_url: Option<String>,
    pub guide_suggestion: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct WorldMapSnapshot {
    pub version: String,
    pub lang: String,
    pub engine_active: bool,
    /// `"no_browser_local" | "browser_live" | "browser_disconnected"`
    pub pin_source_mode: String,
    pub viewed_map_id: i32,
    pub current_map_name: String,
    pub maps: Vec<MapChoice>,
    pub catalog_loading: bool,
    pub catalog_available: bool,
    pub pin_index_bytes: usize,
    pub groups: Vec<PinCategoryGroup>,
    pub presets: Vec<String>,
    pub show_marked: bool,
    // Player & map scene
    pub player_map_id: i32,
    pub player_pos: Option<(f64, f64)>, // (world_x, world_y)
    pub player_body_deg: Option<f64>,
    pub player_cam_deg: Option<f64>,
    pub player_is_underground: bool,
    pub player_floor_id: Option<i32>,
    pub player_floor_short: String,
    /// Available floors for the HoYoLAB-style floor elevator: `(floor_id, short_label)`.
    pub available_floors: Vec<(i32, String)>,
    pub pins: Arc<Vec<RadarPin>>,
    pub excluded_ids: Arc<HashSet<String>>,
    pub focus_keys: Arc<HashSet<String>>,
    pub target: Option<RadarTargetHint>,
    pub route_anchor: Option<RadarTargetHint>,
    pub route_legs: Arc<Vec<RadarRouteLeg>>,
    pub selected_pin_detail: Option<WorldMapPinDetail>,
    // Sync journal
    pub sync_provider: String,
    pub sync_account_badge: String,
    pub sync_baseline_count: usize,
    pub sync_pending_ops: usize,
    pub sync_mismatch: bool,
    // Settings drawer: Control tab
    pub no_browser_fallback_enabled: bool,
    pub auto_sync_m: bool,
    pub minimap_tracking_enabled: bool,
    pub nav_hud_enabled: bool,
    pub nav_hud_position: String,
    pub guide_enabled: bool,
    pub capture_visible: bool,
    pub radar_enabled: bool,
    pub audio_enabled: bool,
    pub audio_volume: i32,
    pub cue_success: bool,
    pub cue_info: bool,
    pub cue_warning: bool,
    pub cue_arrive: bool,
    // Settings drawer: Hotkeys tab
    pub hotkeys: Vec<HotkeyRow>,
    // Settings drawer: Routes & Diag tab
    pub active_route_title: Option<String>,
    pub route_section_idx: usize,
    pub route_section_count: usize,
    pub route_done: usize,
    pub route_total: usize,
    pub saved_routes: Vec<(String, String)>,
    pub last_diag_folder: Option<String>,
}

impl Default for WorldMapSnapshot {
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            lang: "en".to_owned(),
            engine_active: true,
            pin_source_mode: "no_browser_local".to_owned(),
            viewed_map_id: 2,
            current_map_name: "Teyvat".to_owned(),
            maps: Vec::new(),
            catalog_loading: false,
            catalog_available: false,
            pin_index_bytes: 0,
            groups: Vec::new(),
            presets: Vec::new(),
            show_marked: false,
            player_map_id: 2,
            player_pos: None,
            player_body_deg: None,
            player_cam_deg: None,
            player_is_underground: false,
            player_floor_id: None,
            player_floor_short: String::new(),
            available_floors: Vec::new(),
            pins: Arc::new(Vec::new()),
            excluded_ids: Arc::new(HashSet::new()),
            focus_keys: Arc::new(HashSet::new()),
            target: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            selected_pin_detail: None,
            sync_provider: "offline".to_owned(),
            sync_account_badge: "offline:local".to_owned(),
            sync_baseline_count: 0,
            sync_pending_ops: 0,
            sync_mismatch: false,
            no_browser_fallback_enabled: true,
            auto_sync_m: true,
            minimap_tracking_enabled: true,
            nav_hud_enabled: true,
            nav_hud_position: "top_center".to_owned(),
            guide_enabled: true,
            capture_visible: true,
            radar_enabled: false,
            audio_enabled: true,
            audio_volume: 65,
            cue_success: true,
            cue_info: true,
            cue_warning: true,
            cue_arrive: true,
            hotkeys: Vec::new(),
            active_route_title: None,
            route_section_idx: 0,
            route_section_count: 0,
            route_done: 0,
            route_total: 0,
            saved_routes: Vec::new(),
            last_diag_folder: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldMapHitTarget {
    // Sidebar chrome & pin filtering
    ToggleSidebar,
    SelectMap(i32),
    FocusSearch,
    ClearSearch,
    ToggleSelectedOnly,
    ClearFilters,
    ToggleShowMarked,
    SavePreset,
    ApplyPreset(String),
    DownloadCatalog,
    ToggleGroup(u32),
    ToggleLabel(u32),
    // Top-right floating pill cluster
    ToggleEngineActive,
    CycleLanguage,
    ToggleSettingsDrawer,
    CloseWindow,
    // Map floating controls
    SetFloor(Option<i32>),
    ToggleUnderground,
    ToggleFollow,
    CenterPlayer,
    ZoomIn,
    ZoomOut,
    // Right drawer: common & PinDetail
    DrawerClose,
    DrawerToggleMark(String),
    DrawerToggleLock(String),
    DrawerNextTip(String),
    DrawerOpenVideo(String),
    // Right drawer: Settings power & tabs
    PowerActive,
    PowerStandby,
    PowerQuit,
    OpenWebMap,
    SwitchGame,
    SettingsTab(SettingsTab),
    // Settings -> Control
    ToggleNoBrowserFallback,
    ToggleAutoSync,
    ToggleMinimap360,
    ToggleMiniHud,
    CycleHudPos,
    ToggleGuideCard,
    ToggleCaptureVisible,
    ToggleLiveRadar,
    ResetLayout,
    ToggleAudioMaster,
    VolumeSlider,
    TestSound,
    ToggleCue(&'static str),
    // Settings -> Hotkeys
    RecordHotkey(String),
    ResetHotkeys,
    // Settings -> Routes & Diag
    RoutePrev,
    RouteNext,
    RouteClear,
    LoadSavedRoute(String),
    ClearPendingSync,
    FocusDiagNote,
    DiagCapture,
    DiagSaveZip,
    DiagOpenFolder,
    // Map canvas
    PinHit(String),
    CanvasEmpty,
    /// Shields underlying map pan/clicks when interacting with empty panel area.
    PanelBlocker,
}

#[derive(Debug, Clone)]
pub struct WorldMapHitRegion {
    pub rect: LogicalRect,
    pub target: WorldMapHitTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldMapAction {
    SelectMap(i32),
    SelectPin { map_id: i32, pin_id: String },
    ClearSelection,
    TogglePinMark { map_id: i32, pin_id: String },
    TogglePinLock { map_id: i32, pin_id: String },
    NextPinSuggestion { map_id: i32, pin_id: String },
    OpenGuideVideo(String),
    ToggleLabel { map_id: i32, label_id: u32 },
    ClearFilters { map_id: i32 },
    ToggleShowMarked,
    SavePreset { map_id: i32, name: String },
    ApplyPreset { map_id: i32, name: String },
    DownloadCatalog { map_id: i32 },
    SetLanguage(String),
    SetEngineActive(bool),
    QuitApp,
    OpenWebMap,
    SwitchToGame,
    ToggleNoBrowserFallback,
    ToggleAutoSync,
    ToggleMinimap360,
    ToggleMiniHud,
    CycleHudPosition,
    ToggleGuideCard,
    ToggleCaptureVisible,
    ToggleLiveRadar,
    ResetLayout,
    ToggleAudioMaster,
    SetAudioVolume(i32),
    TestSound,
    ToggleAudioCue(&'static str),
    SetHotkey { action: String, binding: String },
    ResetHotkeys,
    RoutePrev,
    RouteNext,
    RouteClear,
    LoadSavedRoute(String),
    ClearPendingSync,
    DiagCapture { note: String },
    DiagSaveZip { note: String },
    DiagOpenFolder,
    Closed,
}

#[derive(Debug, Clone)]
pub struct WorldMapUiState {
    pub camera: ViewportCamera,
    pub follow_player: bool,
    pub view_underground: bool,
    pub selected_floor_id: Option<i32>,
    pub sidebar_collapsed: bool,
    pub right_drawer: RightDrawerMode,
    pub selected_pin_id: Option<String>,
    // Sidebar pin search & virtualized scroll
    pub focused_input: Option<InputField>,
    pub search_query: String,
    pub ime_composition: String,
    pub selected_only: bool,
    pub collapsed_groups: BTreeSet<u32>,
    pub sidebar_scroll_y: f32,
    pub sidebar_max_scroll_y: f32,
    // Settings drawer scroll, recording, confirms, slider
    pub drawer_scroll_y: f32,
    pub drawer_max_scroll_y: f32,
    pub recording_hotkey: Option<String>,
    pub quit_confirm_armed: bool,
    pub reset_hk_confirm_armed: bool,
    pub clear_route_confirm_armed: bool,
    pub clear_pending_confirm_armed: bool,
    pub diag_note: String,
    pub active_slider_drag: bool,
    pub slider_track_logical: Option<(f32, f32)>,
    pub ime_anchor_logical: (f32, f32),
    // Pointer state
    pub hovered_target: Option<WorldMapHitTarget>,
    pub dragging: bool,
    pub drag_origin_px: (f32, f32),
    pub drag_origin_world: (f64, f64),
    pub drag_moved: bool,
    pub last_paint_ms: f32,
}

impl Default for WorldMapUiState {
    fn default() -> Self {
        Self {
            camera: ViewportCamera::new(
                -5075.0,
                -7185.0,
                WM_DEFAULT_ZOOM,
                DEFAULT_WM_W as u32,
                DEFAULT_WM_H as u32,
                1.0,
            ),
            follow_player: true,
            view_underground: false,
            selected_floor_id: None,
            sidebar_collapsed: false,
            right_drawer: RightDrawerMode::None,
            selected_pin_id: None,
            focused_input: None,
            search_query: String::new(),
            ime_composition: String::new(),
            selected_only: false,
            collapsed_groups: BTreeSet::new(),
            sidebar_scroll_y: 0.0,
            sidebar_max_scroll_y: 0.0,
            drawer_scroll_y: 0.0,
            drawer_max_scroll_y: 0.0,
            recording_hotkey: None,
            quit_confirm_armed: false,
            reset_hk_confirm_armed: false,
            clear_route_confirm_armed: false,
            clear_pending_confirm_armed: false,
            diag_note: String::new(),
            active_slider_drag: false,
            slider_track_logical: None,
            ime_anchor_logical: (24.0, 140.0),
            hovered_target: None,
            dragging: false,
            drag_origin_px: (0.0, 0.0),
            drag_origin_world: (0.0, 0.0),
            drag_moved: false,
            last_paint_ms: 0.0,
        }
    }
}

impl WorldMapUiState {
    pub fn reset_confirms(&mut self) {
        self.quit_confirm_armed = false;
        self.reset_hk_confirm_armed = false;
        self.clear_route_confirm_armed = false;
        self.clear_pending_confirm_armed = false;
    }

    pub fn effective_search_text(&self) -> String {
        if self.ime_composition.is_empty() {
            self.search_query.clone()
        } else {
            format!("{}{}", self.search_query, self.ime_composition)
        }
    }

    pub fn append_text(&mut self, text: &str) {
        let Some(field) = self.focused_input else {
            return;
        };
        let (buf, cap) = match field {
            InputField::SearchPins => (&mut self.search_query, MAX_SEARCH_CHARS),
            InputField::DiagNote => (&mut self.diag_note, MAX_DIAG_NOTE_CHARS),
        };
        let mut cur_chars = buf.chars().count();
        for ch in text.chars() {
            if ch.is_control() && ch != '\n' {
                continue;
            }
            if field == InputField::SearchPins && ch == '\n' {
                continue;
            }
            if cur_chars >= cap {
                break;
            }
            buf.push(ch);
            cur_chars += 1;
        }
        if field == InputField::SearchPins {
            self.sidebar_scroll_y = 0.0;
        }
    }

    pub fn backspace(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        match field {
            InputField::SearchPins => {
                self.search_query.pop();
                self.sidebar_scroll_y = 0.0;
            }
            InputField::DiagNote => {
                self.diag_note.pop();
            }
        }
    }

    pub fn scroll_sidebar_by(&mut self, delta_y: f32) {
        self.sidebar_scroll_y =
            (self.sidebar_scroll_y + delta_y).clamp(0.0, self.sidebar_max_scroll_y.max(0.0));
    }

    pub fn scroll_drawer_by(&mut self, delta_y: f32) {
        self.drawer_scroll_y =
            (self.drawer_scroll_y + delta_y).clamp(0.0, self.drawer_max_scroll_y.max(0.0));
    }

    pub fn sidebar_rect(&self, logical_h: f32) -> Option<LogicalRect> {
        (!self.sidebar_collapsed).then(|| {
            LogicalRect::new(
                SIDEBAR_MARGIN,
                SIDEBAR_MARGIN,
                SIDEBAR_W,
                (logical_h - SIDEBAR_MARGIN * 2.0).max(200.0),
            )
        })
    }

    pub fn drawer_rect(&self, logical_w: f32, logical_h: f32) -> Option<LogicalRect> {
        match self.right_drawer {
            RightDrawerMode::None => None,
            _ => Some(LogicalRect::new(
                (logical_w - DRAWER_W - DRAWER_MARGIN).max(SIDEBAR_MARGIN),
                DRAWER_TOP,
                DRAWER_W,
                (logical_h - DRAWER_TOP - DRAWER_MARGIN).max(200.0),
            )),
        }
    }

    pub fn is_over_panel(&self, lx: f32, ly: f32, logical_w: f32, logical_h: f32) -> bool {
        if let Some(sb) = self.sidebar_rect(logical_h)
            && sb.contains(lx, ly)
        {
            return true;
        }
        if let Some(dr) = self.drawer_rect(logical_w, logical_h)
            && dr.contains(lx, ly)
        {
            return true;
        }
        false
    }

    pub fn canvas_camera(&self, logical_w: f32, logical_h: f32, dpi_scale: f32) -> ViewportCamera {
        let cw = (logical_w.max(200.0) * dpi_scale).round() as u32;
        let ch = (logical_h.max(200.0) * dpi_scale).round() as u32;
        ViewportCamera::new(
            self.camera.center_wx,
            self.camera.center_wy,
            self.camera.zoom.clamp(WM_MIN_ZOOM, WM_MAX_ZOOM),
            cw,
            ch,
            dpi_scale,
        )
    }

    pub fn sync_to_player(&mut self, snapshot: &WorldMapSnapshot, force: bool) {
        if (force || self.follow_player)
            && snapshot.viewed_map_id == snapshot.player_map_id
            && let Some((wx, wy)) = snapshot.player_pos
            && wx.is_finite()
            && wy.is_finite()
        {
            self.camera.center_wx = wx;
            self.camera.center_wy = wy;
        }
    }

    pub fn apply_drag(&mut self, cur_lx: f32, cur_ly: f32, dpi_scale: f32) -> bool {
        if !self.dragging {
            return false;
        }
        let dx = cur_lx - self.drag_origin_px.0;
        let dy = cur_ly - self.drag_origin_px.1;
        if dx.hypot(dy) >= 5.0 {
            self.drag_moved = true;
            self.follow_player = false;
        }
        if self.drag_moved {
            let scale = (2f64.powf(self.camera.zoom) * f64::from(dpi_scale.max(0.5))).max(1e-6);
            self.camera.center_wx = self.drag_origin_world.0 - f64::from(dx * dpi_scale) / scale;
            self.camera.center_wy = self.drag_origin_world.1 - f64::from(dy * dpi_scale) / scale;
            return true;
        }
        false
    }

    pub fn zoom_at(
        &mut self,
        logical_w: f32,
        logical_h: f32,
        dpi_scale: f32,
        lx: f32,
        ly: f32,
        delta_zoom: f64,
    ) {
        let mut cam = self.canvas_camera(logical_w, logical_h, dpi_scale);
        let canvas_x = (lx.max(0.0) * dpi_scale).clamp(0.0, cam.width as f32);
        let canvas_y = (ly.max(0.0) * dpi_scale).clamp(0.0, cam.height as f32);
        let next_zoom = (cam.zoom + delta_zoom).clamp(WM_MIN_ZOOM, WM_MAX_ZOOM);
        cam.zoom_around_px(canvas_x, canvas_y, next_zoom, WM_MIN_ZOOM, WM_MAX_ZOOM);
        self.camera.center_wx = cam.center_wx;
        self.camera.center_wy = cam.center_wy;
        self.camera.zoom = cam.zoom;
    }

    pub fn apply_hit(
        &mut self,
        target: WorldMapHitTarget,
        snapshot: &WorldMapSnapshot,
    ) -> Option<WorldMapAction> {
        let keeps_quit = matches!(target, WorldMapHitTarget::PowerQuit);
        let keeps_reset_hk = matches!(target, WorldMapHitTarget::ResetHotkeys);
        let keeps_clear_route = matches!(target, WorldMapHitTarget::RouteClear);
        let keeps_clear_pending = matches!(target, WorldMapHitTarget::ClearPendingSync);
        if !keeps_quit {
            self.quit_confirm_armed = false;
        }
        if !keeps_reset_hk {
            self.reset_hk_confirm_armed = false;
        }
        if !keeps_clear_route {
            self.clear_route_confirm_armed = false;
        }
        if !keeps_clear_pending {
            self.clear_pending_confirm_armed = false;
        }
        if !matches!(target, WorldMapHitTarget::RecordHotkey(_)) {
            self.recording_hotkey = None;
        }

        match target {
            WorldMapHitTarget::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                if self.sidebar_collapsed && self.focused_input == Some(InputField::SearchPins) {
                    self.focused_input = None;
                    self.ime_composition.clear();
                }
                None
            }
            WorldMapHitTarget::SelectMap(mid) => {
                self.selected_pin_id = None;
                self.selected_floor_id = None;
                self.sidebar_scroll_y = 0.0;
                self.collapsed_groups.clear();
                if matches!(self.right_drawer, RightDrawerMode::PinDetail(_)) {
                    self.right_drawer = RightDrawerMode::None;
                }
                self.follow_player = mid == snapshot.player_map_id;
                Some(WorldMapAction::SelectMap(mid))
            }
            WorldMapHitTarget::FocusSearch => {
                self.focused_input = Some(InputField::SearchPins);
                None
            }
            WorldMapHitTarget::ClearSearch => {
                self.search_query.clear();
                self.ime_composition.clear();
                self.sidebar_scroll_y = 0.0;
                None
            }
            WorldMapHitTarget::ToggleSelectedOnly => {
                self.selected_only = !self.selected_only;
                self.sidebar_scroll_y = 0.0;
                None
            }
            WorldMapHitTarget::ClearFilters => Some(WorldMapAction::ClearFilters {
                map_id: snapshot.viewed_map_id,
            }),
            WorldMapHitTarget::ToggleShowMarked => Some(WorldMapAction::ToggleShowMarked),
            WorldMapHitTarget::SavePreset => {
                let num = snapshot.presets.len() + 1;
                let tmpl = gh_core::i18n::t_lang(
                    "ui.cc.pins.preset_default_name",
                    Some(&snapshot.lang),
                    &[("num", &num.to_string())],
                );
                let name: String = tmpl.chars().take(MAX_PRESET_NAME_CHARS).collect();
                Some(WorldMapAction::SavePreset {
                    map_id: snapshot.viewed_map_id,
                    name,
                })
            }
            WorldMapHitTarget::ApplyPreset(name) => Some(WorldMapAction::ApplyPreset {
                map_id: snapshot.viewed_map_id,
                name,
            }),
            WorldMapHitTarget::DownloadCatalog => Some(WorldMapAction::DownloadCatalog {
                map_id: snapshot.viewed_map_id,
            }),
            WorldMapHitTarget::ToggleGroup(gid) => {
                if !self.collapsed_groups.remove(&gid) {
                    self.collapsed_groups.insert(gid);
                }
                None
            }
            WorldMapHitTarget::ToggleLabel(lid) => Some(WorldMapAction::ToggleLabel {
                map_id: snapshot.viewed_map_id,
                label_id: lid,
            }),
            WorldMapHitTarget::ToggleEngineActive => {
                Some(WorldMapAction::SetEngineActive(!snapshot.engine_active))
            }
            WorldMapHitTarget::CycleLanguage => {
                let next = match snapshot.lang.as_str() {
                    "vi" => "en",
                    "en" => "ja",
                    "ja" => "ru",
                    "ru" => "zh-hans",
                    _ => "vi",
                };
                Some(WorldMapAction::SetLanguage(next.to_owned()))
            }
            WorldMapHitTarget::ToggleSettingsDrawer => {
                if matches!(self.right_drawer, RightDrawerMode::Settings(_)) {
                    self.right_drawer = RightDrawerMode::None;
                    if self.focused_input == Some(InputField::DiagNote) {
                        self.focused_input = None;
                        self.ime_composition.clear();
                    }
                } else {
                    self.selected_pin_id = None;
                    self.drawer_scroll_y = 0.0;
                    self.right_drawer = RightDrawerMode::Settings(SettingsTab::Control);
                }
                None
            }
            WorldMapHitTarget::CloseWindow => Some(WorldMapAction::Closed),
            WorldMapHitTarget::SetFloor(floor_opt) => {
                self.selected_floor_id = floor_opt;
                self.view_underground = floor_opt.is_some();
                None
            }
            WorldMapHitTarget::ToggleUnderground => {
                self.view_underground = !self.view_underground;
                if !self.view_underground {
                    self.selected_floor_id = None;
                }
                None
            }
            WorldMapHitTarget::ToggleFollow => {
                self.follow_player = !self.follow_player;
                if self.follow_player {
                    self.sync_to_player(snapshot, true);
                }
                None
            }
            WorldMapHitTarget::CenterPlayer => {
                self.follow_player = true;
                if snapshot.viewed_map_id != snapshot.player_map_id {
                    Some(WorldMapAction::SelectMap(snapshot.player_map_id))
                } else {
                    self.sync_to_player(snapshot, true);
                    None
                }
            }
            WorldMapHitTarget::ZoomIn => {
                self.camera.zoom = (self.camera.zoom + WM_ZOOM_STEP).clamp(WM_MIN_ZOOM, WM_MAX_ZOOM);
                None
            }
            WorldMapHitTarget::ZoomOut => {
                self.camera.zoom = (self.camera.zoom - WM_ZOOM_STEP).clamp(WM_MIN_ZOOM, WM_MAX_ZOOM);
                None
            }
            WorldMapHitTarget::DrawerClose => {
                let was_pin = matches!(self.right_drawer, RightDrawerMode::PinDetail(_));
                self.right_drawer = RightDrawerMode::None;
                self.selected_pin_id = None;
                if self.focused_input == Some(InputField::DiagNote) {
                    self.focused_input = None;
                    self.ime_composition.clear();
                }
                was_pin.then_some(WorldMapAction::ClearSelection)
            }
            WorldMapHitTarget::DrawerToggleMark(pin_id) => Some(WorldMapAction::TogglePinMark {
                map_id: snapshot.viewed_map_id,
                pin_id,
            }),
            WorldMapHitTarget::DrawerToggleLock(pin_id) => Some(WorldMapAction::TogglePinLock {
                map_id: snapshot.viewed_map_id,
                pin_id,
            }),
            WorldMapHitTarget::DrawerNextTip(pin_id) => Some(WorldMapAction::NextPinSuggestion {
                map_id: snapshot.viewed_map_id,
                pin_id,
            }),
            WorldMapHitTarget::DrawerOpenVideo(url) => Some(WorldMapAction::OpenGuideVideo(url)),
            WorldMapHitTarget::PowerActive => Some(WorldMapAction::SetEngineActive(true)),
            WorldMapHitTarget::PowerStandby => Some(WorldMapAction::SetEngineActive(false)),
            WorldMapHitTarget::PowerQuit => {
                if self.quit_confirm_armed {
                    self.quit_confirm_armed = false;
                    Some(WorldMapAction::QuitApp)
                } else {
                    self.quit_confirm_armed = true;
                    None
                }
            }
            WorldMapHitTarget::OpenWebMap => Some(WorldMapAction::OpenWebMap),
            WorldMapHitTarget::SwitchGame => Some(WorldMapAction::SwitchToGame),
            WorldMapHitTarget::SettingsTab(tab) => {
                self.right_drawer = RightDrawerMode::Settings(tab);
                self.drawer_scroll_y = 0.0;
                if self.focused_input == Some(InputField::DiagNote) {
                    self.focused_input = None;
                    self.ime_composition.clear();
                }
                None
            }
            WorldMapHitTarget::ToggleNoBrowserFallback => {
                Some(WorldMapAction::ToggleNoBrowserFallback)
            }
            WorldMapHitTarget::ToggleAutoSync => Some(WorldMapAction::ToggleAutoSync),
            WorldMapHitTarget::ToggleMinimap360 => Some(WorldMapAction::ToggleMinimap360),
            WorldMapHitTarget::ToggleMiniHud => Some(WorldMapAction::ToggleMiniHud),
            WorldMapHitTarget::CycleHudPos => Some(WorldMapAction::CycleHudPosition),
            WorldMapHitTarget::ToggleGuideCard => Some(WorldMapAction::ToggleGuideCard),
            WorldMapHitTarget::ToggleCaptureVisible => Some(WorldMapAction::ToggleCaptureVisible),
            WorldMapHitTarget::ToggleLiveRadar => Some(WorldMapAction::ToggleLiveRadar),
            WorldMapHitTarget::ResetLayout => Some(WorldMapAction::ResetLayout),
            WorldMapHitTarget::ToggleAudioMaster => Some(WorldMapAction::ToggleAudioMaster),
            WorldMapHitTarget::VolumeSlider => {
                self.active_slider_drag = true;
                None
            }
            WorldMapHitTarget::TestSound => Some(WorldMapAction::TestSound),
            WorldMapHitTarget::ToggleCue(k) => Some(WorldMapAction::ToggleAudioCue(k)),
            WorldMapHitTarget::RecordHotkey(action) => {
                self.recording_hotkey = Some(action);
                None
            }
            WorldMapHitTarget::ResetHotkeys => {
                if self.reset_hk_confirm_armed {
                    self.reset_hk_confirm_armed = false;
                    Some(WorldMapAction::ResetHotkeys)
                } else {
                    self.reset_hk_confirm_armed = true;
                    None
                }
            }
            WorldMapHitTarget::RoutePrev => Some(WorldMapAction::RoutePrev),
            WorldMapHitTarget::RouteNext => Some(WorldMapAction::RouteNext),
            WorldMapHitTarget::RouteClear => {
                if self.clear_route_confirm_armed {
                    self.clear_route_confirm_armed = false;
                    Some(WorldMapAction::RouteClear)
                } else {
                    self.clear_route_confirm_armed = true;
                    None
                }
            }
            WorldMapHitTarget::LoadSavedRoute(id) => Some(WorldMapAction::LoadSavedRoute(id)),
            WorldMapHitTarget::ClearPendingSync => {
                if self.clear_pending_confirm_armed {
                    self.clear_pending_confirm_armed = false;
                    Some(WorldMapAction::ClearPendingSync)
                } else {
                    self.clear_pending_confirm_armed = true;
                    None
                }
            }
            WorldMapHitTarget::FocusDiagNote => {
                self.focused_input = Some(InputField::DiagNote);
                None
            }
            WorldMapHitTarget::DiagCapture => Some(WorldMapAction::DiagCapture {
                note: self.diag_note.clone(),
            }),
            WorldMapHitTarget::DiagSaveZip => Some(WorldMapAction::DiagSaveZip {
                note: self.diag_note.clone(),
            }),
            WorldMapHitTarget::DiagOpenFolder => Some(WorldMapAction::DiagOpenFolder),
            WorldMapHitTarget::PinHit(pin_id) => {
                self.selected_pin_id = Some(pin_id.clone());
                self.right_drawer = RightDrawerMode::PinDetail(pin_id.clone());
                self.focused_input = None;
                self.ime_composition.clear();
                Some(WorldMapAction::SelectPin {
                    map_id: snapshot.viewed_map_id,
                    pin_id,
                })
            }
            WorldMapHitTarget::CanvasEmpty => {
                self.focused_input = None;
                self.ime_composition.clear();
                self.reset_confirms();
                if matches!(self.right_drawer, RightDrawerMode::PinDetail(_)) {
                    self.right_drawer = RightDrawerMode::None;
                    self.selected_pin_id = None;
                    Some(WorldMapAction::ClearSelection)
                } else {
                    None
                }
            }
            WorldMapHitTarget::PanelBlocker => {
                self.focused_input = None;
                self.ime_composition.clear();
                None
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum VirtualPinRow {
    GroupHeader {
        group_id: u32,
        name: String,
        selected_in_group: u32,
        total_items: usize,
        collapsed: bool,
    },
    CategoryPair {
        left: PinCategoryItem,
        right: Option<PinCategoryItem>,
    },
}

/// Pure-Rust Vietnamese diacritic & ASCII case folder so `"than dong"` matches `"Thần Đồng"`
/// while preserving JA/RU/ZH-HANS characters verbatim (case-folded).
pub fn fold_search_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
            | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ'
            | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' => 'a',
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'È' | 'É'
            | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' => 'e',
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' => 'i',
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
            | 'ớ' | 'ở' | 'ỡ' | 'ợ' | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố'
            | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' => 'o',
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'Ù' | 'Ú'
            | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' => 'u',
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' => 'y',
            'đ' | 'Đ' => 'd',
            other => {
                for lc in other.to_lowercase() {
                    out.push(lc);
                }
                continue;
            }
        };
        out.push(mapped);
    }
    out
}

/// Builds the filtered virtualized row list of group headers + 2-column category icon tiles.
pub fn build_visible_pin_rows(
    snapshot: &WorldMapSnapshot,
    ui: &WorldMapUiState,
) -> Vec<VirtualPinRow> {
    let q = fold_search_text(ui.effective_search_text().trim());
    let has_query = !q.is_empty();
    let mut rows = Vec::new();
    for group in &snapshot.groups {
        let group_matches = has_query && fold_search_text(&group.name).contains(&q);
        let matching_items: Vec<&PinCategoryItem> = group
            .items
            .iter()
            .filter(|it| {
                if ui.selected_only && !it.selected {
                    return false;
                }
                if !has_query || group_matches {
                    return true;
                }
                fold_search_text(&it.name).contains(&q)
            })
            .collect();
        if matching_items.is_empty() {
            continue;
        }
        let selected_in_group = group.items.iter().filter(|it| it.selected).count() as u32;
        let collapsed = !has_query && ui.collapsed_groups.contains(&group.group_id);
        rows.push(VirtualPinRow::GroupHeader {
            group_id: group.group_id,
            name: group.name.clone(),
            selected_in_group,
            total_items: group.items.len(),
            collapsed,
        });
        if !collapsed {
            let mut it = matching_items.into_iter();
            while let Some(left) = it.next() {
                let right = it.next().cloned();
                rows.push(VirtualPinRow::CategoryPair {
                    left: left.clone(),
                    right,
                });
            }
        }
    }
    rows
}

pub fn hit_test_world_map(hits: &[WorldMapHitRegion], lx: f32, ly: f32) -> Option<WorldMapHitTarget> {
    // Reverse order so floating chrome / panels beat the underlying canvas pin targets.
    hits.iter()
        .rev()
        .find(|h| h.rect.contains(lx, ly))
        .map(|h| h.target.clone())
}

/// Picks the closest visible pin within `PIN_HIT_RADIUS_PX * dpi_scale` of canvas pixel `(cx_px, cy_px)`.
/// Prefers unmarked pins over marked ones when two overlap inside the hit radius.
pub fn hit_test_pin(
    pins: &[RadarPin],
    camera: &ViewportCamera,
    canvas_px_x: f32,
    canvas_px_y: f32,
    show_marked: bool,
    excluded_ids: &HashSet<String>,
) -> Option<String> {
    let radius = PIN_HIT_RADIUS_PX * camera.dpi_scale.max(0.75);
    let r2 = radius * radius;
    let mut best: Option<(bool, f32, &str)> = None;
    for pin in pins {
        if excluded_ids.contains(&pin.id) && !(show_marked && pin.marked) {
            continue;
        }
        if pin.marked && !show_marked {
            continue;
        }
        let (sx, sy) = camera.world_to_px(pin.lng, pin.lat);
        let dx = sx - canvas_px_x;
        let dy = sy - canvas_px_y;
        let d2 = dx * dx + dy * dy;
        if d2 > r2 {
            continue;
        }
        let cand = (pin.marked, d2, pin.id.as_str());
        if best.is_none_or(|b| (cand.0, cand.1) < (b.0, b.1)) {
            best = Some(cand);
        }
    }
    best.map(|(_, _, id)| id.to_owned())
}
