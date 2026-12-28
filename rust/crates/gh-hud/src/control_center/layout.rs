//! View model, interactive UI state, Vietnamese diacritic-folding search, hit testing,
//! and virtualized pin row slicing for the pure-Rust Control Center.

use std::collections::BTreeSet;

pub const LOGICAL_W: f32 = 580.0;
pub const LOGICAL_H: f32 = 680.0;
pub const MAX_SEARCH_CHARS: usize = 128;
pub const MAX_DIAG_NOTE_CHARS: usize = 2000;
pub const MAX_PRESET_NAME_CHARS: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlCenterTab {
    #[default]
    Pins,
    Control,
    Hotkeys,
    RoutesDiag,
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

#[derive(Debug, Clone, Default)]
pub struct ControlCenterSnapshot {
    pub version: String,
    pub lang: String,
    pub engine_active: bool,
    /// `"no_browser_local" | "browser_live" | "browser_disconnected"`
    pub pin_source_mode: String,
    pub current_map_id: i32,
    pub current_map_name: String,
    pub coords_text: String,
    pub floor_badge: String,
    pub sync_provider: String,
    /// Privacy-safe shortened hash badge (e.g. `"hoyolab:78f6…7601"` or `"offline"`). Never raw UID.
    pub sync_account_badge: String,
    pub sync_baseline_count: usize,
    pub sync_pending_ops: usize,
    pub sync_mismatch: bool,
    pub sync_flush_policy: String,
    pub maps: Vec<MapChoice>,
    pub selected_map_id: i32,
    pub catalog_loading: bool,
    pub catalog_available: bool,
    pub pin_index_bytes: usize,
    pub groups: Vec<PinCategoryGroup>,
    pub presets: Vec<String>,
    pub show_marked_on_radar: bool,
    // Control tab settings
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
    // Hotkeys tab
    pub hotkeys: Vec<HotkeyRow>,
    // Routes & Diag tab
    pub active_route_title: Option<String>,
    pub route_section_idx: usize,
    pub route_section_count: usize,
    pub route_done: usize,
    pub route_total: usize,
    pub saved_routes: Vec<(String, String)>,
    pub last_diag_folder: Option<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    CycleLanguage,
    PowerActive,
    PowerStandby,
    PowerQuit,
    OpenWebMap,
    SwitchGame,
    Tab(ControlCenterTab),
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
    // Control tab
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
    // Hotkeys tab
    RecordHotkey(String),
    ResetHotkeys,
    // Routes & Diag tab
    RoutePrev,
    RouteNext,
    RouteClear,
    LoadSavedRoute(String),
    ClearPendingSync,
    FocusDiagNote,
    DiagCapture,
    DiagSaveZip,
    DiagOpenFolder,
    // Footer
    CloseWindow,
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub rect: LogicalRect,
    pub target: HitTarget,
}

/// High-level mutation dispatched from the Control Center UI to `AppState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCenterAction {
    SetLanguage(String),
    SetEngineActive(bool),
    QuitApp,
    OpenWebMap,
    SwitchToGame,
    SelectMap(i32),
    ToggleLabel { map_id: i32, label_id: u32 },
    ClearFilters { map_id: i32 },
    ToggleShowMarked,
    SavePreset { map_id: i32, name: String },
    ApplyPreset { map_id: i32, name: String },
    DownloadCatalog { map_id: i32 },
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
    CloseWindow,
}

#[derive(Debug, Clone, Default)]
pub struct ControlCenterUiState {
    pub active_tab: ControlCenterTab,
    pub focused_input: Option<InputField>,
    pub search_query: String,
    pub ime_composition: String,
    pub selected_only: bool,
    pub collapsed_groups: BTreeSet<u32>,
    pub scroll_y: f32,
    pub max_scroll_y: f32,
    pub hovered_target: Option<HitTarget>,
    pub recording_hotkey: Option<String>,
    pub quit_confirm_armed: bool,
    pub reset_hk_confirm_armed: bool,
    pub clear_route_confirm_armed: bool,
    pub clear_pending_confirm_armed: bool,
    pub diag_note: String,
    pub active_slider_drag: bool,
    pub slider_track_logical: Option<(f32, f32)>,
    pub ime_anchor_logical: (f32, f32),
    pub last_paint_ms: f32,
}

