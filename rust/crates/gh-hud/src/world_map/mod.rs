//! Unified HoYoLAB-style pure-Rust Native World Map window sharing `crate::map_viewport`
//! with Live Radar (zero WebView2, zero GPU/VRAM, full teardown to 0 extra RAM/threads/cache
//! when closed). Replaces the old separate popup-clone Control Center window.

pub mod layout;
pub mod render;

#[cfg(windows)]
mod win32_host;

pub use layout::{
    DEFAULT_WM_H, DEFAULT_WM_W, DRAWER_MARGIN, DRAWER_TOP, DRAWER_W, HotkeyRow, InputField,
    LogicalRect, MAX_DIAG_NOTE_CHARS, MAX_PRESET_NAME_CHARS, MAX_SEARCH_CHARS,
    MAX_WORLD_MAP_VISIBLE_PINS, MIN_WM_H, MIN_WM_W, MapChoice, PinCategoryGroup, PinCategoryItem,
    RightDrawerMode, SIDEBAR_MARGIN, SIDEBAR_W, SettingsTab, VirtualPinRow, WM_DEFAULT_ZOOM,
    WM_MAX_ZOOM, WM_MIN_ZOOM, WM_ZOOM_STEP, WorldMapAction, WorldMapHitRegion, WorldMapHitTarget,
    WorldMapPinDetail, WorldMapSnapshot, WorldMapUiState, build_visible_pin_rows,
    fold_search_text, hit_test_pin, hit_test_world_map,
};
pub use render::{WorldMapAssetsCache, WorldMapRenderOutput, render_world_map_png};

use crate::radar_map::{RadarAssetSource, RadarPin, RadarRouteLeg, RadarTargetHint};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

pub type WorldMapActionCallback = Arc<dyn Fn(WorldMapAction) + Send + Sync>;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct WorldMapPerf {
    pub window_open: bool,
    pub open_count: u64,
    pub paint_count: u64,
    pub last_paint_ms: f32,
    pub paint_ms_p90: f32,
    pub surface_bytes: usize,
    pub cache_bytes: usize,
    #[serde(skip)]
    samples: VecDeque<f32>,
}

impl WorldMapPerf {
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

/// Process-lifetime handle owning zero threads, zero pixmaps, and zero cache bytes when closed.
pub struct WorldMapHandle {
    perf: Arc<Mutex<WorldMapPerf>>,
    #[cfg(windows)]
    running: Mutex<Option<Arc<win32_host::RunningWindow>>>,
}

impl Default for WorldMapHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldMapHandle {
    pub fn new() -> Self {
        Self {
            perf: Arc::new(Mutex::new(WorldMapPerf::default())),
            #[cfg(windows)]
            running: Mutex::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        #[cfg(windows)]
        {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_deref()
                .is_some_and(win32_host::RunningWindow::is_open)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn open(
        &self,
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
    ) {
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
                assets,
                on_action,
                &self.perf,
            ));
            *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(created);
        }
        #[cfg(not(windows))]
        {
            let _ = (snapshot, assets, on_action);
        }
    }

    pub fn update_snapshot(&self, snapshot: WorldMapSnapshot) {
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

    #[allow(clippy::too_many_arguments)]
    pub fn update_player(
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
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w
                && w.is_open()
            {
                w.update_player(
                    map_id,
                    wx,
                    wy,
                    body_deg,
                    cam_deg,
                    is_ug,
                    floor_id,
                    floor_short,
                    &self.perf,
                );
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (map_id, wx, wy, body_deg, cam_deg, is_ug, floor_id, floor_short);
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

    pub fn perf_snapshot(&self) -> WorldMapPerf {
        self.perf.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn hits_snapshot(&self) -> Vec<WorldMapHitRegion> {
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

    pub fn ui_state_json(&self) -> serde_json::Value {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                return w.ui_state_json(&self.perf);
            }
        }
        serde_json::json!({
            "open": false,
            "perf": self.perf_snapshot(),
        })
    }

    pub fn virtual_click(&self, lx: f32, ly: f32) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.virtual_click(lx, ly, &self.perf))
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
                w.virtual_type(text, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = text;
        }
    }

    pub fn virtual_scroll(&self, lx: f32, ly: f32, delta_y: f32) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.virtual_scroll(lx, ly, delta_y, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (lx, ly, delta_y);
        }
    }

