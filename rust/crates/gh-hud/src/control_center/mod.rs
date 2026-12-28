//! Pure-Rust Teyvat Craft v4 Control Center & Pin Filter window (zero WebView2, zero GPU/VRAM).
//!
//! When closed, the UI thread exits and all rendered bitmaps, font caches, and decoded assets
//! are dropped immediately so steady-state gaming memory overhead is zero.

pub mod layout;
pub mod render;
pub mod theme;

#[cfg(windows)]
mod win32_host;

pub use layout::{
    ControlCenterAction, ControlCenterSnapshot, ControlCenterTab, ControlCenterUiState,
    HitRegion, HitTarget, HotkeyRow, InputField, LOGICAL_H, LOGICAL_W, LogicalRect, MapChoice,
    PinCategoryGroup, PinCategoryItem, VirtualPinRow, build_visible_pin_rows, fold_search_text,
    hit_test,
};
pub use render::{RenderOutput, render_control_center, render_control_center_png};

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub type ActionCallback = Arc<dyn Fn(ControlCenterAction) + Send + Sync>;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ControlCenterPerf {
    pub window_open: bool,
    pub open_count: u64,
    pub last_paint_ms: f32,
    pub paint_ms_p90: f32,
    pub surface_bytes: usize,
    #[serde(skip)]
    samples: VecDeque<f32>,
}

impl ControlCenterPerf {
    pub fn record_paint_sample(&mut self, ms: f32) {
        if self.samples.len() >= 32 {
            self.samples.pop_front();
        }
        self.samples.push_back(ms);
        let mut sorted: Vec<f32> = self.samples.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        if !sorted.is_empty() {
            let idx = ((sorted.len() as f32 * 0.9).ceil() as usize)
                .saturating_sub(1)
                .min(sorted.len() - 1);
            self.paint_ms_p90 = sorted[idx];
        }
    }
}

/// Process-lifetime handle owning zero resources while the Control Center window is closed.
pub struct ControlCenterHandle {
    perf: Arc<Mutex<ControlCenterPerf>>,
    #[cfg(windows)]
    running: Mutex<Option<Arc<win32_host::RunningWindow>>>,
}