impl ControlCenterUiState {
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
            self.scroll_y = 0.0;
        }
    }

    pub fn backspace(&mut self) {
        let Some(field) = self.focused_input else {
            return;
        };
        match field {
            InputField::SearchPins => {
                self.search_query.pop();
                self.scroll_y = 0.0;
            }
            InputField::DiagNote => {
                self.diag_note.pop();
            }
        }
    }

    pub fn scroll_by(&mut self, delta_y: f32) {
        self.scroll_y = (self.scroll_y + delta_y).clamp(0.0, self.max_scroll_y.max(0.0));
    }

    /// Resolves a hit target into local state transitions and an optional `ControlCenterAction`.
    pub fn apply_hit(
        &mut self,
        target: HitTarget,
        snapshot: &ControlCenterSnapshot,
    ) -> Option<ControlCenterAction> {
        let keeps_quit = matches!(target, HitTarget::PowerQuit);
        let keeps_reset_hk = matches!(target, HitTarget::ResetHotkeys);
        let keeps_clear_route = matches!(target, HitTarget::RouteClear);
        let keeps_clear_pending = matches!(target, HitTarget::ClearPendingSync);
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
        if !matches!(target, HitTarget::RecordHotkey(_)) {
            self.recording_hotkey = None;
        }

        match target {
            HitTarget::CycleLanguage => {
                let next = match snapshot.lang.as_str() {
                    "vi" => "en",
                    "en" => "ja",
                    "ja" => "ru",
                    "ru" => "zh-hans",
                    _ => "vi",
                };
                Some(ControlCenterAction::SetLanguage(next.to_owned()))
            }
            HitTarget::PowerActive => Some(ControlCenterAction::SetEngineActive(true)),
            HitTarget::PowerStandby => Some(ControlCenterAction::SetEngineActive(false)),
            HitTarget::PowerQuit => {
                if self.quit_confirm_armed {
                    self.quit_confirm_armed = false;
                    Some(ControlCenterAction::QuitApp)
                } else {
                    self.quit_confirm_armed = true;
                    None
                }
            }
            HitTarget::OpenWebMap => Some(ControlCenterAction::OpenWebMap),
            HitTarget::SwitchGame => Some(ControlCenterAction::SwitchToGame),
            HitTarget::Tab(tab) => {
                self.active_tab = tab;
                self.focused_input = None;
                self.ime_composition.clear();
                self.scroll_y = 0.0;
                None
            }
            HitTarget::SelectMap(mid) => {
                self.scroll_y = 0.0;
                self.collapsed_groups.clear();
                Some(ControlCenterAction::SelectMap(mid))
            }
            HitTarget::FocusSearch => {
                self.focused_input = Some(InputField::SearchPins);
                None
            }
            HitTarget::ClearSearch => {
                self.search_query.clear();
                self.ime_composition.clear();
                self.scroll_y = 0.0;
                None
            }
            HitTarget::ToggleSelectedOnly => {
                self.selected_only = !self.selected_only;
                self.scroll_y = 0.0;
                None
            }
            HitTarget::ClearFilters => Some(ControlCenterAction::ClearFilters {
                map_id: snapshot.selected_map_id,
            }),
            HitTarget::ToggleShowMarked => Some(ControlCenterAction::ToggleShowMarked),
            HitTarget::SavePreset => {
                let num = snapshot.presets.len() + 1;
                let tmpl = gh_core::i18n::t_lang(
                    "ui.cc.pins.preset_default_name",
                    Some(&snapshot.lang),
                    &[("num", &num.to_string())],
                );
                let name: String = tmpl.chars().take(MAX_PRESET_NAME_CHARS).collect();
                Some(ControlCenterAction::SavePreset {
                    map_id: snapshot.selected_map_id,
                    name,
                })
            }
            HitTarget::ApplyPreset(name) => Some(ControlCenterAction::ApplyPreset {
                map_id: snapshot.selected_map_id,
                name,
            }),
            HitTarget::DownloadCatalog => Some(ControlCenterAction::DownloadCatalog {
                map_id: snapshot.selected_map_id,
            }),
            HitTarget::ToggleGroup(gid) => {
                if !self.collapsed_groups.remove(&gid) {
                    self.collapsed_groups.insert(gid);
                }
                None
            }
            HitTarget::ToggleLabel(lid) => Some(ControlCenterAction::ToggleLabel {
                map_id: snapshot.selected_map_id,
                label_id: lid,
            }),
            HitTarget::ToggleNoBrowserFallback => Some(ControlCenterAction::ToggleNoBrowserFallback),
            HitTarget::ToggleAutoSync => Some(ControlCenterAction::ToggleAutoSync),
            HitTarget::ToggleMinimap360 => Some(ControlCenterAction::ToggleMinimap360),
            HitTarget::ToggleMiniHud => Some(ControlCenterAction::ToggleMiniHud),
            HitTarget::CycleHudPos => Some(ControlCenterAction::CycleHudPosition),
            HitTarget::ToggleGuideCard => Some(ControlCenterAction::ToggleGuideCard),
            HitTarget::ToggleCaptureVisible => Some(ControlCenterAction::ToggleCaptureVisible),
            HitTarget::ToggleLiveRadar => Some(ControlCenterAction::ToggleLiveRadar),
            HitTarget::ResetLayout => Some(ControlCenterAction::ResetLayout),
            HitTarget::ToggleAudioMaster => Some(ControlCenterAction::ToggleAudioMaster),
            HitTarget::VolumeSlider => {
                self.active_slider_drag = true;
                None
            }
            HitTarget::TestSound => Some(ControlCenterAction::TestSound),
            HitTarget::ToggleCue(k) => Some(ControlCenterAction::ToggleAudioCue(k)),
            HitTarget::RecordHotkey(action) => {
                self.recording_hotkey = Some(action);
                None
            }
            HitTarget::ResetHotkeys => {
                if self.reset_hk_confirm_armed {
                    self.reset_hk_confirm_armed = false;
                    Some(ControlCenterAction::ResetHotkeys)
                } else {
                    self.reset_hk_confirm_armed = true;
                    None
                }
            }
            HitTarget::RoutePrev => Some(ControlCenterAction::RoutePrev),
            HitTarget::RouteNext => Some(ControlCenterAction::RouteNext),
            HitTarget::RouteClear => {
                if self.clear_route_confirm_armed {
                    self.clear_route_confirm_armed = false;
                    Some(ControlCenterAction::RouteClear)
                } else {
                    self.clear_route_confirm_armed = true;
                    None
                }
            }
            HitTarget::LoadSavedRoute(id) => Some(ControlCenterAction::LoadSavedRoute(id)),
            HitTarget::ClearPendingSync => {
                if self.clear_pending_confirm_armed {
                    self.clear_pending_confirm_armed = false;
                    Some(ControlCenterAction::ClearPendingSync)
                } else {
                    self.clear_pending_confirm_armed = true;
                    None
                }
            }
            HitTarget::FocusDiagNote => {
                self.focused_input = Some(InputField::DiagNote);
                None
            }
            HitTarget::DiagCapture => Some(ControlCenterAction::DiagCapture {
                note: self.diag_note.clone(),
            }),
            HitTarget::DiagSaveZip => Some(ControlCenterAction::DiagSaveZip {
                note: self.diag_note.clone(),
            }),
            HitTarget::DiagOpenFolder => Some(ControlCenterAction::DiagOpenFolder),
            HitTarget::CloseWindow => Some(ControlCenterAction::CloseWindow),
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
    Category {
        label_id: u32,
        name: String,
        total_count: u32,
        collected_count: u32,
        selected: bool,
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

/// Builds the filtered flat list of pin category rows ready for viewport virtualization.
pub fn build_visible_pin_rows(
    snapshot: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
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
            for it in matching_items {
                rows.push(VirtualPinRow::Category {
                    label_id: it.label_id,
                    name: it.name.clone(),
                    total_count: it.total_count,
                    collected_count: it.collected_count,
                    selected: it.selected,
                });
            }
        }
    }
    rows
}

pub fn hit_test(regions: &[HitRegion], lx: f32, ly: f32) -> Option<HitTarget> {
    regions
        .iter()
        .rev()
        .find(|r| r.rect.contains(lx, ly))
        .map(|r| r.target.clone())
}