    pub fn virtual_drag(&self, x0: f32, y0: f32, x1: f32, y1: f32) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.virtual_drag(x0, y0, x1, y1, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (x0, y0, x1, y1);
        }
    }

    pub fn virtual_zoom(&self, lx: f32, ly: f32, delta: f64) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.virtual_zoom(lx, ly, delta, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (lx, ly, delta);
        }
    }

    pub fn virtual_key(&self, key: &str) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.virtual_key(key, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = key;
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

/// Builds a rich sample World Map snapshot for headless PNG inspection (`gh-sim render-world-map`).
pub fn sample_snapshot(lang: &str, with_pin_drawer: bool) -> WorldMapSnapshot {
    let pins = vec![
        RadarPin {
            id: "900101".to_owned(),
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
        },
        RadarPin {
            id: "900102".to_owned(),
            lat: -7120.0,
            lng: -4980.0,
            label_id: 17,
            icon_url: None,
            floor_id: None,
            marked: false,
            is_underground: false,
            icon_sign: 0,
            z_level: 0,
            category: "Common Chest".to_owned(),
        },
        RadarPin {
            id: "900103".to_owned(),
            lat: -7255.0,
            lng: -5140.0,
            label_id: 18,
            icon_url: None,
            floor_id: None,
            marked: false,
            is_underground: true,
            icon_sign: 1,
            z_level: 2,
            category: "Exquisite Chest".to_owned(),
        },
    ];
    let route_legs = vec![
        RadarRouteLeg {
            from_lat: -7255.0,
            from_lng: -5140.0,
            to_lat: -7185.0,
            to_lng: -5075.0,
            done: true,
            step_index: 0,
            color: [126, 232, 255, 235],
            emphasized: true,
        },
        RadarRouteLeg {
            from_lat: -7185.0,
            from_lng: -5075.0,
            to_lat: -7120.0,
            to_lng: -4980.0,
            done: false,
            step_index: 1,
            color: [126, 232, 255, 235],
            emphasized: true,
        },
    ];
    let (title, cat, guide_txt, grp1, c1, c2, grp2, c3, c4) = match lang {
        "vi" => (
            "Phong Thần Đồng #42",
            "Thần Đồng",
            "Nhảy từ vách đá phía Đông, lướt về hướng Bắc để lấy Phong Thần Đồng phía trên cây cổ thụ.",
            "Đặc Sản & Thần Đồng",
            "Phong Thần Đồng",
            "Nham Thần Đồng",
            "Rương Kho Báu",
            "Rương Thường",
            "Rương Cao Cấp",
        ),
        "ja" => (
            "風神の瞳 #42",
            "神の瞳",
            "東側の崖から滑空し、大樹の上にある風神の瞳を回収します。",
            "神の瞳・特産品",
            "風神の瞳",
            "岩神の瞳",
            "宝箱",
            "普通の宝箱",
            "精巧な宝箱",
        ),
        "ru" => (
            "Анемокул #42",
            "Окулы",
            "Спланируйте с восточного уступа к северу, чтобы забрать Анемокул над деревом.",
            "Окулы и диковинки",
            "Анемокул",
            "Геокул",
            "Сундуки",
            "Обычный сундук",
            "Богатый сундук",
        ),
        "zh-hans" => (
            "风神瞳 #42",
            "神瞳",
            "从东侧悬崖滑翔向北，在大树上方收集风神瞳。",
            "神瞳与特产",
            "风神瞳",
            "岩神瞳",
            "宝箱",
            "普通宝箱",
            "精致宝箱",
        ),
        _ => (
            "Anemoculus #42",
            "Oculi",
            "Glide north from the eastern cliff ledge to collect the Anemoculus floating above the great tree.",
            "Oculi & Specialties",
            "Anemoculus",
            "Geoculus",
            "Treasure Chests",
            "Common Chest",
            "Exquisite Chest",
        ),
    };
    let groups = vec![
        PinCategoryGroup {
            group_id: 1,
            name: grp1.to_owned(),
            items: vec![
                PinCategoryItem {
                    label_id: 5,
                    name: c1.to_owned(),
                    total_count: 66,
                    collected_count: 42,
                    selected: true,
                },
                PinCategoryItem {
                    label_id: 6,
                    name: c2.to_owned(),
                    total_count: 131,
                    collected_count: 89,
                    selected: false,
                },
            ],
        },
        PinCategoryGroup {
            group_id: 2,
            name: grp2.to_owned(),
            items: vec![
                PinCategoryItem {
                    label_id: 17,
                    name: c3.to_owned(),
                    total_count: 412,
                    collected_count: 205,
                    selected: true,
                },
                PinCategoryItem {
                    label_id: 18,
                    name: c4.to_owned(),
                    total_count: 320,
                    collected_count: 150,
                    selected: false,
                },
            ],
        },
    ];
    let hotkeys = [
        ("nav_mark", "Mark pin", "alt+f", "ok"),
        ("nav_undo", "Undo mark", "alt+t", "ok"),
        ("nav_next", "Next / lock", "alt+e", "ok"),
        ("nav_guide", "Guide card", "alt+h", "ok"),
        ("nav_toggle", "Mini-HUD", "alt+x", "ok"),
        ("radar_toggle", "Radar map", "alt+`", "ok"),
        ("nav_unlock", "Unlock pin", "alt+f2", "info"),
        ("nav_layout", "Edit layout", "alt+f3", "info"),
        ("route_prev", "Route prev", "alt+f5", "info"),
        ("route_next", "Route next", "alt+f6", "info"),
        ("trigger_sync", "Sync M-map", "alt+m", "ok"),
        ("quick_switch", "Switch win", "alt+tab", "ok"),
        ("debug_capture", "Capture diag", "alt+d", "ok"),
        ("nav_floor", "Floor cycle", "alt+g", "ok"),
    ]
    .into_iter()
    .map(|(a, l, b, s)| HotkeyRow {
        action: a.to_owned(),
        label: l.to_owned(),
        binding: b.to_owned(),
        severity: s.to_owned(),
    })
    .collect();

    let selected_pin_detail = with_pin_drawer.then(|| WorldMapPinDetail {
        pin_id: "900101".to_owned(),
        map_id: 2,
        label_id: 5,
        title: title.to_owned(),
        category: cat.to_owned(),
        lat: -7185.0,
        lng: -5075.0,
        is_underground: false,
        floor_name: String::new(),
        marked: false,
        locked: true,
        guide_loading: false,
        guide_text: guide_txt.to_owned(),
        guide_image_bytes: None,
        guide_video_url: Some("https://youtu.be/AbCdEf01234".to_owned()),
        guide_suggestion: Some((1, 3)),
    });

    WorldMapSnapshot {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        lang: lang.to_owned(),
        engine_active: true,
        pin_source_mode: "no_browser_local".to_owned(),
        viewed_map_id: 2,
        current_map_name: "Teyvat".to_owned(),
        maps: vec![
            MapChoice { map_id: 2, label: "Teyvat".to_owned(), cached: true },
            MapChoice { map_id: 7, label: "Enk.".to_owned(), cached: false },
            MapChoice { map_id: 9, label: "Chasm".to_owned(), cached: true },
            MapChoice { map_id: 34, label: "Sea".to_owned(), cached: false },
            MapChoice { map_id: 36, label: "Chenyu".to_owned(), cached: false },
            MapChoice { map_id: 37, label: "Natlan".to_owned(), cached: true },
            MapChoice { map_id: 40, label: "Nod-K.".to_owned(), cached: true },
        ],
        catalog_loading: false,
        catalog_available: true,
        pin_index_bytes: 2_300_000,
        groups,
        presets: vec!["Oculi".to_owned(), "Chests".to_owned()],
        show_marked: false,
        player_map_id: 2,
        player_pos: Some((-5050.0, -7165.0)),
        player_body_deg: Some(32.0),
        player_cam_deg: Some(25.0),
        player_is_underground: false,
        player_floor_id: None,
        player_floor_short: String::new(),
        available_floors: vec![(1, "1F".to_owned()), (-1, "-1F".to_owned())],
        pins: Arc::new(pins),
        excluded_ids: Arc::new(HashSet::new()),
        focus_keys: Arc::new(HashSet::new()),
        target: Some(RadarTargetHint {
            id: "900101".to_owned(),
            lat: -7185.0,
            lng: -5075.0,
            is_locked: true,
            is_underground: false,
            floor_id: None,
            is_route_stop: true,
            accent: Some([252, 211, 77, 255]),
        }),
        route_anchor: None,
        route_legs: Arc::new(route_legs),
        selected_pin_detail,
        sync_provider: "hoyolab".to_owned(),
        sync_account_badge: "hoyolab:0123…cdef".to_owned(),
        sync_baseline_count: 1420,
        sync_pending_ops: 2,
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
        hotkeys,
        active_route_title: Some("Mondstadt Chests".to_owned()),
        route_section_idx: 1,
        route_section_count: 4,
        route_done: 12,
        route_total: 40,
        saved_routes: vec![
            ("r1".to_owned(), "Mondstadt".to_owned()),
            ("r2".to_owned(), "Liyue Gems".to_owned()),
        ],
        last_diag_folder: Some("diag_20261228_1950".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map_viewport::ViewportCamera;

    #[test]
    fn vietnamese_search_folding_and_320_category_virtualization() {
        assert_eq!(fold_search_text("Thần Đồng Đá"), "than dong da");
        assert_eq!(fold_search_text("風神の瞳"), "風神の瞳");
        assert_eq!(fold_search_text("Анемокул"), "анемокул");

        let mut snap = sample_snapshot("vi", false);
        let mut items = Vec::new();
        for i in 1..=320u32 {
            items.push(PinCategoryItem {
                label_id: i,
                name: if i == 42 {
                    "Phong Thần Đồng".to_owned()
                } else {
                    format!("Category {i}")
                },
                total_count: 10,
                collected_count: 2,
                selected: i == 42,
            });
        }
        snap.groups = vec![PinCategoryGroup {
            group_id: 99,
            name: "All".to_owned(),
            items,
        }];
        let mut ui = WorldMapUiState {
            search_query: "than dong".to_owned(),
            ..Default::default()
        };
        let rows = build_visible_pin_rows(&snap, &ui);
        assert_eq!(rows.len(), 2); // 1 group header + 1 pair containing label 42

        ui.search_query.clear();
        let all_rows = build_visible_pin_rows(&snap, &ui);
        assert_eq!(all_rows.len(), 1 + 160); // 1 header + 160 2-column pairs for 320 items
    }

    #[test]
    fn two_click_confirms_and_drawer_exclusivity() {
        let snap = sample_snapshot("en", false);
        let mut ui = WorldMapUiState::default();

        // PinDetail and Settings drawers are mutually exclusive.
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::PinHit("900101".to_owned()), &snap),
            Some(WorldMapAction::SelectPin {
                map_id: 2,
                pin_id: "900101".to_owned()
            })
        );
        assert!(matches!(ui.right_drawer, RightDrawerMode::PinDetail(_)));

        assert!(ui.apply_hit(WorldMapHitTarget::ToggleSettingsDrawer, &snap).is_none());
        assert!(matches!(ui.right_drawer, RightDrawerMode::Settings(SettingsTab::Control)));
        assert!(ui.selected_pin_id.is_none());

        // Two-click confirm on QuitApp and ResetHotkeys.
        assert!(ui.apply_hit(WorldMapHitTarget::PowerQuit, &snap).is_none());
        assert!(ui.quit_confirm_armed);
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::PowerQuit, &snap),
            Some(WorldMapAction::QuitApp)
        );
        assert!(ui.apply_hit(WorldMapHitTarget::ResetHotkeys, &snap).is_none());
        assert!(ui.reset_hk_confirm_armed);
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::ResetHotkeys, &snap),
            Some(WorldMapAction::ResetHotkeys)
        );
    }

    #[test]
    fn projection_round_trip_and_zoom_around_cursor_invariant() {
        let mut cam = ViewportCamera::new(-5075.0, -7185.0, -1.0, 1280, 780, 1.25);
        let (wx, wy) = cam.px_to_world(312.5, 240.25);
        let (sx, sy) = cam.world_to_px(wx, wy);
        assert!((sx - 312.5).abs() < 0.05);
        assert!((sy - 240.25).abs() < 0.05);

        let before = cam.px_to_world(700.0, 400.0);
        cam.zoom_around_px(700.0, 400.0, 0.5, WM_MIN_ZOOM, WM_MAX_ZOOM);
        let after = cam.px_to_world(700.0, 400.0);
        assert!((before.0 - after.0).abs() < 0.01);
        assert!((before.1 - after.1).abs() < 0.01);
    }

    #[test]
    fn drag_disables_follow_center_snaps_back_and_pin_hit_prefers_unmarked() {
        let snap = sample_snapshot("en", false);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        assert!(ui.follow_player);

        ui.dragging = true;
        ui.drag_origin_px = (500.0, 300.0);
        ui.drag_origin_world = (ui.camera.center_wx, ui.camera.center_wy);
        assert!(ui.apply_drag(580.0, 340.0, 1.0));
        assert!(!ui.follow_player);
        ui.dragging = false;

        assert!(ui.apply_hit(WorldMapHitTarget::CenterPlayer, &snap).is_none());
        assert!(ui.follow_player);
        assert!((ui.camera.center_wx - -5050.0).abs() < 1e-4);

        let cam = ui.canvas_camera(DEFAULT_WM_W, DEFAULT_WM_H, 1.0);
        let (px, py) = cam.world_to_px(-5075.0, -7185.0);
        let mut pins = (*snap.pins).clone();
        pins.insert(
            0,
            RadarPin {
                id: "marked_dup".to_owned(),
                lat: -7185.0,
                lng: -5075.0,
                label_id: 5,
                icon_url: None,
                floor_id: None,
                marked: true,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: "Anemoculus".to_owned(),
            },
        );
        let picked = hit_test_pin(&pins, &cam, px, py, true, &HashSet::new());
        assert_eq!(picked.as_deref(), Some("900101"));
    }

    #[test]
    fn renders_all_5_langs_2_dpis_drawers_and_collapsed_sidebar() {
        for lang in ["vi", "en", "ja", "ru", "zh-hans"] {
            for dpi in [1.0f32, 1.5f32] {
                let snap = sample_snapshot(lang, dpi == 1.0 && lang == "vi");
                let mut ui = WorldMapUiState::default();
                if snap.selected_pin_detail.is_some() {
                    ui.selected_pin_id = Some("900101".to_owned());
                    ui.right_drawer = RightDrawerMode::PinDetail("900101".to_owned());
                } else if lang == "en" && dpi == 1.0 {
                    ui.right_drawer = RightDrawerMode::Settings(SettingsTab::Control);
                } else if lang == "ja" && dpi == 1.0 {
                    ui.sidebar_collapsed = true;
                }
                let png =
                    render_world_map_png(&snap, &ui, DEFAULT_WM_W, DEFAULT_WM_H, dpi, None)
                        .expect("world map png");
                assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
                assert!(png.len() > 8_000);
            }
        }
    }

    #[test]
    fn closed_handle_and_cleared_bank_report_zero_overhead() {
        let handle = WorldMapHandle::new();
        assert!(!handle.is_open());
        let perf = handle.perf_snapshot();
        assert!(!perf.window_open);
        assert_eq!(perf.surface_bytes, 0);
        assert_eq!(perf.cache_bytes, 0);
        handle.close();
        assert_eq!(handle.perf_snapshot().cache_bytes, 0);

        let mut cache = WorldMapAssetsCache::new();
        cache.clear();
        assert_eq!(cache.approx_bytes(), 0);
    }
}
