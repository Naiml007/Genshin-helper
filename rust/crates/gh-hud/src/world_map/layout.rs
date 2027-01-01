//! Unified view model, HoYoLAB-style sidebar/drawer state, diacritic-folding search,
//! camera math, and hit testing for the single pure-Rust Native World Map window.

use crate::map_viewport::ViewportCamera;
use crate::radar_map::{RadarPin, RadarRouteLeg, RadarTargetHint};
use std::collections::{BTreeMap, BTreeSet, HashSet};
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
pub const PIN_HIT_RADIUS_PX: f32 = 20.0;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum FloorViewMode {
    #[default]
    FollowPlayer,
    Surface,
    Floor(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SettingsTab {
    #[default]
    Control,
    Hotkeys,
    RoutesDiag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum RoutesDrawerTab {
    #[default]
    Library,
    Import,
    Community,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub enum RightDrawerMode {
    #[default]
    None,
    PinDetail(String),
    RouteSections,
    Routes(RoutesDrawerTab),
    Settings(SettingsTab),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    SearchPins,
    RouteSearch,
    RouteSectionSearch,
    RouteShareUrl,
    DiagNote,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AreaChoice {
    /// `0` = All Teyvat, `> 0` = HoYoLAB Teyvat area/nation ID (Mondstadt, Liyue, Inazuma, ...).
    pub area_id: i32,
    pub label: String,
    pub center_wx: f64,
    pub center_wy: f64,
    pub collected_count: u32,
    pub total_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteSectionRow {
    pub index: usize,
    pub name: String,
    pub color_rgba: [u8; 4],
    pub done: usize,
    pub total: usize,
    pub enabled: bool,
    pub last_completed_at_ms: u64,
    pub is_respawned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteStopMarker {
    pub step: usize,
    pub pin_id: String,
    pub lat: f64,
    pub lng: f64,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteOverviewBadge {
    pub section_index: usize,
    pub lat: f64,
    pub lng: f64,
    pub color_rgba: [u8; 4],
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SavedRouteRow {
    pub filename: String,
    pub title: String,
    pub map_id: i32,
    pub section_count: usize,
    pub done_count: usize,
    pub collectible_count: usize,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommunityPackRow {
    pub pack_id: String,
    pub source: String,
    pub category: String,
    pub title: String,
    pub subtitle: String,
    pub map_id: i32,
    pub section_hint: usize,
    pub share_url: Option<String>,
    pub cached: bool,
    pub has_branches: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommunityPreviewSegRow {
    pub rel_path: String,
    pub label: String,
    pub spot_count_hint: usize,
    pub default_selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommunityPreviewBranchRow {
    pub label: String,
    pub segments: Vec<CommunityPreviewSegRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommunityPreviewUiData {
    pub pack_id: String,
    pub source: String,
    pub title: String,
    pub map_id: i32,
    pub branches: Vec<CommunityPreviewBranchRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MapChoice {
    pub map_id: i32,
    pub label: String,
    pub cached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PinCategoryItem {
    pub label_id: u32,
    pub name: String,
    /// Optional fallback English name so search works in both localized language and English.
    pub alt_name: String,
    pub total_count: u32,
    pub collected_count: u32,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PinCategoryGroup {
    pub group_id: u32,
    pub name: String,
    pub items: Vec<PinCategoryItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HotkeyRow {
    pub action: String,
    pub label: String,
    pub binding: String,
    /// `"ok" | "info" | "warn" | "error"`
    pub severity: String,
    pub conflict_hint: String,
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
    /// Monotonic revision stamped when snapshot content changes (O(1) UI cache hashing).
    pub snapshot_rev: u64,
    pub version: String,
    pub lang: String,
    pub engine_active: bool,
    /// `"no_browser_local" | "browser_live" | "browser_disconnected"`
    pub pin_source_mode: String,
    pub active_web_provider: String,
    pub web_filter_overridden: bool,
    pub viewed_map_id: i32,
    pub viewed_area_id: i32,
    pub current_region_label: String,
    pub region_collected: u32,
    pub region_total: u32,
    pub current_map_name: String,
    pub maps: Vec<MapChoice>,
    pub areas: Vec<AreaChoice>,
    pub show_waypoints: bool,
    pub catalog_loading: bool,
    pub catalog_available: bool,
    pub pin_index_bytes: usize,
    pub groups: Vec<PinCategoryGroup>,
    pub presets: Vec<String>,
    pub show_marked: bool,
    // Player & map scene
    pub player_map_id: i32,
    pub player_map_name: String,
    pub map_default_center: (f64, f64),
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
    pub target_display_name: Option<String>,
    pub route_anchor: Option<RadarTargetHint>,
    pub route_legs: Arc<Vec<RadarRouteLeg>>,
    /// Optional Video Follow-Play streamer beacon rendered alongside the player dart.
    pub streamer: Option<crate::radar_map::RadarStreamerMarker>,
    pub selected_pin_detail: Option<WorldMapPinDetail>,
    pub manual_floor_locked: bool,
    pub manual_floor_label: String,
    pub focused_label_ids: BTreeSet<u32>,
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
    pub guide_zoom_mode: String,
    pub guide_source: String,
    pub mmap_overlay_mode: String,
    pub capture_visible: bool,
    pub combat_auto_fade: bool,
    pub video_follow_enabled: bool,
    pub radar_enabled: bool,
    pub radar_zoom: f64,
    pub radar_opacity: i32,
    pub uipi_mismatch: bool,
    pub autostart_enabled: bool,
    pub autostart_supported: bool,
    pub app_update_label: Option<String>,
    pub app_update_available: bool,
    pub lan_running: bool,
    pub lan_url: String,
    pub lan_pin: String,
    pub lan_clients: usize,
    pub comm_skip_marked: bool,
    pub audio_enabled: bool,
    pub audio_volume: i32,
    pub cue_success: bool,
    pub cue_info: bool,
    pub cue_warning: bool,
    pub cue_arrive: bool,
    // Settings drawer: Hotkeys tab
    pub hotkeys: Vec<HotkeyRow>,
    // Settings drawer: Routes & Diag tab + Native Route Center drawer
    pub active_route_title: Option<String>,
    pub route_section_idx: usize,
    pub route_section_count: usize,
    pub route_section_color: [u8; 4],
    pub route_section_done: usize,
    pub route_section_total: usize,
    pub route_done: usize,
    pub route_total: usize,
    pub route_sections: Vec<RouteSectionRow>,
    pub route_active_stops: Vec<RouteStopMarker>,
    pub route_overview_badges: Vec<RouteOverviewBadge>,
    pub route_teleport_leg: Option<((f64, f64), (f64, f64))>,
    pub route_export_status: Option<String>,
    pub route_auto_pass_farm: bool,
    pub route_auto_detour_nearby: bool,
    pub saved_routes: Vec<(String, String)>,
    pub saved_route_rows: Vec<SavedRouteRow>,
    pub comm_packs: Vec<CommunityPackRow>,
    pub comm_total_count: usize,
    pub comm_has_more: bool,
    pub comm_loading: bool,
    pub comm_error: Option<String>,
    pub comm_search_hint: Option<String>,
    pub comm_preview_loading: bool,
    pub comm_preview: Option<CommunityPreviewUiData>,
    pub comm_preview_error: Option<String>,
    pub comm_download_title: Option<String>,
    pub comm_download_done: usize,
    pub comm_download_total: usize,
    pub comm_download_error: Option<String>,
    pub last_diag_folder: Option<String>,
}

impl Default for WorldMapSnapshot {
    fn default() -> Self {
        Self {
            snapshot_rev: 0,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            lang: "en".to_owned(),
            engine_active: true,
            pin_source_mode: "no_browser_local".to_owned(),
            active_web_provider: String::new(),
            web_filter_overridden: false,
            viewed_map_id: 2,
            viewed_area_id: 0,
            current_region_label: "Teyvat".to_owned(),
            region_collected: 0,
            region_total: 0,
            current_map_name: "Teyvat".to_owned(),
            maps: Vec::new(),
            areas: Vec::new(),
            show_waypoints: true,
            catalog_loading: false,
            catalog_available: false,
            pin_index_bytes: 0,
            groups: Vec::new(),
            presets: Vec::new(),
            show_marked: false,
            player_map_id: 2,
            player_map_name: "Teyvat".to_owned(),
            map_default_center: (-5075.0, -7185.0),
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
            target_display_name: None,
            route_anchor: None,
            route_legs: Arc::new(Vec::new()),
            streamer: None,
            selected_pin_detail: None,
            manual_floor_locked: false,
            manual_floor_label: String::new(),
            focused_label_ids: BTreeSet::new(),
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
            guide_zoom_mode: "cycle".to_owned(),
            guide_source: "auto".to_owned(),
            mmap_overlay_mode: "full".to_owned(),
            capture_visible: true,
            combat_auto_fade: true,
            video_follow_enabled: false,
            radar_enabled: false,
            radar_zoom: -0.45,
            radar_opacity: 92,
            uipi_mismatch: false,
            autostart_enabled: false,
            autostart_supported: false,
            app_update_label: None,
            app_update_available: false,
            lan_running: false,
            lan_url: String::new(),
            lan_pin: String::new(),
            lan_clients: 0,
            comm_skip_marked: true,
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
            route_section_color: [0x38, 0xBD, 0xF8, 0xFF],
            route_section_done: 0,
            route_section_total: 0,
            route_done: 0,
            route_total: 0,
            route_sections: Vec::new(),
            route_active_stops: Vec::new(),
            route_overview_badges: Vec::new(),
            route_teleport_leg: None,
            route_export_status: None,
            route_auto_pass_farm: true,
            route_auto_detour_nearby: false,
            saved_routes: Vec::new(),
            saved_route_rows: Vec::new(),
            comm_packs: Vec::new(),
            comm_total_count: 0,
            comm_has_more: false,
            comm_loading: false,
            comm_error: None,
            comm_search_hint: None,
            comm_preview_loading: false,
            comm_preview: None,
            comm_preview_error: None,
            comm_download_title: None,
            comm_download_done: 0,
            comm_download_total: 0,
            comm_download_error: None,
            last_diag_folder: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WorldMapHitTarget {
    // Sidebar chrome & pin filtering
    ToggleSidebar,
    ToggleRegionPicker,
    SelectMap(i32),
    SelectArea(i32),
    JumpToGroup(u32),
    ToggleWaypoints,
    FocusSearch,
    ClearSearch,
    ToggleSelectedOnly,
    ClearFilters,
    ToggleShowMarked,
    SyncFiltersFromWeb,
    SavePreset,
    ApplyPreset(String),
    DeletePreset(String),
    DownloadCatalog,
    ToggleGroup(u32),
    ToggleLabel(u32),
    ToggleFocusLabel(u32),
    ClearFocusKeys,
    FocusMatchingPin(String),
    // Top-right floating pill cluster
    ToggleEngineActive,
    ToggleLangMenu,
    SelectLanguage(String),
    ToggleRoutesDrawer,
    DismissEmptyGuide,
    ToggleSyncDrawer,
    ToggleSettingsDrawer,
    CloseWindow,
    // Map floating controls
    SetFloor(Option<i32>),
    ToggleUnderground,
    ToggleFollow,
    CenterPlayer,
    FocusLockedTarget,
    UnlockTarget,
    ToggleManualPick,
    ToggleManualLockFloor,
    UnlockManualFloor,
    ZoomIn,
    ZoomOut,
    // Right-click map context menu
    CtxSetManual { lock_floor: bool },
    CtxUnlockFloor,
    CtxRecenter,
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
    EditHudLayout,
    ToggleGuideCard,
    CycleGuideZoom,
    CycleGuideSource,
    CycleMmapMode,
    ToggleCaptureVisible,
    ToggleCombatAutoFade,
    ToggleVideoFollow,
    ToggleLiveRadar,
    RadarZoomStep(i8),
    RadarOpacityStep(i8),
    LaunchBorderless,
    CheckAppUpdate,
    SyncMapData,
    ToggleAutostart,
    ToggleLanCompanion,
    ResetLayout,
    ToggleAudioMaster,
    VolumeSlider,
    TestSound,
    ToggleCue(&'static str),
    // Settings -> Hotkeys
    RecordHotkey(String),
    ResetHotkeys,
    // Settings -> Routes & Diag + Native Route Center drawer + Web Route Bar/Section Drawer
    OpenRoutesCommunity,
    RoutesTab(RoutesDrawerTab),
    ToggleRouteSectionsDrawer,
    FocusActiveRouteSection,
    FocusAllRouteSections,
    ExportActiveRoute { only_enabled: bool },
    SaveActiveRoute,
    ToggleRouteResetMenu,
    ResetRouteSection(usize),
    SelectRouteSection(usize),
    ToggleRouteSectionEnabled(usize),
    RouteSectionsEnableAll,
    RouteSectionsOnlyActive,
    ToggleRouteSectionsHideDone,
    FocusRouteSectionSearch,
    ClearRouteSectionSearch,
    ImportRouteFiles,
    FocusRouteShareUrl,
    ClearRouteShareUrl,
    ImportRouteShareUrl,
    FocusRouteSearch,
    ClearRouteSearch,
    SubmitRouteSearch,
    RefreshRoutes,
    OpenRoutesFolder,
    ToggleRouteAutoPass,
    ToggleRouteAutoDetour,
    ResetActiveRoute,
    RoutePrev,
    RouteNext,
    RouteClear,
    LoadSavedRoute(String),
    ResetSavedRoute(String),
    DeleteSavedRoute(String),
    BuildTspFromVisiblePins,
    SetCommCategory(String),
    ToggleCommCurrentMapOnly,
    ToggleCommSkipMarked,
    CommLoadMore,
    CommPreviewPack(usize),
    CommDownloadPack(usize),
    CommPreviewBack,
    CommPreviewPreset(u8),
    CommPreviewTogglePath(String),
    CommPreviewDownloadSelected,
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

#[derive(Debug, Clone, PartialEq)]
pub enum WorldMapAction {
    SelectMap(i32),
    SelectArea(i32),
    ToggleWaypoints,
    SelectPin { map_id: i32, pin_id: String },
    ClearSelection,
    TogglePinMark { map_id: i32, pin_id: String },
    TogglePinLock { map_id: i32, pin_id: String },
    NextPinSuggestion { map_id: i32, pin_id: String },
    OpenGuideVideo(String),
    ToggleLabel { map_id: i32, label_id: u32 },
    ToggleFocusLabel { map_id: i32, label_id: u32 },
    ClearFocusKeys,
    UnlockTarget,
    SetManualLocation {
        map_id: i32,
        lat: f64,
        lng: f64,
        is_underground: bool,
        floor_id: Option<i32>,
        lock_floor: bool,
    },
    UnlockManualFloor,
    ClearFilters { map_id: i32 },
    ToggleShowMarked,
    SyncFiltersFromWeb { map_id: i32 },
    SavePreset { map_id: i32, name: String },
    ApplyPreset { map_id: i32, name: String },
    DeletePreset { map_id: i32, name: String },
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
    EditHudLayout,
    ToggleGuideCard,
    CycleGuideZoom,
    SetGuideSource(String),
    CycleMmapMode,
    ToggleCaptureVisible,
    ToggleCombatAutoFade,
    ToggleVideoFollow,
    ToggleLiveRadar,
    RadarZoomStep(i8),
    RadarOpacityStep(i8),
    LaunchBorderless,
    CheckAppUpdate,
    SyncMapData,
    ToggleAutostart,
    ToggleLanCompanion,
    ResetLayout,
    ToggleAudioMaster,
    PreviewAudioVolume(i32),
    SetAudioVolume(i32),
    TestSound,
    ToggleAudioCue(&'static str),
    SetHotkey { action: String, binding: String },
    SetRecordingHotkey(bool),
    ResetHotkeys,
    RoutePrev,
    RouteNext,
    RouteClear,
    ResetActiveRoute,
    ResetRouteSection(usize),
    SelectRouteSection(usize),
    SetRouteSectionsEnabled(Vec<usize>),
    ExportActiveRoute { only_enabled: bool },
    SaveActiveRoute,
    ImportRouteFiles,
    ImportRouteShareUrl(String),
    LoadSavedRoute(String),
    ResetSavedRoute(String),
    DeleteSavedRoute(String),
    OpenRoutesFolder,
    RefreshSavedRoutes,
    ToggleRouteAutoPass,
    ToggleRouteAutoDetour,
    ToggleCommSkipMarked,
    BuildTspFromVisiblePins { map_id: i32 },
    FetchCommunityCatalog {
        category: String,
        map_id: Option<i32>,
        query: String,
        offset: usize,
        refresh: bool,
    },
    PreviewCommunityPack {
        source: String,
        pack_id: String,
        map_id: Option<i32>,
    },
    CloseCommunityPreview,
    DownloadCommunityPack {
        source: String,
        pack_id: String,
        map_id: Option<i32>,
        title: String,
        share_url: Option<String>,
        selected_paths: Vec<String>,
    },
    ClearPendingSync,
    DiagCapture { note: String },
    DiagSaveZip { note: String },
    DiagOpenFolder,
    Closed,
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub lx: f32,
    pub ly: f32,
    pub world_wx: f64,
    pub world_wy: f64,
}

#[derive(Debug, Clone)]
pub struct InlineToast {
    pub text: String,
    pub accent: [u8; 4],
    pub until: std::time::Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LivePlayerPose {
    pub map_id: i32,
    pub pos: Option<(f64, f64)>,
    pub body_deg: Option<f64>,
    pub cam_deg: Option<f64>,
    pub is_underground: bool,
    pub floor_id: Option<i32>,
    pub floor_short: String,
}

#[derive(Debug, Clone)]
pub struct WorldMapUiState {
    pub camera: ViewportCamera,
    pub follow_player: bool,
    pub floor_view_mode: FloorViewMode,
    pub view_underground: bool,
    pub selected_floor_id: Option<i32>,
    pub sidebar_collapsed: bool,
    pub empty_guide_dismissed: bool,
    pub region_picker_open: bool,
    pub lang_menu_open: bool,
    pub active_rail_scroll_y: f32,
    pub active_rail_max_scroll_y: f32,
    pub group_rail_scroll_y: f32,
    pub group_rail_max_scroll_y: f32,
    pub right_drawer: RightDrawerMode,
    pub selected_pin_id: Option<String>,
    pub context_menu: Option<ContextMenuState>,
    pub inline_toast: Option<InlineToast>,
    pub skip_pin_hits: bool,
    pub live_pose_override: Option<LivePlayerPose>,
    // Sidebar pin search & virtualized scroll
    pub focused_input: Option<InputField>,
    pub input_caret: usize,
    pub input_select_all: bool,
    pub search_query: String,
    pub ime_composition: String,
    pub selected_only: bool,
    pub collapsed_groups: BTreeSet<u32>,
    pub sidebar_scroll_y: f32,
    pub sidebar_max_scroll_y: f32,
    // Settings & Routes drawer scroll, recording, confirms, slider
    pub drawer_scroll_y: f32,
    pub drawer_max_scroll_y: f32,
    pub route_search_query: String,
    pub route_sec_search_query: String,
    pub route_sec_hide_done: bool,
    pub route_reset_menu_open: bool,
    pub route_share_url_query: String,
    pub delete_route_confirm: Option<String>,
    pub comm_category: String,
    pub comm_current_map_only: bool,
    pub comm_preview_pack_key: Option<String>,
    pub comm_preview_overrides: BTreeMap<String, bool>,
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
    pub hovered_pin_id: Option<String>,
    pub manual_pick_mode: bool,
    pub manual_lock_floor: bool,
    pub fast_interactive: bool,
    pub dragging: bool,
    pub drag_origin_px: (f32, f32),
    pub drag_origin_world: (f64, f64),
    pub drag_moved: bool,
    pub last_paint_ms: f32,
    pub assets_loading: bool,
    /// Smoothed VSync-interpolated player pose `(map_id, wx, wy, body_deg, cam_deg)` driven by
    /// the Win32 DWM-VSync loop so the arrow & camera cone glide at 60/120/144+ FPS.
    pub smooth_player: Option<(i32, f64, f64, f64, f64)>,
    pub player_gliding: bool,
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
            floor_view_mode: FloorViewMode::FollowPlayer,
            view_underground: false,
            selected_floor_id: None,
            sidebar_collapsed: false,
            empty_guide_dismissed: false,
            region_picker_open: false,
            lang_menu_open: false,
            active_rail_scroll_y: 0.0,
            active_rail_max_scroll_y: 0.0,
            group_rail_scroll_y: 0.0,
            group_rail_max_scroll_y: 0.0,
            right_drawer: RightDrawerMode::None,
            selected_pin_id: None,
            context_menu: None,
            inline_toast: None,
            skip_pin_hits: false,
            live_pose_override: None,
            focused_input: None,
            input_caret: 0,
            input_select_all: false,
            search_query: String::new(),
            ime_composition: String::new(),
            selected_only: false,
            collapsed_groups: BTreeSet::new(),
            sidebar_scroll_y: 0.0,
            sidebar_max_scroll_y: 0.0,
            drawer_scroll_y: 0.0,
            drawer_max_scroll_y: 0.0,
            route_search_query: String::new(),
            route_sec_search_query: String::new(),
            route_sec_hide_done: false,
            route_reset_menu_open: false,
            route_share_url_query: String::new(),
            delete_route_confirm: None,
            comm_category: "all".to_owned(),
            comm_current_map_only: false,
            comm_preview_pack_key: None,
            comm_preview_overrides: BTreeMap::new(),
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
            hovered_pin_id: None,
            manual_pick_mode: false,
            manual_lock_floor: false,
            fast_interactive: false,
            dragging: false,
            drag_origin_px: (0.0, 0.0),
            drag_origin_world: (0.0, 0.0),
            drag_moved: false,
            last_paint_ms: 0.0,
            assets_loading: false,
            smooth_player: None,
            player_gliding: false,
        }
    }
}

impl WorldMapUiState {
    pub fn reset_confirms(&mut self) {
        self.quit_confirm_armed = false;
        self.reset_hk_confirm_armed = false;
        self.clear_route_confirm_armed = false;
        self.clear_pending_confirm_armed = false;
        self.delete_route_confirm = None;
        self.route_reset_menu_open = false;
        self.lang_menu_open = false;
    }

    pub fn focus_field(&mut self, field: InputField) {
        self.focused_input = Some(field);
        self.ime_composition.clear();
        self.input_select_all = false;
        self.input_caret = self.focused_buffer_ref(field).chars().count();
    }

    pub fn blur_input(&mut self) {
        self.focused_input = None;
        self.input_select_all = false;
        self.ime_composition.clear();
    }

    fn focused_buffer_ref(&self, field: InputField) -> &str {
        match field {
            InputField::SearchPins => &self.search_query,
            InputField::RouteSearch => &self.route_search_query,
            InputField::RouteSectionSearch => &self.route_sec_search_query,
            InputField::RouteShareUrl => &self.route_share_url_query,
            InputField::DiagNote => &self.diag_note,
        }
    }

    pub fn focused_text(&self) -> Option<&str> {
        self.focused_input.map(|f| self.focused_buffer_ref(f))
    }

    pub fn select_all_focused(&mut self) {
        if self.focused_input.is_some() {
            self.input_select_all = true;
        }
    }

    pub fn clear_focused_text(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        match field {
            InputField::SearchPins => {
                self.search_query.clear();
                self.sidebar_scroll_y = 0.0;
            }
            InputField::RouteSearch => {
                self.route_search_query.clear();
                self.drawer_scroll_y = 0.0;
            }
            InputField::RouteSectionSearch => {
                self.route_sec_search_query.clear();
                self.drawer_scroll_y = 0.0;
            }
            InputField::RouteShareUrl => self.route_share_url_query.clear(),
            InputField::DiagNote => self.diag_note.clear(),
        }
        self.input_caret = 0;
        self.input_select_all = false;
    }

    pub fn move_caret(&mut self, delta: isize) {
        let Some(field) = self.focused_input else {
            return;
        };
        let len = self.focused_buffer_ref(field).chars().count() as isize;
        self.input_select_all = false;
        self.input_caret = (self.input_caret as isize + delta).clamp(0, len) as usize;
    }

    pub fn move_caret_home(&mut self) {
        if self.focused_input.is_some() {
            self.input_select_all = false;
            self.input_caret = 0;
        }
    }

    pub fn move_caret_end(&mut self) {
        if let Some(field) = self.focused_input {
            self.input_select_all = false;
            self.input_caret = self.focused_buffer_ref(field).chars().count();
        }
    }

    pub fn delete_forward(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        if self.input_select_all {
            self.clear_focused_text();
            return;
        }
        let caret = self.input_caret;
        let buf = match field {
            InputField::SearchPins => &mut self.search_query,
            InputField::RouteSearch => &mut self.route_search_query,
            InputField::RouteSectionSearch => &mut self.route_sec_search_query,
            InputField::RouteShareUrl => &mut self.route_share_url_query,
            InputField::DiagNote => &mut self.diag_note,
        };
        let chars_len = buf.chars().count();
        if caret < chars_len
            && let Some((byte_idx, ch)) = buf.char_indices().nth(caret)
        {
            buf.replace_range(byte_idx..byte_idx + ch.len_utf8(), "");
        }
    }

    pub fn delete_word_back(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        if self.input_select_all {
            self.clear_focused_text();
            return;
        }
        let mut caret = self.input_caret;
        let buf = match field {
            InputField::SearchPins => &mut self.search_query,
            InputField::RouteSearch => &mut self.route_search_query,
            InputField::RouteSectionSearch => &mut self.route_sec_search_query,
            InputField::RouteShareUrl => &mut self.route_share_url_query,
            InputField::DiagNote => &mut self.diag_note,
        };
        let chars: Vec<(usize, char)> = buf.char_indices().collect();
        caret = caret.min(chars.len());
        let mut start = caret;
        while start > 0 && chars[start - 1].1.is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].1.is_whitespace() {
            start -= 1;
        }
        if start < caret {
            let b0 = chars[start].0;
            let b1 = chars.get(caret).map_or(buf.len(), |(i, _)| *i);
            buf.replace_range(b0..b1, "");
            self.input_caret = start;
        }
    }

    pub fn scroll_group_rail_by(&mut self, delta_y: f32) {
        self.group_rail_scroll_y = (self.group_rail_scroll_y + delta_y)
            .clamp(0.0, self.group_rail_max_scroll_y.max(0.0));
    }

    pub fn effective_route_search_text(&self) -> String {
        if self.focused_input == Some(InputField::RouteSearch) && !self.ime_composition.is_empty() {
            format!("{}{}", self.route_search_query, self.ime_composition)
        } else {
            self.route_search_query.clone()
        }
    }

    pub fn effective_route_sec_search_text(&self) -> String {
        if self.focused_input == Some(InputField::RouteSectionSearch)
            && !self.ime_composition.is_empty()
        {
            format!("{}{}", self.route_sec_search_query, self.ime_composition)
        } else {
            self.route_sec_search_query.clone()
        }
    }

    pub fn effective_route_share_url_text(&self) -> String {
        if self.focused_input == Some(InputField::RouteShareUrl)
            && !self.ime_composition.is_empty()
        {
            format!("{}{}", self.route_share_url_query, self.ime_composition)
        } else {
            self.route_share_url_query.clone()
        }
    }

    pub fn scroll_active_rail_by(&mut self, delta_y: f32) {
        self.active_rail_scroll_y = (self.active_rail_scroll_y + delta_y)
            .clamp(0.0, self.active_rail_max_scroll_y.max(0.0));
    }

    /// Fits camera cleanly around a set of `(wx, wy)` world coordinates with breathing margin.
    pub fn fit_world_points(&mut self, pts: &[(f64, f64)], map_w: f32, map_h: f32, dpi: f32) {
        if pts.is_empty() {
            return;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(x, y) in pts {
            if x.is_finite() && y.is_finite() && x.abs() <= 1e6 && y.abs() <= 1e6 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
        if !min_x.is_finite() || !min_y.is_finite() {
            return;
        }
        self.follow_player = false;
        self.camera.center_wx = min_x + (max_x - min_x) * 0.5;
        self.camera.center_wy = min_y + (max_y - min_y) * 0.5;
        let span_x = (max_x - min_x).max(80.0);
        let span_y = (max_y - min_y).max(80.0);
        let avail_w = f64::from((map_w * 0.72).max(200.0) * dpi.max(0.75));
        let avail_h = f64::from((map_h * 0.68).max(180.0) * dpi.max(0.75));
        let scale_px = (avail_w / span_x).min(avail_h / span_y);
        let raw_zoom = (scale_px / f64::from(dpi.max(0.75))).max(1e-6).log2();
        self.camera.zoom = raw_zoom.clamp(WM_MIN_ZOOM, 0.8);
    }

    pub fn preview_segment_selected(
        &self,
        pack_key: &str,
        rel_path: &str,
        default_selected: bool,
    ) -> bool {
        if self.comm_preview_pack_key.as_deref() == Some(pack_key)
            && let Some(&ov) = self.comm_preview_overrides.get(rel_path)
        {
            return ov;
        }
        default_selected
    }

    pub fn collect_preview_selected_paths(&self, preview: &CommunityPreviewUiData) -> Vec<String> {
        let key = format!("{}:{}", preview.source, preview.pack_id);
        let mut out = Vec::new();
        for br in &preview.branches {
            for seg in &br.segments {
                if self.preview_segment_selected(&key, &seg.rel_path, seg.default_selected) {
                    out.push(seg.rel_path.clone());
                }
            }
        }
        out
    }

    pub fn build_comm_catalog_action(
        &self,
        viewed_map_id: i32,
        offset: usize,
        refresh: bool,
    ) -> WorldMapAction {
        WorldMapAction::FetchCommunityCatalog {
            category: self.comm_category.clone(),
            map_id: self.comm_current_map_only.then_some(viewed_map_id),
            query: self.route_search_query.trim().to_owned(),
            offset,
            refresh,
        }
    }

    pub fn show_toast(&mut self, text: impl Into<String>, accent: [u8; 4]) {
        self.inline_toast = Some(InlineToast {
            text: text.into(),
            accent,
            until: std::time::Instant::now() + std::time::Duration::from_millis(2400),
        });
    }

    pub fn active_toast(&self) -> Option<&InlineToast> {
        self.inline_toast
            .as_ref()
            .filter(|t| std::time::Instant::now() < t.until)
    }

    pub fn clear_expired_toast(&mut self) -> bool {
        if self
            .inline_toast
            .as_ref()
            .is_some_and(|t| std::time::Instant::now() >= t.until)
        {
            self.inline_toast = None;
            true
        } else {
            false
        }
    }

    pub fn effective_search_text(&self) -> String {
        if self.focused_input == Some(InputField::SearchPins) && !self.ime_composition.is_empty() {
            format!("{}{}", self.search_query, self.ime_composition)
        } else {
            self.search_query.clone()
        }
    }

    pub fn append_text(&mut self, text: &str) {
        let Some(field) = self.focused_input else {
            return;
        };
        if self.input_select_all {
            self.clear_focused_text();
        }
        let caret = self.input_caret;
        let (buf, cap) = match field {
            InputField::SearchPins => (&mut self.search_query, MAX_SEARCH_CHARS),
            InputField::RouteSearch => (&mut self.route_search_query, MAX_SEARCH_CHARS),
            InputField::RouteSectionSearch => (&mut self.route_sec_search_query, MAX_SEARCH_CHARS),
            InputField::RouteShareUrl => (&mut self.route_share_url_query, 1024),
            InputField::DiagNote => (&mut self.diag_note, MAX_DIAG_NOTE_CHARS),
        };
        let mut cur_chars = buf.chars().count();
        let insert_at = caret.min(cur_chars);
        let mut insert_buf = String::new();
        let mut inserted_chars = 0usize;
        for ch in text.chars() {
            if ch.is_control() && ch != '\n' {
                continue;
            }
            if matches!(
                field,
                InputField::SearchPins
                    | InputField::RouteSearch
                    | InputField::RouteSectionSearch
                    | InputField::RouteShareUrl
            ) && ch == '\n'
            {
                continue;
            }
            if cur_chars >= cap {
                break;
            }
            insert_buf.push(ch);
            cur_chars += 1;
            inserted_chars += 1;
        }
        if inserted_chars > 0 {
            let byte_pos = buf
                .char_indices()
                .nth(insert_at)
                .map_or(buf.len(), |(i, _)| i);
            buf.insert_str(byte_pos, &insert_buf);
            self.input_caret = insert_at + inserted_chars;
        }
        if field == InputField::SearchPins {
            self.sidebar_scroll_y = 0.0;
        } else if matches!(
            field,
            InputField::RouteSearch | InputField::RouteSectionSearch
        ) {
            self.drawer_scroll_y = 0.0;
        }
    }

    pub fn backspace(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        if self.input_select_all {
            self.clear_focused_text();
            return;
        }
        let caret = self.input_caret;
        let buf = match field {
            InputField::SearchPins => &mut self.search_query,
            InputField::RouteSearch => &mut self.route_search_query,
            InputField::RouteSectionSearch => &mut self.route_sec_search_query,
            InputField::RouteShareUrl => &mut self.route_share_url_query,
            InputField::DiagNote => &mut self.diag_note,
        };
        let char_len = buf.chars().count();
        let pos = caret.min(char_len);
        if pos > 0
            && let Some((byte_idx, ch)) = buf.char_indices().nth(pos - 1)
        {
            buf.replace_range(byte_idx..byte_idx + ch.len_utf8(), "");
            self.input_caret = pos - 1;
        }
        if field == InputField::SearchPins {
            self.sidebar_scroll_y = 0.0;
        } else if matches!(
            field,
            InputField::RouteSearch | InputField::RouteSectionSearch
        ) {
            self.drawer_scroll_y = 0.0;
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
            if force || self.floor_view_mode == FloorViewMode::FollowPlayer {
                self.floor_view_mode = FloorViewMode::FollowPlayer;
                self.view_underground = snapshot.player_is_underground;
                self.selected_floor_id = if snapshot.player_is_underground {
                    snapshot.player_floor_id
                } else {
                    None
                };
            }
        }
    }

    /// Centers camera appropriately right after `viewed_map_id` changes:
    /// snaps to player position when returning to the player's map, or centers on the
    /// new map's real landmass center when browsing another region (never blank ocean).
    pub fn reset_camera_for_map(&mut self, snapshot: &WorldMapSnapshot) {
        if snapshot.viewed_map_id == snapshot.player_map_id
            && snapshot.player_pos.is_some()
            && self.follow_player
        {
            self.sync_to_player(snapshot, true);
            if self.camera.zoom < -2.4 {
                self.camera.zoom = WM_DEFAULT_ZOOM;
            }
        } else {
            let (cx, cy) = snapshot.map_default_center;
            if cx.is_finite() && cy.is_finite() {
                self.camera.center_wx = cx;
                self.camera.center_wy = cy;
            }
            self.camera.zoom = self.camera.zoom.clamp(-2.4, -0.8);
            self.floor_view_mode = FloorViewMode::Surface;
            self.view_underground = false;
            self.selected_floor_id = None;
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
        let keeps_del_route = matches!(target, WorldMapHitTarget::DeleteSavedRoute(_));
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
        if !keeps_del_route {
            self.delete_route_confirm = None;
        }
        if !matches!(target, WorldMapHitTarget::RecordHotkey(_)) {
            self.recording_hotkey = None;
        }
        if !matches!(target, WorldMapHitTarget::ToggleRouteResetMenu) {
            self.route_reset_menu_open = false;
        }
        if !matches!(target, WorldMapHitTarget::ToggleRegionPicker) {
            self.region_picker_open = false;
        }
        if !matches!(target, WorldMapHitTarget::ToggleLangMenu) {
            self.lang_menu_open = false;
        }
        let ctx_snapshot = self.context_menu.take();

        match target {
            WorldMapHitTarget::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                if self.sidebar_collapsed {
                    self.region_picker_open = false;
                    if self.focused_input == Some(InputField::SearchPins) {
                        self.focused_input = None;
                        self.ime_composition.clear();
                    }
                }
                None
            }
            WorldMapHitTarget::ToggleRegionPicker => {
                self.region_picker_open = !self.region_picker_open;
                None
            }
            WorldMapHitTarget::SelectMap(mid) => {
                self.region_picker_open = false;
                self.selected_pin_id = None;
                self.floor_view_mode = FloorViewMode::Surface;
                self.selected_floor_id = None;
                self.view_underground = false;
                self.sidebar_scroll_y = 0.0;
                self.collapsed_groups.clear();
                if matches!(self.right_drawer, RightDrawerMode::PinDetail(_)) {
                    self.right_drawer = RightDrawerMode::None;
                }
                self.follow_player = mid == snapshot.player_map_id;
                if self.follow_player {
                    self.floor_view_mode = FloorViewMode::FollowPlayer;
                }
                Some(WorldMapAction::SelectMap(mid))
            }
            WorldMapHitTarget::SelectArea(aid) => {
                self.region_picker_open = false;
                self.selected_pin_id = None;
                self.floor_view_mode = FloorViewMode::Surface;
                self.selected_floor_id = None;
                self.view_underground = false;
                self.sidebar_scroll_y = 0.0;
                if matches!(self.right_drawer, RightDrawerMode::PinDetail(_)) {
                    self.right_drawer = RightDrawerMode::None;
                }
                if aid > 0
                    && let Some(area) = snapshot.areas.iter().find(|a| a.area_id == aid)
                    && area.center_wx.is_finite()
                    && area.center_wy.is_finite()
                {
                    self.follow_player = false;
                    self.camera.center_wx = area.center_wx;
                    self.camera.center_wy = area.center_wy;
                    self.camera.zoom = WM_DEFAULT_ZOOM;
                } else if aid == 0 && snapshot.player_map_id == 2 && snapshot.player_pos.is_some() {
                    self.follow_player = true;
                    self.floor_view_mode = FloorViewMode::FollowPlayer;
                }
                Some(WorldMapAction::SelectArea(aid))
            }
            WorldMapHitTarget::JumpToGroup(gid) => {
                self.collapsed_groups.remove(&gid);
                let rows = build_visible_pin_rows(snapshot, self);
                let mut y = 0.0f32;
                for row in rows {
                    match row {
                        VirtualPinRow::GroupHeader { group_id, .. } => {
                            if group_id == gid {
                                self.sidebar_scroll_y =
                                    y.clamp(0.0, self.sidebar_max_scroll_y.max(0.0));
                                break;
                            }
                            y += 30.0;
                        }
                        VirtualPinRow::CategoryPair { right, .. } => {
                            y += if right.is_some() { 76.0 } else { 38.0 };
                        }
                    }
                }
                None
            }
            WorldMapHitTarget::ToggleWaypoints => Some(WorldMapAction::ToggleWaypoints),
            WorldMapHitTarget::FocusSearch => {
                self.focus_field(InputField::SearchPins);
                None
            }
            WorldMapHitTarget::ClearSearch => {
                self.search_query.clear();
                self.ime_composition.clear();
                if self.focused_input == Some(InputField::SearchPins) {
                    self.input_caret = 0;
                    self.input_select_all = false;
                }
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
            WorldMapHitTarget::SyncFiltersFromWeb => Some(WorldMapAction::SyncFiltersFromWeb {
                map_id: snapshot.viewed_map_id,
            }),
            WorldMapHitTarget::DismissEmptyGuide => {
                self.empty_guide_dismissed = true;
                None
            }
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
            WorldMapHitTarget::DeletePreset(name) => Some(WorldMapAction::DeletePreset {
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
            WorldMapHitTarget::ToggleFocusLabel(lid) => Some(WorldMapAction::ToggleFocusLabel {
                map_id: snapshot.viewed_map_id,
                label_id: lid,
            }),
            WorldMapHitTarget::ClearFocusKeys => Some(WorldMapAction::ClearFocusKeys),
            WorldMapHitTarget::FocusMatchingPin(pin_id) => {
                if let Some(pin) = snapshot.pins.iter().find(|p| p.id == pin_id) {
                    self.follow_player = false;
                    self.camera.center_wx = pin.lng;
                    self.camera.center_wy = pin.lat;
                    if self.camera.zoom < -0.4 {
                        self.camera.zoom = -0.4;
                    }
                    if pin.is_underground {
                        if let Some(fid) = pin.floor_id.as_deref().and_then(|s| s.parse::<i32>().ok()) {
                            self.floor_view_mode = FloorViewMode::Floor(fid);
                            self.view_underground = true;
                            self.selected_floor_id = Some(fid);
                        }
                    } else {
                        self.floor_view_mode = FloorViewMode::Surface;
                        self.view_underground = false;
                        self.selected_floor_id = None;
                    }
                }
                self.selected_pin_id = Some(pin_id.clone());
                self.right_drawer = RightDrawerMode::PinDetail(pin_id.clone());
                self.drawer_scroll_y = 0.0;
                self.blur_input();
                Some(WorldMapAction::SelectPin {
                    map_id: snapshot.viewed_map_id,
                    pin_id,
                })
            }
            WorldMapHitTarget::ToggleEngineActive => {
                Some(WorldMapAction::SetEngineActive(!snapshot.engine_active))
            }
            WorldMapHitTarget::ToggleLangMenu => {
                self.lang_menu_open = !self.lang_menu_open;
                None
            }
            WorldMapHitTarget::SelectLanguage(lang) => {
                self.lang_menu_open = false;
                Some(WorldMapAction::SetLanguage(lang))
            }
            WorldMapHitTarget::ToggleRoutesDrawer => {
                if matches!(self.right_drawer, RightDrawerMode::Routes(_)) {
                    self.right_drawer = RightDrawerMode::None;
                    if self.focused_input == Some(InputField::RouteSearch) {
                        self.focused_input = None;
                        self.ime_composition.clear();
                    }
                    None
                } else {
                    self.selected_pin_id = None;
                    self.drawer_scroll_y = 0.0;
                    self.focused_input = None;
                    self.ime_composition.clear();
                    let tab = if snapshot.saved_route_rows.is_empty() && snapshot.saved_routes.is_empty() {
                        RoutesDrawerTab::Community
                    } else {
                        RoutesDrawerTab::Library
                    };
                    self.right_drawer = RightDrawerMode::Routes(tab);
                    if tab == RoutesDrawerTab::Community && snapshot.comm_packs.is_empty() && !snapshot.comm_loading {
                        Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
                    } else {
                        Some(WorldMapAction::RefreshSavedRoutes)
                    }
                }
            }
            WorldMapHitTarget::OpenRoutesCommunity => {
                self.selected_pin_id = None;
                self.drawer_scroll_y = 0.0;
                self.focused_input = None;
                self.ime_composition.clear();
                self.right_drawer = RightDrawerMode::Routes(RoutesDrawerTab::Community);
                if snapshot.comm_packs.is_empty() && !snapshot.comm_loading {
                    Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
                } else {
                    None
                }
            }
            WorldMapHitTarget::RoutesTab(tab) => {
                self.right_drawer = RightDrawerMode::Routes(tab);
                self.drawer_scroll_y = 0.0;
                self.blur_input();
                if tab == RoutesDrawerTab::Community && snapshot.comm_packs.is_empty() && !snapshot.comm_loading {
                    Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
                } else if tab == RoutesDrawerTab::Library {
                    Some(WorldMapAction::RefreshSavedRoutes)
                } else {
                    None
                }
            }
            WorldMapHitTarget::ToggleRouteSectionsDrawer => {
                if matches!(self.right_drawer, RightDrawerMode::RouteSections) {
                    self.right_drawer = RightDrawerMode::None;
                    self.blur_input();
                } else {
                    self.selected_pin_id = None;
                    self.drawer_scroll_y = 0.0;
                    self.blur_input();
                    self.right_drawer = RightDrawerMode::RouteSections;
                }
                None
            }
            WorldMapHitTarget::FocusActiveRouteSection => {
                let mut pts: Vec<(f64, f64)> = snapshot
                    .route_active_stops
                    .iter()
                    .map(|s| (s.lng, s.lat))
                    .collect();
                if let Some((a, b)) = snapshot.route_teleport_leg {
                    pts.push(a);
                    pts.push(b);
                }
                if !pts.is_empty() {
                    let sb_w = if self.sidebar_collapsed { 24.0 } else { SIDEBAR_W + 24.0 };
                    let dr_w = if matches!(self.right_drawer, RightDrawerMode::None) { 56.0 } else { DRAWER_W + 64.0 };
                    let mw = (self.camera.width as f32 / self.camera.dpi_scale.max(0.75) - sb_w - dr_w).max(320.0);
                    let mh = (self.camera.height as f32 / self.camera.dpi_scale.max(0.75) - 120.0).max(240.0);
                    self.fit_world_points(&pts, mw, mh, self.camera.dpi_scale.max(0.75));
                }
                None
            }
            WorldMapHitTarget::FocusAllRouteSections => {
                let mut pts: Vec<(f64, f64)> = snapshot
                    .route_active_stops
                    .iter()
                    .map(|s| (s.lng, s.lat))
                    .collect();
                for b in &snapshot.route_overview_badges {
                    pts.push((b.lng, b.lat));
                }
                for l in snapshot.route_legs.iter() {
                    pts.push((l.from_lng, l.from_lat));
                    pts.push((l.to_lng, l.to_lat));
                }
                if !pts.is_empty() {
                    let sb_w = if self.sidebar_collapsed { 24.0 } else { SIDEBAR_W + 24.0 };
                    let dr_w = if matches!(self.right_drawer, RightDrawerMode::None) { 56.0 } else { DRAWER_W + 64.0 };
                    let mw = (self.camera.width as f32 / self.camera.dpi_scale.max(0.75) - sb_w - dr_w).max(320.0);
                    let mh = (self.camera.height as f32 / self.camera.dpi_scale.max(0.75) - 120.0).max(240.0);
                    self.fit_world_points(&pts, mw, mh, self.camera.dpi_scale.max(0.75));
                }
                None
            }
            WorldMapHitTarget::ExportActiveRoute { only_enabled } => {
                Some(WorldMapAction::ExportActiveRoute { only_enabled })
            }
            WorldMapHitTarget::SaveActiveRoute => Some(WorldMapAction::SaveActiveRoute),
            WorldMapHitTarget::ToggleRouteResetMenu => {
                self.route_reset_menu_open = !self.route_reset_menu_open;
                None
            }
            WorldMapHitTarget::ResetRouteSection(idx) => {
                self.route_reset_menu_open = false;
                Some(WorldMapAction::ResetRouteSection(idx))
            }
            WorldMapHitTarget::SelectRouteSection(idx) => {
                self.follow_player = false;
                if let Some(badge) = snapshot
                    .route_overview_badges
                    .iter()
                    .find(|b| b.section_index == idx)
                    && badge.lat.is_finite()
                    && badge.lng.is_finite()
                {
                    self.camera.center_wx = badge.lng;
                    self.camera.center_wy = badge.lat;
                    if self.camera.zoom < -0.7 {
                        self.camera.zoom = -0.7;
                    }
                }
                Some(WorldMapAction::SelectRouteSection(idx))
            }
            WorldMapHitTarget::ToggleRouteSectionEnabled(idx) => {
                let mut disabled: Vec<usize> = snapshot
                    .route_sections
                    .iter()
                    .filter(|s| !s.enabled)
                    .map(|s| s.index)
                    .collect();
                if let Some(pos) = disabled.iter().position(|&d| d == idx) {
                    disabled.remove(pos);
                } else {
                    disabled.push(idx);
                }
                disabled.sort_unstable();
                disabled.dedup();
                Some(WorldMapAction::SetRouteSectionsEnabled(disabled))
            }
            WorldMapHitTarget::RouteSectionsEnableAll => {
                Some(WorldMapAction::SetRouteSectionsEnabled(Vec::new()))
            }
            WorldMapHitTarget::RouteSectionsOnlyActive => {
                let disabled: Vec<usize> = snapshot
                    .route_sections
                    .iter()
                    .map(|s| s.index)
                    .filter(|&i| i != snapshot.route_section_idx)
                    .collect();
                Some(WorldMapAction::SetRouteSectionsEnabled(disabled))
            }
            WorldMapHitTarget::ToggleRouteSectionsHideDone => {
                self.route_sec_hide_done = !self.route_sec_hide_done;
                self.drawer_scroll_y = 0.0;
                None
            }
            WorldMapHitTarget::FocusRouteSectionSearch => {
                self.focus_field(InputField::RouteSectionSearch);
                None
            }
            WorldMapHitTarget::ClearRouteSectionSearch => {
                self.route_sec_search_query.clear();
                self.ime_composition.clear();
                if self.focused_input == Some(InputField::RouteSectionSearch) {
                    self.input_caret = 0;
                    self.input_select_all = false;
                }
                self.drawer_scroll_y = 0.0;
                None
            }
            WorldMapHitTarget::ImportRouteFiles => Some(WorldMapAction::ImportRouteFiles),
            WorldMapHitTarget::FocusRouteShareUrl => {
                self.focus_field(InputField::RouteShareUrl);
                None
            }
            WorldMapHitTarget::ClearRouteShareUrl => {
                self.route_share_url_query.clear();
                self.ime_composition.clear();
                if self.focused_input == Some(InputField::RouteShareUrl) {
                    self.input_caret = 0;
                    self.input_select_all = false;
                }
                None
            }
            WorldMapHitTarget::ImportRouteShareUrl => {
                let url = self.route_share_url_query.trim().to_owned();
                if url.is_empty() {
                    self.focus_field(InputField::RouteShareUrl);
                    None
                } else {
                    Some(WorldMapAction::ImportRouteShareUrl(url))
                }
            }
            WorldMapHitTarget::FocusRouteSearch => {
                self.focus_field(InputField::RouteSearch);
                None
            }
            WorldMapHitTarget::ClearRouteSearch => {
                self.route_search_query.clear();
                self.ime_composition.clear();
                if self.focused_input == Some(InputField::RouteSearch) {
                    self.input_caret = 0;
                    self.input_select_all = false;
                }
                self.drawer_scroll_y = 0.0;
                if matches!(self.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Community)) {
                    Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
                } else {
                    None
                }
            }
            WorldMapHitTarget::SubmitRouteSearch => {
                self.drawer_scroll_y = 0.0;
                if matches!(self.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Community)) {
                    Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
                } else {
                    None
                }
            }
            WorldMapHitTarget::RefreshRoutes => {
                self.drawer_scroll_y = 0.0;
                if matches!(self.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Community)) {
                    Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, true))
                } else {
                    Some(WorldMapAction::RefreshSavedRoutes)
                }
            }
            WorldMapHitTarget::OpenRoutesFolder => Some(WorldMapAction::OpenRoutesFolder),
            WorldMapHitTarget::ToggleRouteAutoPass => Some(WorldMapAction::ToggleRouteAutoPass),
            WorldMapHitTarget::ToggleRouteAutoDetour => Some(WorldMapAction::ToggleRouteAutoDetour),
            WorldMapHitTarget::ResetActiveRoute => Some(WorldMapAction::ResetActiveRoute),
            WorldMapHitTarget::ResetSavedRoute(fname) => Some(WorldMapAction::ResetSavedRoute(fname)),
            WorldMapHitTarget::DeleteSavedRoute(fname) => {
                if self.delete_route_confirm.as_deref() == Some(fname.as_str()) {
                    self.delete_route_confirm = None;
                    Some(WorldMapAction::DeleteSavedRoute(fname))
                } else {
                    self.delete_route_confirm = Some(fname);
                    None
                }
            }
            WorldMapHitTarget::BuildTspFromVisiblePins => Some(WorldMapAction::BuildTspFromVisiblePins {
                map_id: snapshot.viewed_map_id,
            }),
            WorldMapHitTarget::SetCommCategory(cat) => {
                self.comm_category = cat;
                self.drawer_scroll_y = 0.0;
                Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
            }
            WorldMapHitTarget::ToggleCommCurrentMapOnly => {
                self.comm_current_map_only = !self.comm_current_map_only;
                self.drawer_scroll_y = 0.0;
                Some(self.build_comm_catalog_action(snapshot.viewed_map_id, 0, false))
            }
            WorldMapHitTarget::ToggleCommSkipMarked => Some(WorldMapAction::ToggleCommSkipMarked),
            WorldMapHitTarget::CommLoadMore => {
                Some(self.build_comm_catalog_action(snapshot.viewed_map_id, snapshot.comm_packs.len(), false))
            }
            WorldMapHitTarget::CommPreviewPack(idx) => {
                let pack = snapshot.comm_packs.get(idx)?;
                self.comm_preview_pack_key = Some(format!("{}:{}", pack.source, pack.pack_id));
                self.comm_preview_overrides.clear();
                self.drawer_scroll_y = 0.0;
                Some(WorldMapAction::PreviewCommunityPack {
                    source: pack.source.clone(),
                    pack_id: pack.pack_id.clone(),
                    map_id: (pack.map_id > 0).then_some(pack.map_id),
                })
            }
            WorldMapHitTarget::CommDownloadPack(idx) => {
                let pack = snapshot.comm_packs.get(idx)?;
                Some(WorldMapAction::DownloadCommunityPack {
                    source: pack.source.clone(),
                    pack_id: pack.pack_id.clone(),
                    map_id: (pack.map_id > 0).then_some(pack.map_id),
                    title: pack.title.clone(),
                    share_url: pack.share_url.clone(),
                    selected_paths: Vec::new(),
                })
            }
            WorldMapHitTarget::CommPreviewBack => {
                self.comm_preview_pack_key = None;
                self.comm_preview_overrides.clear();
                self.drawer_scroll_y = 0.0;
                Some(WorldMapAction::CloseCommunityPreview)
            }
            WorldMapHitTarget::CommPreviewPreset(mode) => {
                let prev = snapshot.comm_preview.as_ref()?;
                let key = format!("{}:{}", prev.source, prev.pack_id);
                self.comm_preview_pack_key = Some(key);
                self.comm_preview_overrides.clear();
                if mode == 1 || mode == 2 {
                    let val = mode == 1;
                    for br in &prev.branches {
                        for seg in &br.segments {
                            self.comm_preview_overrides.insert(seg.rel_path.clone(), val);
                        }
                    }
                }
                None
            }
            WorldMapHitTarget::CommPreviewTogglePath(rel_path) => {
                let prev = snapshot.comm_preview.as_ref()?;
                let key = format!("{}:{}", prev.source, prev.pack_id);
                if self.comm_preview_pack_key.as_deref() != Some(key.as_str()) {
                    self.comm_preview_pack_key = Some(key.clone());
                    self.comm_preview_overrides.clear();
                }
                let def = prev
                    .branches
                    .iter()
                    .flat_map(|b| b.segments.iter())
                    .find(|s| s.rel_path == rel_path)
                    .is_some_and(|s| s.default_selected);
                let cur = self.preview_segment_selected(&key, &rel_path, def);
                self.comm_preview_overrides.insert(rel_path, !cur);
                None
            }
            WorldMapHitTarget::CommPreviewDownloadSelected => {
                let prev = snapshot.comm_preview.as_ref()?;
                let paths = self.collect_preview_selected_paths(prev);
                if paths.is_empty() {
                    return None;
                }
                Some(WorldMapAction::DownloadCommunityPack {
                    source: prev.source.clone(),
                    pack_id: prev.pack_id.clone(),
                    map_id: (prev.map_id > 0).then_some(prev.map_id),
                    title: prev.title.clone(),
                    share_url: None,
                    selected_paths: paths,
                })
            }
            WorldMapHitTarget::ToggleSyncDrawer => {
                if matches!(
                    self.right_drawer,
                    RightDrawerMode::Settings(SettingsTab::RoutesDiag)
                ) {
                    self.right_drawer = RightDrawerMode::None;
                    if self.focused_input == Some(InputField::DiagNote) {
                        self.focused_input = None;
                        self.ime_composition.clear();
                    }
                } else {
                    self.selected_pin_id = None;
                    self.drawer_scroll_y = 0.0;
                    self.right_drawer = RightDrawerMode::Settings(SettingsTab::RoutesDiag);
                }
                None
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
                match floor_opt {
                    None => {
                        self.floor_view_mode = FloorViewMode::Surface;
                        self.selected_floor_id = None;
                        self.view_underground = false;
                    }
                    Some(fid) => {
                        self.floor_view_mode = FloorViewMode::Floor(fid);
                        self.selected_floor_id = Some(fid);
                        self.view_underground = true;
                    }
                }
                None
            }
            WorldMapHitTarget::ToggleUnderground => {
                if self.view_underground {
                    self.floor_view_mode = FloorViewMode::Surface;
                    self.view_underground = false;
                    self.selected_floor_id = None;
                } else {
                    self.floor_view_mode = FloorViewMode::FollowPlayer;
                    self.view_underground = true;
                }
                None
            }
            WorldMapHitTarget::ToggleFollow => {
                if snapshot.player_pos.is_none() {
                    self.follow_player = false;
                    let msg = gh_core::i18n::t_lang(
                        "ui.wm.toast.no_pos",
                        Some(&snapshot.lang),
                        &[],
                    );
                    self.show_toast(msg, [0xE0, 0xAB, 0x58, 0xFF]);
                    None
                } else if self.follow_player {
                    self.follow_player = false;
                    None
                } else {
                    self.follow_player = true;
                    self.floor_view_mode = FloorViewMode::FollowPlayer;
                    if snapshot.viewed_map_id != snapshot.player_map_id {
                        let msg = gh_core::i18n::t_lang(
                            "ui.wm.toast.recentered",
                            Some(&snapshot.lang),
                            &[],
                        );
                        self.show_toast(msg, [0x7E, 0xE8, 0xFF, 0xFF]);
                        Some(WorldMapAction::SelectMap(snapshot.player_map_id))
                    } else {
                        self.sync_to_player(snapshot, true);
                        None
                    }
                }
            }
            WorldMapHitTarget::CenterPlayer | WorldMapHitTarget::CtxRecenter => {
                if snapshot.player_pos.is_none() {
                    let msg = gh_core::i18n::t_lang(
                        "ui.wm.toast.no_pos",
                        Some(&snapshot.lang),
                        &[],
                    );
                    self.show_toast(msg, [0xE0, 0xAB, 0x58, 0xFF]);
                    return None;
                }
                self.follow_player = true;
                self.floor_view_mode = FloorViewMode::FollowPlayer;
                if snapshot.viewed_map_id != snapshot.player_map_id {
                    let msg = gh_core::i18n::t_lang(
                        "ui.wm.toast.recentered",
                        Some(&snapshot.lang),
                        &[],
                    );
                    self.show_toast(msg, [0x7E, 0xE8, 0xFF, 0xFF]);
                    Some(WorldMapAction::SelectMap(snapshot.player_map_id))
                } else {
                    self.sync_to_player(snapshot, true);
                    if self.camera.zoom < -2.4 {
                        self.camera.zoom = WM_DEFAULT_ZOOM;
                    }
                    let msg = gh_core::i18n::t_lang(
                        "ui.wm.toast.recentered",
                        Some(&snapshot.lang),
                        &[],
                    );
                    self.show_toast(msg, [0x7E, 0xE8, 0xFF, 0xFF]);
                    None
                }
            }
            WorldMapHitTarget::CtxSetManual { lock_floor } => {
                if let Some(cm) = ctx_snapshot {
                    let is_ug = self.view_underground || self.selected_floor_id.is_some();
                    Some(WorldMapAction::SetManualLocation {
                        map_id: snapshot.viewed_map_id,
                        lat: cm.world_wy,
                        lng: cm.world_wx,
                        is_underground: is_ug,
                        floor_id: self.selected_floor_id,
                        lock_floor: lock_floor || self.selected_floor_id.is_some(),
                    })
                } else {
                    None
                }
            }
            WorldMapHitTarget::CtxUnlockFloor => Some(WorldMapAction::UnlockManualFloor),
            WorldMapHitTarget::FocusLockedTarget => {
                if let Some(ref tgt) = snapshot.target {
                    self.follow_player = false;
                    self.camera.center_wx = tgt.lng;
                    self.camera.center_wy = tgt.lat;
                    if self.camera.zoom < -0.5 {
                        self.camera.zoom = -0.5;
                    }
                    self.selected_pin_id = Some(tgt.id.clone());
                    self.right_drawer = RightDrawerMode::PinDetail(tgt.id.clone());
                    return Some(WorldMapAction::SelectPin {
                        map_id: snapshot.viewed_map_id,
                        pin_id: tgt.id.clone(),
                    });
                }
                None
            }
            WorldMapHitTarget::UnlockTarget => Some(WorldMapAction::UnlockTarget),
            WorldMapHitTarget::ToggleManualPick => {
                self.manual_pick_mode = !self.manual_pick_mode;
                None
            }
            WorldMapHitTarget::ToggleManualLockFloor => {
                self.manual_lock_floor = !self.manual_lock_floor;
                None
            }
            WorldMapHitTarget::UnlockManualFloor => Some(WorldMapAction::UnlockManualFloor),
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
                if matches!(
                    self.focused_input,
                    Some(
                        InputField::DiagNote
                            | InputField::RouteSearch
                            | InputField::RouteSectionSearch
                            | InputField::RouteShareUrl
                    )
                ) {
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
                self.blur_input();
                None
            }
            WorldMapHitTarget::ToggleNoBrowserFallback => {
                Some(WorldMapAction::ToggleNoBrowserFallback)
            }
            WorldMapHitTarget::ToggleAutoSync => Some(WorldMapAction::ToggleAutoSync),
            WorldMapHitTarget::ToggleMinimap360 => Some(WorldMapAction::ToggleMinimap360),
            WorldMapHitTarget::ToggleMiniHud => Some(WorldMapAction::ToggleMiniHud),
            WorldMapHitTarget::CycleHudPos => Some(WorldMapAction::CycleHudPosition),
            WorldMapHitTarget::EditHudLayout => Some(WorldMapAction::EditHudLayout),
            WorldMapHitTarget::ToggleGuideCard => Some(WorldMapAction::ToggleGuideCard),
            WorldMapHitTarget::CycleGuideZoom => Some(WorldMapAction::CycleGuideZoom),
            WorldMapHitTarget::CycleGuideSource => {
                let next = match snapshot.guide_source.as_str() {
                    "auto" => "community",
                    "community" => "hoyolab",
                    _ => "auto",
                };
                Some(WorldMapAction::SetGuideSource(next.to_owned()))
            }
            WorldMapHitTarget::CycleMmapMode => Some(WorldMapAction::CycleMmapMode),
            WorldMapHitTarget::ToggleCaptureVisible => Some(WorldMapAction::ToggleCaptureVisible),
            WorldMapHitTarget::ToggleCombatAutoFade => Some(WorldMapAction::ToggleCombatAutoFade),
            WorldMapHitTarget::ToggleVideoFollow => Some(WorldMapAction::ToggleVideoFollow),
            WorldMapHitTarget::ToggleLiveRadar => Some(WorldMapAction::ToggleLiveRadar),
            WorldMapHitTarget::RadarZoomStep(d) => Some(WorldMapAction::RadarZoomStep(d)),
            WorldMapHitTarget::RadarOpacityStep(d) => Some(WorldMapAction::RadarOpacityStep(d)),
            WorldMapHitTarget::LaunchBorderless => Some(WorldMapAction::LaunchBorderless),
            WorldMapHitTarget::CheckAppUpdate => Some(WorldMapAction::CheckAppUpdate),
            WorldMapHitTarget::SyncMapData => Some(WorldMapAction::SyncMapData),
            WorldMapHitTarget::ToggleAutostart => Some(WorldMapAction::ToggleAutostart),
            WorldMapHitTarget::ToggleLanCompanion => Some(WorldMapAction::ToggleLanCompanion),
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
                self.focus_field(InputField::DiagNote);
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
                let changed = self.selected_pin_id.as_deref() != Some(pin_id.as_str());
                self.selected_pin_id = Some(pin_id.clone());
                self.right_drawer = RightDrawerMode::PinDetail(pin_id.clone());
                if changed {
                    self.drawer_scroll_y = 0.0;
                }
                self.blur_input();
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
                    || (!it.alt_name.is_empty() && fold_search_text(&it.alt_name).contains(&q))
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

/// Returns up to 8 matching individual pins/waypoints when searching `>= 2` chars (or `#id`).
pub fn build_matching_pin_hits(
    snapshot: &WorldMapSnapshot,
    ui: &WorldMapUiState,
) -> Vec<(String, String, bool)> {
    let raw = ui.effective_search_text();
    let trimmed = raw.trim();
    let id_query = trimmed.strip_prefix('#');
    if id_query.is_none() && trimmed.chars().count() < 2 {
        return Vec::new();
    }
    let q = fold_search_text(trimmed);
    let mut out = Vec::new();
    for pin in snapshot.pins.iter() {
        if out.len() >= 8 {
            break;
        }
        let matched = if let Some(id_part) = id_query {
            !id_part.is_empty() && pin.id.contains(id_part)
        } else {
            fold_search_text(&pin.category).contains(&q) || pin.id == trimmed
        };
        if matched {
            let label = if pin.category.is_empty() {
                format!("#{}", pin.id)
            } else {
                format!("{} #{}", pin.category, pin.id)
            };
            out.push((pin.id.clone(), label, pin.marked));
        }
    }
    out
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