impl Default for ControlCenterHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlCenterHandle {
    pub fn new() -> Self {
        Self {
            perf: Arc::new(Mutex::new(ControlCenterPerf::default())),
            #[cfg(windows)]
            running: Mutex::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        #[cfg(windows)]
        {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_deref().is_some_and(win32_host::RunningWindow::is_open)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn open(&self, snapshot: ControlCenterSnapshot, on_action: Option<ActionCallback>) {
        #[cfg(windows)]
        {
            let existing = {
                let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
                guard.clone().filter(|w| w.is_open())
            };
            if let Some(w) = existing {
                w.update_snapshot(snapshot, &self.perf);
                return;
            }
            let created = Arc::new(win32_host::RunningWindow::open(
                snapshot,
                on_action,
                &self.perf,
            ));
            *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(created);
        }
        #[cfg(not(windows))]
        {
            let _ = (snapshot, on_action);
        }
    }

    pub fn update_snapshot(&self, snapshot: ControlCenterSnapshot) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w
                && w.is_open()
            {
                w.update_snapshot(snapshot, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = snapshot;
        }
    }

    pub fn snapshot_png_bytes(&self) -> Option<Vec<u8>> {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.filter(|w| w.is_open())
                .and_then(|w| w.snapshot_png_bytes())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn perf_snapshot(&self) -> ControlCenterPerf {
        self.perf.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn hits_snapshot(&self) -> Vec<HitRegion> {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.filter(|w| w.is_open())
                .map(|w| w.hits_snapshot())
                .unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    pub fn virtual_click(&self, lx: f32, ly: f32) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.ui_click(lx, ly, &self.perf))
        }
        #[cfg(not(windows))]
        {
            let _ = (lx, ly);
            false
        }
    }

    pub fn virtual_type(&self, text: &str) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.ui_type(text, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = text;
        }
    }

    pub fn virtual_scroll(&self, delta_y: f32) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.ui_scroll(delta_y, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = delta_y;
        }
    }

    pub fn close(&self) {
        #[cfg(windows)]
        {
            let prev = self.running.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(w) = prev {
                w.close(&self.perf);
            }
        }
    }
}

/// Builds a rich sample snapshot for headless screenshot verification (`gh-sim render-control-center`).
pub fn sample_snapshot(lang: &str) -> ControlCenterSnapshot {
    let groups = match lang {
        "vi" => vec![
            PinCategoryGroup {
                group_id: 1,
                name: "Thần Đồng & Mốc".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 5, name: "Phong Thần Đồng".to_owned(), total_count: 66, collected_count: 42, selected: true },
                    PinCategoryItem { label_id: 6, name: "Nham Thần Đồng".to_owned(), total_count: 131, collected_count: 108, selected: false },
                    PinCategoryItem { label_id: 7, name: "Lôi Thần Đồng".to_owned(), total_count: 181, collected_count: 95, selected: false },
                ],
            },
            PinCategoryGroup {
                group_id: 2,
                name: "Rương Báu".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 17, name: "Rương Thường".to_owned(), total_count: 1245, collected_count: 810, selected: true },
                    PinCategoryItem { label_id: 18, name: "Rương Cao Cấp".to_owned(), total_count: 682, collected_count: 412, selected: true },
                    PinCategoryItem { label_id: 19, name: "Rương Hiếm".to_owned(), total_count: 231, collected_count: 155, selected: false },
                ],
            },
        ],
        "ja" => vec![
            PinCategoryGroup {
                group_id: 1,
                name: "神の瞳".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 5, name: "風神の瞳".to_owned(), total_count: 66, collected_count: 42, selected: true },
                    PinCategoryItem { label_id: 6, name: "岩神の瞳".to_owned(), total_count: 131, collected_count: 108, selected: false },
                ],
            },
            PinCategoryGroup {
                group_id: 2,
                name: "宝箱".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 17, name: "普通の宝箱".to_owned(), total_count: 1245, collected_count: 810, selected: true },
                    PinCategoryItem { label_id: 18, name: "精巧な宝箱".to_owned(), total_count: 682, collected_count: 412, selected: true },
                ],
            },
        ],
        "ru" => vec![
            PinCategoryGroup {
                group_id: 1,
                name: "Окулусы".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 5, name: "Анемокул".to_owned(), total_count: 66, collected_count: 42, selected: true },
                    PinCategoryItem { label_id: 6, name: "Геокул".to_owned(), total_count: 131, collected_count: 108, selected: false },
                ],
            },
            PinCategoryGroup {
                group_id: 2,
                name: "Сундуки".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 17, name: "Обычный сундук".to_owned(), total_count: 1245, collected_count: 810, selected: true },
                    PinCategoryItem { label_id: 18, name: "Богатый сундук".to_owned(), total_count: 682, collected_count: 412, selected: true },
                ],
            },
        ],
        "zh-hans" => vec![
            PinCategoryGroup {
                group_id: 1,
                name: "神瞳".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 5, name: "风神瞳".to_owned(), total_count: 66, collected_count: 42, selected: true },
                    PinCategoryItem { label_id: 6, name: "岩神瞳".to_owned(), total_count: 131, collected_count: 108, selected: false },
                ],
            },
            PinCategoryGroup {
                group_id: 2,
                name: "宝箱".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 17, name: "普通宝箱".to_owned(), total_count: 1245, collected_count: 810, selected: true },
                    PinCategoryItem { label_id: 18, name: "精致宝箱".to_owned(), total_count: 682, collected_count: 412, selected: true },
                ],
            },
        ],
        _ => vec![
            PinCategoryGroup {
                group_id: 1,
                name: "Oculi".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 5, name: "Anemoculus".to_owned(), total_count: 66, collected_count: 42, selected: true },
                    PinCategoryItem { label_id: 6, name: "Geoculus".to_owned(), total_count: 131, collected_count: 108, selected: false },
                ],
            },
            PinCategoryGroup {
                group_id: 2,
                name: "Chests".to_owned(),
                items: vec![
                    PinCategoryItem { label_id: 17, name: "Common Chest".to_owned(), total_count: 1245, collected_count: 810, selected: true },
                    PinCategoryItem { label_id: 18, name: "Exquisite Chest".to_owned(), total_count: 682, collected_count: 412, selected: true },
                ],
            },
        ],
    };

    ControlCenterSnapshot {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        lang: lang.to_owned(),
        engine_active: true,
        pin_source_mode: "no_browser_local".to_owned(),
        current_map_id: 2,
        current_map_name: "Teyvat".to_owned(),
        coords_text: "(-7185, -5075)".to_owned(),
        floor_badge: "G".to_owned(),
        sync_provider: "hoyolab".to_owned(),
        sync_account_badge: "hoyolab:78f6…7601".to_owned(),
        sync_baseline_count: 1420,
        sync_pending_ops: 3,
        sync_mismatch: false,
        sync_flush_policy: "auto_flush".to_owned(),
        maps: vec![
            MapChoice { map_id: 2, label: "Teyvat".to_owned(), cached: true },
            MapChoice { map_id: 7, label: "Enk.".to_owned(), cached: true },
            MapChoice { map_id: 9, label: "Chasm".to_owned(), cached: false },
            MapChoice { map_id: 34, label: "Sea".to_owned(), cached: false },
            MapChoice { map_id: 36, label: "Chenyu".to_owned(), cached: false },
            MapChoice { map_id: 37, label: "Natlan".to_owned(), cached: false },
            MapChoice { map_id: 40, label: "Nod-K.".to_owned(), cached: false },
        ],
        selected_map_id: 2,
        catalog_loading: false,
        catalog_available: true,
        pin_index_bytes: 2_804_778,
        groups,
        presets: vec!["Daily Chests".to_owned(), "Oculi Run".to_owned()],
        show_marked_on_radar: false,
        no_browser_fallback_enabled: true,
        auto_sync_m: true,
        minimap_tracking_enabled: true,
        nav_hud_enabled: true,
        nav_hud_position: "top-center".to_owned(),
        guide_enabled: true,
        capture_visible: false,
        radar_enabled: true,
        audio_enabled: true,
        audio_volume: 65,
        cue_success: true,
        cue_info: true,
        cue_warning: true,
        cue_arrive: true,
        hotkeys: vec![
            HotkeyRow { action: "nav_mark".to_owned(), label: "Mark pin".to_owned(), binding: "alt+f".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_undo".to_owned(), label: "Undo mark".to_owned(), binding: "alt+t".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_next".to_owned(), label: "Next / lock".to_owned(), binding: "alt+e".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_guide".to_owned(), label: "Guide card".to_owned(), binding: "alt+h".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_toggle".to_owned(), label: "Mini-HUD".to_owned(), binding: "alt+x".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "radar_toggle".to_owned(), label: "Radar map".to_owned(), binding: "alt+`".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_unlock".to_owned(), label: "Unlock pin".to_owned(), binding: "alt+f2".to_owned(), severity: "info".to_owned() },
            HotkeyRow { action: "nav_layout".to_owned(), label: "Edit layout".to_owned(), binding: "alt+f3".to_owned(), severity: "info".to_owned() },
            HotkeyRow { action: "route_prev".to_owned(), label: "Route prev".to_owned(), binding: "alt+f5".to_owned(), severity: "info".to_owned() },
            HotkeyRow { action: "route_next".to_owned(), label: "Route next".to_owned(), binding: "alt+f6".to_owned(), severity: "info".to_owned() },
            HotkeyRow { action: "trigger_sync".to_owned(), label: "Sync M-map".to_owned(), binding: "f9".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "quick_switch".to_owned(), label: "Switch win".to_owned(), binding: "alt+w".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "debug_capture".to_owned(), label: "Capture diag".to_owned(), binding: "alt+f12".to_owned(), severity: "ok".to_owned() },
            HotkeyRow { action: "nav_floor".to_owned(), label: "Floor cycle".to_owned(), binding: "alt+g".to_owned(), severity: "ok".to_owned() },
        ],
        active_route_title: Some("Mondstadt Chests".to_owned()),
        route_section_idx: 1,
        route_section_count: 5,
        route_done: 14,
        route_total: 48,
        saved_routes: vec![
            ("r1".to_owned(), "Mondstadt".to_owned()),
            ("r2".to_owned(), "Liyue Ores".to_owned()),
        ],
        last_diag_folder: Some("diag_20261228_190000".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vietnamese_diacritic_folding_matches_unaccented_queries() {
        assert_eq!(fold_search_text("Thần Đồng"), "than dong");
        assert_eq!(fold_search_text("Rương Thường"), "ruong thuong");
        assert_eq!(fold_search_text("Đá Phát Sáng"), "da phat sang");
        assert_eq!(fold_search_text("風神の瞳"), "風神の瞳");
    }

    #[test]
    fn virtualized_pin_rows_filter_and_clamp_scroll_with_300_categories() {
        let mut snap = sample_snapshot("vi");
        let many: Vec<PinCategoryItem> = (1..=320)
            .map(|i| PinCategoryItem {
                label_id: i,
                name: format!("Phong Thần Đồng #{i}"),
                total_count: 10,
                collected_count: 2,
                selected: i % 50 == 0,
            })
            .collect();
        snap.groups = vec![PinCategoryGroup {
            group_id: 1,
            name: "Big Group".to_owned(),
            items: many,
        }];
        let mut ui = ControlCenterUiState {
            search_query: "than dong".to_owned(),
            ..Default::default()
        };
        let rows = build_visible_pin_rows(&snap, &ui);
        assert_eq!(rows.len(), 321); // 1 header + 320 items

        ui.selected_only = true;
        let selected_rows = build_visible_pin_rows(&snap, &ui);
        assert_eq!(selected_rows.len(), 7); // 1 header + 6 items (50..=300)
    }

    #[test]
    fn two_click_confirm_guards_protect_destructive_actions() {
        let snap = sample_snapshot("en");
        let mut ui = ControlCenterUiState::default();
        assert!(ui.apply_hit(HitTarget::PowerQuit, &snap).is_none());
        assert!(ui.quit_confirm_armed);
        assert_eq!(
            ui.apply_hit(HitTarget::PowerQuit, &snap),
            Some(ControlCenterAction::QuitApp)
        );
        assert!(ui.apply_hit(HitTarget::ResetHotkeys, &snap).is_none());
        assert_eq!(
            ui.apply_hit(HitTarget::ResetHotkeys, &snap),
            Some(ControlCenterAction::ResetHotkeys)
        );
        assert!(ui.apply_hit(HitTarget::RouteClear, &snap).is_none());
        assert_eq!(
            ui.apply_hit(HitTarget::RouteClear, &snap),
            Some(ControlCenterAction::RouteClear)
        );
        assert!(ui.apply_hit(HitTarget::ClearPendingSync, &snap).is_none());
        assert_eq!(
            ui.apply_hit(HitTarget::ClearPendingSync, &snap),
            Some(ControlCenterAction::ClearPendingSync)
        );
    }

    #[test]
    fn renders_all_5_langs_2_dpis_and_4_tabs_as_valid_png() {
        let mut tr = crate::fonts::HudFonts::new();
        let mut assets = crate::control_center::theme::ThemeAssets::new();
        for lang in ["vi", "en", "ja", "ru", "zh-hans"] {
            let snap = sample_snapshot(lang);
            for dpi in [1.0f32, 1.5f32] {
                let ui = ControlCenterUiState::default();
                let out = render_control_center(&snap, &ui, dpi, &mut tr, &mut assets)
                    .expect("render pins");
                assert_eq!(out.pixmap.width(), (LOGICAL_W * dpi).round() as u32);
                assert_eq!(out.pixmap.height(), (LOGICAL_H * dpi).round() as u32);
                assert!(!out.hits.is_empty());
            }
        }
        let snap = sample_snapshot("vi");
        for tab in [
            ControlCenterTab::Pins,
            ControlCenterTab::Control,
            ControlCenterTab::Hotkeys,
            ControlCenterTab::RoutesDiag,
        ] {
            let ui = ControlCenterUiState {
                active_tab: tab,
                ..Default::default()
            };
            let png = render_control_center_png(&snap, &ui, 1.0).expect("encode png");
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
            assert!(png.len() > 2_000);
        }
    }
}
