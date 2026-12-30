//! Unified HoYoLAB-style pure-Rust Native World Map window sharing `crate::map_viewport`
//! with Live Radar (zero WebView2, zero GPU/VRAM, full teardown to 0 extra RAM/threads/cache
//! when closed). Replaces the old separate popup-clone Control Center window.

pub mod layout;
pub mod render;

#[cfg(windows)]
mod win32_host;

pub use layout::{
    AreaChoice, CommunityPackRow, CommunityPreviewBranchRow, CommunityPreviewSegRow,
    CommunityPreviewUiData, DEFAULT_WM_H, DEFAULT_WM_W, DRAWER_MARGIN, DRAWER_TOP, DRAWER_W,
    FloorViewMode, HotkeyRow, InputField, LogicalRect, MAX_DIAG_NOTE_CHARS, MAX_PRESET_NAME_CHARS,
    MAX_SEARCH_CHARS, MAX_WORLD_MAP_VISIBLE_PINS, MIN_WM_H, MIN_WM_W, MapChoice, PinCategoryGroup,
    PinCategoryItem, RightDrawerMode, RouteOverviewBadge, RouteSectionRow, RouteStopMarker,
    RoutesDrawerTab, SIDEBAR_MARGIN, SIDEBAR_W, SavedRouteRow, SettingsTab, VirtualPinRow,
    WM_DEFAULT_ZOOM, WM_MAX_ZOOM, WM_MIN_ZOOM, WM_ZOOM_STEP, WorldMapAction, WorldMapHitRegion,
    WorldMapHitTarget, WorldMapPinDetail, WorldMapSnapshot, WorldMapUiState,
    build_matching_pin_hits, build_visible_pin_rows, fold_search_text, hit_test_pin,
    hit_test_world_map,
};
pub use render::{WorldMapAssetsCache, WorldMapRenderOutput, render_world_map_png};

use crate::radar_map::{RadarAssetSource, RadarPin, RadarRouteLeg, RadarTargetHint};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Lightweight window placement & UI preference preserved across close/reopen within a session
/// (~32 bytes, zero pixels, zero caches).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldMapSavedUi {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub zoom: f64,
    pub sidebar_collapsed: bool,
}

type HwndChangedCallback = Arc<dyn Fn(Option<isize>) + Send + Sync>;

/// Process-lifetime handle owning zero threads, zero pixmaps, and zero cache bytes when closed.
pub struct WorldMapHandle {
    perf: Arc<Mutex<WorldMapPerf>>,
    #[cfg(windows)]
    saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
    on_hwnd_changed: Mutex<Option<HwndChangedCallback>>,
    headless: AtomicBool,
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
            saved_ui: Arc::new(Mutex::new(None)),
            on_hwnd_changed: Mutex::new(None),
            headless: AtomicBool::new(false),
            #[cfg(windows)]
            running: Mutex::new(None),
        }
    }

    pub fn set_on_hwnd_changed(&self, cb: Option<HwndChangedCallback>) {
        *self.on_hwnd_changed.lock().unwrap_or_else(|e| e.into_inner()) = cb;
    }

    pub fn hwnd_raw(&self) -> Option<isize> {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.and_then(|w| w.hwnd_raw())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Forces headless off-screen rendering (zero Win32 HWND/threads) for unit tests.
    pub fn set_headless(&self, on: bool) {
        self.headless.store(on, Ordering::Release);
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

    pub fn is_foreground(&self) -> bool {
        #[cfg(windows)]
        {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_deref()
                .is_some_and(win32_host::RunningWindow::is_foreground)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Returns `false` when closed, minimized (`IsIconic`), or completely occluded behind a
    /// fullscreen/borderless foreground window (lets tracking loop drop 60 Hz heading capture).
    pub fn is_visible_on_screen(&self) -> bool {
        #[cfg(windows)]
        {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_deref()
                .is_some_and(win32_host::RunningWindow::is_visible_on_screen)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn push_toast(&self, text: impl Into<String>, accent: [u8; 4]) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w
                && w.is_open()
            {
                w.push_toast(text.into(), accent, &self.perf);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (text.into(), accent);
        }
    }

    pub fn bring_to_front(&self) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w
                && w.is_open()
            {
                w.bring_to_front();
            }
        }
    }

    pub fn is_teleport_jump(&self, map_id: i32, wx: f64, wy: f64) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.is_teleport_jump(map_id, wx, wy))
        }
        #[cfg(not(windows))]
        {
            let _ = (map_id, wx, wy);
            false
        }
    }

    pub fn is_following_player(&self) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.is_following_player())
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn should_auto_switch_map(&self, player_map_id: i32, force_on_teleport: bool) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.should_auto_switch_map(player_map_id, force_on_teleport))
        }
        #[cfg(not(windows))]
        {
            let _ = (player_map_id, force_on_teleport);
            false
        }
    }

    pub fn needs_catalog_refresh(&self) -> Option<i32> {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.and_then(|w| w.needs_catalog_refresh())
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn current_camera_zoom_and_dpi(&self) -> (f64, f32) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.map_or((WM_DEFAULT_ZOOM, 1.0), |w| w.current_camera_zoom_and_dpi())
        }
        #[cfg(not(windows))]
        {
            (WM_DEFAULT_ZOOM, 1.0)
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
            let prev = self.running.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(w) = prev {
                if w.is_open() {
                    w.update_snapshot(snapshot, &self.perf);
                    *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(w);
                    return;
                }
                w.close(&self.perf);
            }
            let on_hwnd = self
                .on_hwnd_changed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let created = Arc::new(win32_host::RunningWindow::open(
                snapshot,
                assets,
                on_action,
                on_hwnd,
                &self.perf,
                Arc::clone(&self.saved_ui),
                self.headless.load(Ordering::Acquire),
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
        self.update_player_ex(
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
    pub fn update_player_ex(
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
                    force_teleport,
                    &self.perf,
                );
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (map_id, wx, wy, body_deg, cam_deg, is_ug, floor_id, floor_short, force_teleport);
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

    pub fn virtual_right_click(&self, lx: f32, ly: f32) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.virtual_right_click(lx, ly, &self.perf))
        }
        #[cfg(not(windows))]
        {
            let _ = (lx, ly);
            false
        }
    }

    pub fn virtual_double_click(&self, lx: f32, ly: f32) -> bool {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            w.is_some_and(|w| w.virtual_double_click(lx, ly, &self.perf))
        }
        #[cfg(not(windows))]
        {
            let _ = (lx, ly);
            false
        }
    }

    pub fn set_virtual_foreground(&self, fg: bool) {
        #[cfg(windows)]
        {
            let w = self.running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(w) = w {
                w.set_virtual_foreground(fg);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = fg;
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
        if let Some(cb) = self
            .on_hwnd_changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(None);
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
                    alt_name: "Anemoculus".to_owned(),
                    total_count: 66,
                    collected_count: 42,
                    selected: true,
                },
                PinCategoryItem {
                    label_id: 6,
                    name: c2.to_owned(),
                    alt_name: "Geoculus".to_owned(),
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
                    alt_name: "Common Chest".to_owned(),
                    total_count: 412,
                    collected_count: 205,
                    selected: true,
                },
                PinCategoryItem {
                    label_id: 18,
                    name: c4.to_owned(),
                    alt_name: "Exquisite Chest".to_owned(),
                    total_count: 320,
                    collected_count: 150,
                    selected: false,
                },
            ],
        },
    ];
    let hotkeys = [
        ("world_map_toggle", "ui.wm.hk.world_map_toggle", "alt+m", "info"),
        ("nav_mark", "ui.wm.hk.nav_mark", "alt+f", "ok"),
        ("nav_undo", "ui.wm.hk.nav_undo", "alt+t", "ok"),
        ("nav_next", "ui.wm.hk.nav_next", "alt+e", "ok"),
        ("nav_guide", "ui.wm.hk.nav_guide", "alt+h", "ok"),
        ("nav_guide_next", "ui.wm.hk.nav_guide_next", "alt+n", "ok"),
        ("nav_toggle", "ui.wm.hk.nav_toggle", "alt+x", "ok"),
        ("radar_toggle", "ui.wm.hk.radar_toggle", "alt+`", "ok"),
        ("nav_unlock", "ui.wm.hk.nav_unlock", "alt+f2", "info"),
        ("nav_layout", "ui.wm.hk.nav_layout", "alt+f3", "info"),
        ("route_prev", "ui.wm.hk.route_prev", "alt+f5", "info"),
        ("route_next", "ui.wm.hk.route_next", "alt+f6", "info"),
        ("route_stop", "ui.wm.hk.route_stop", "alt+f7", "ok"),
        ("nav_detour", "ui.wm.hk.nav_detour", "alt+v", "info"),
        ("nav_floor", "ui.wm.hk.nav_floor", "alt+b", "info"),
        ("switch", "ui.wm.hk.switch", "alt+q", "ok"),
        ("debug", "ui.wm.hk.debug", "alt+f12", "ok"),
    ]
    .into_iter()
    .map(|(a, key, b, s)| HotkeyRow {
        action: a.to_owned(),
        label: gh_core::i18n::t_lang(key, Some(lang), &[]),
        binding: b.to_owned(),
        severity: s.to_owned(),
        conflict_hint: String::new(),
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
        snapshot_rev: 1,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        lang: lang.to_owned(),
        engine_active: true,
        pin_source_mode: "no_browser_local".to_owned(),
        active_web_provider: String::new(),
        web_filter_overridden: false,
        viewed_map_id: 2,
        viewed_area_id: 2,
        current_region_label: "Liyue".to_owned(),
        region_collected: 117,
        region_total: 989,
        current_map_name: "Teyvat".to_owned(),
        player_map_name: "Teyvat".to_owned(),
        map_default_center: (-5075.0, -7185.0),
        areas: vec![
            AreaChoice { area_id: 1, label: "Mondstadt".to_owned(), center_wx: -4500.0, center_wy: -6800.0, collected_count: 66, total_count: 66 },
            AreaChoice { area_id: 2, label: "Liyue".to_owned(), center_wx: -5050.0, center_wy: -7165.0, collected_count: 117, total_count: 989 },
            AreaChoice { area_id: 3, label: "Inazuma".to_owned(), center_wx: -2000.0, center_wy: -3500.0, collected_count: 140, total_count: 181 },
            AreaChoice { area_id: 4, label: "Sumeru".to_owned(), center_wx: -6200.0, center_wy: -6200.0, collected_count: 205, total_count: 271 },
            AreaChoice { area_id: 8, label: "Fontaine".to_owned(), center_wx: -7600.0, center_wy: -6400.0, collected_count: 180, total_count: 271 },
            AreaChoice { area_id: 11, label: "Natlan".to_owned(), center_wx: -8900.0, center_wy: -7100.0, collected_count: 95, total_count: 271 },
            AreaChoice { area_id: 13, label: "Nod-Krai".to_owned(), center_wx: -9500.0, center_wy: -7900.0, collected_count: 12, total_count: 120 },
            AreaChoice { area_id: 16, label: "Snezhnaya".to_owned(), center_wx: -10200.0, center_wy: -8600.0, collected_count: 0, total_count: 150 },
        ],
        show_waypoints: true,
        maps: match lang {
            "vi" => vec![
                MapChoice { map_id: 2, label: "Teyvat".to_owned(), cached: true },
                MapChoice { map_id: 7, label: "Enkanomiya".to_owned(), cached: false },
                MapChoice { map_id: 9, label: "Vực Đá Sâu".to_owned(), cached: true },
                MapChoice { map_id: 34, label: "Biển Kỷ Nguyên Cũ".to_owned(), cached: false },
                MapChoice { map_id: 36, label: "Núi Thánh Viễn Cổ".to_owned(), cached: false },
                MapChoice { map_id: 37, label: "Thần Điện Không Gian".to_owned(), cached: true },
                MapChoice { map_id: 40, label: "Sương Nguyệt".to_owned(), cached: true },
            ],
            "ja" => vec![
                MapChoice { map_id: 2, label: "テイワット".to_owned(), cached: true },
                MapChoice { map_id: 7, label: "淵下宮".to_owned(), cached: false },
                MapChoice { map_id: 9, label: "層岩巨淵".to_owned(), cached: true },
                MapChoice { map_id: 34, label: "往日の海".to_owned(), cached: false },
                MapChoice { map_id: 36, label: "古の聖山".to_owned(), cached: false },
                MapChoice { map_id: 37, label: "空間の神殿".to_owned(), cached: true },
                MapChoice { map_id: 40, label: "霜月".to_owned(), cached: true },
            ],
            "ru" => vec![
                MapChoice { map_id: 2, label: "Тейват".to_owned(), cached: true },
                MapChoice { map_id: 7, label: "Энканомия".to_owned(), cached: false },
                MapChoice { map_id: 9, label: "Разлом".to_owned(), cached: true },
                MapChoice { map_id: 34, label: "Море древн.".to_owned(), cached: false },
                MapChoice { map_id: 36, label: "Священная гора".to_owned(), cached: false },
                MapChoice { map_id: 37, label: "Храм пространства".to_owned(), cached: true },
                MapChoice { map_id: 40, label: "Морозная Луна".to_owned(), cached: true },
            ],
            "zh-hans" => vec![
                MapChoice { map_id: 2, label: "提瓦特".to_owned(), cached: true },
                MapChoice { map_id: 7, label: "渊下宫".to_owned(), cached: false },
                MapChoice { map_id: 9, label: "层岩巨渊".to_owned(), cached: true },
                MapChoice { map_id: 34, label: "旧日之海".to_owned(), cached: false },
                MapChoice { map_id: 36, label: "远古圣山".to_owned(), cached: false },
                MapChoice { map_id: 37, label: "空间神殿".to_owned(), cached: true },
                MapChoice { map_id: 40, label: "霜月".to_owned(), cached: true },
            ],
            _ => vec![
                MapChoice { map_id: 2, label: "Teyvat".to_owned(), cached: true },
                MapChoice { map_id: 7, label: "Enkanomiya".to_owned(), cached: false },
                MapChoice { map_id: 9, label: "The Chasm".to_owned(), cached: true },
                MapChoice { map_id: 34, label: "Bygone Sea".to_owned(), cached: false },
                MapChoice { map_id: 36, label: "Sacred Mountain".to_owned(), cached: false },
                MapChoice { map_id: 37, label: "Temple of Space".to_owned(), cached: true },
                MapChoice { map_id: 40, label: "Frostmoon".to_owned(), cached: true },
            ],
        },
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
        target_display_name: Some(title.to_owned()),
        route_anchor: None,
        route_legs: Arc::new(route_legs),
        streamer: None,
        selected_pin_detail,
        manual_floor_locked: false,
        manual_floor_label: String::new(),
        focused_label_ids: {
            let mut s = BTreeSet::new();
            s.insert(5u32);
            s
        },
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
        hotkeys,
        active_route_title: Some("Artifact Investigation Line A (Yang-z)".to_owned()),
        route_section_idx: 1,
        route_section_count: 4,
        route_section_color: [0x38, 0xBD, 0xF8, 0xFF],
        route_section_done: 1,
        route_section_total: 3,
        route_done: 12,
        route_total: 40,
        route_sections: vec![
            RouteSectionRow { index: 0, name: "Wangshu Inn".to_owned(), color_rgba: [0x22, 0xC5, 0x5E, 0xFF], done: 4, total: 4, enabled: true, last_completed_at_ms: 0, is_respawned: false },
            RouteSectionRow { index: 1, name: "Huaguang Stone Forest".to_owned(), color_rgba: [0x38, 0xBD, 0xF8, 0xFF], done: 1, total: 3, enabled: true, last_completed_at_ms: 0, is_respawned: false },
            RouteSectionRow { index: 2, name: "Jueyun Karst".to_owned(), color_rgba: [0xA8, 0x55, 0xF7, 0xFF], done: 0, total: 5, enabled: true, last_completed_at_ms: 0, is_respawned: false },
            RouteSectionRow { index: 3, name: "Minlin West".to_owned(), color_rgba: [0xF5, 0x9E, 0x0B, 0xFF], done: 0, total: 4, enabled: false, last_completed_at_ms: 0, is_respawned: false },
        ],
        route_active_stops: vec![
            RouteStopMarker { step: 1, pin_id: "900101".to_owned(), lat: -7185.0, lng: -5075.0, done: false },
            RouteStopMarker { step: 2, pin_id: "900102".to_owned(), lat: -7155.0, lng: -5015.0, done: false },
            RouteStopMarker { step: 3, pin_id: "900103".to_owned(), lat: -7125.0, lng: -4985.0, done: false },
        ],
        route_overview_badges: vec![
            RouteOverviewBadge { section_index: 0, lat: -7260.0, lng: -5180.0, color_rgba: [0x22, 0xC5, 0x5E, 0xFF], enabled: true },
            RouteOverviewBadge { section_index: 2, lat: -7090.0, lng: -4910.0, color_rgba: [0xA8, 0x55, 0xF7, 0xFF], enabled: true },
            RouteOverviewBadge { section_index: 3, lat: -7230.0, lng: -4870.0, color_rgba: [0xF5, 0x9E, 0x0B, 0xFF], enabled: false },
        ],
        route_teleport_leg: Some(((-5120.0, -7210.0), (-5075.0, -7185.0))),
        route_export_status: None,
        route_auto_pass_farm: true,
        route_auto_detour_nearby: false,
        saved_routes: vec![
            ("mondstadt.ghroute.json".to_owned(), "Mondstadt Chests".to_owned()),
            ("liyue_gems.ghroute.json".to_owned(), "Liyue Gems".to_owned()),
        ],
        saved_route_rows: vec![
            SavedRouteRow {
                filename: "mondstadt.ghroute.json".to_owned(),
                title: "Mondstadt Chests".to_owned(),
                map_id: 2,
                section_count: 4,
                done_count: 12,
                collectible_count: 40,
                is_active: true,
            },
            SavedRouteRow {
                filename: "liyue_gems.ghroute.json".to_owned(),
                title: "Liyue Cor Lapis & Ores".to_owned(),
                map_id: 2,
                section_count: 6,
                done_count: 0,
                collectible_count: 58,
                is_active: false,
            },
        ],
        comm_packs: vec![
            CommunityPackRow {
                pack_id: "oculi_2_5".to_owned(),
                source: "hoyolab".to_owned(),
                category: "oculi".to_owned(),
                title: "Anemoculus Full TSP (66)".to_owned(),
                subtitle: "Teyvat · 6 sections · Auto-skip marked".to_owned(),
                map_id: 2,
                section_hint: 6,
                share_url: None,
                cached: false,
                has_branches: false,
            },
            CommunityPackRow {
                pack_id: "artifacts_12h".to_owned(),
                source: "bettergi".to_owned(),
                category: "artifacts".to_owned(),
                title: "Artifact Investigation 12h A/B".to_owned(),
                subtitle: "Teyvat · 14 segments · Route A + Extra".to_owned(),
                map_id: 2,
                section_hint: 14,
                share_url: None,
                cached: true,
                has_branches: true,
            },
            CommunityPackRow {
                pack_id: "mora_elite_400".to_owned(),
                source: "bettergi".to_owned(),
                category: "mora".to_owned(),
                title: "Elite Mora 400 Fast Route".to_owned(),
                subtitle: "Teyvat · 8 segments · 600 Mora elites".to_owned(),
                map_id: 2,
                section_hint: 8,
                share_url: None,
                cached: false,
                has_branches: true,
            },
        ],
        comm_total_count: 24,
        comm_has_more: true,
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
        last_diag_folder: Some("diag_20261228_1950".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::render::render_world_map;
    use super::*;
    use crate::fonts::HudFonts;
    use crate::map_viewport::{DecodedAssetBank, ViewportCamera};
    use crate::ui_theme::ThemeAssets;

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
                alt_name: String::new(),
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

    #[test]
    fn baked_pin_and_sidebar_layer_caches_hit_across_pan_and_zero_on_clear() {
        let snap = sample_snapshot("vi", false);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 16, 4 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        let out1 = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("initial render");
        wm_cache.main_pixmap = Some(out1.pixmap);
        assert!(!wm_cache.baked_pins.is_empty(), "expected baked pin cache entry");
        let hits_after_1 = wm_cache.ui_cache_hits;

        // Panning moves the camera only; sidebar, top pills, and baked pins must hit cache.
        ui.camera.center_wx += 40.0;
        ui.follow_player = false;
        let out2 = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("panned render");
        wm_cache.main_pixmap = Some(out2.pixmap);
        assert!(
            wm_cache.ui_cache_hits > hits_after_1,
            "expected UI layer cache hit across pan: before={hits_after_1} after={}",
            wm_cache.ui_cache_hits
        );
        assert!(wm_cache.approx_bytes() > 0);

        wm_cache.clear();
        assert_eq!(wm_cache.approx_bytes(), 0);
        assert!(wm_cache.baked_pins.is_empty());
        assert_eq!(wm_cache.ui_cache_hits, 0);
    }

    #[test]
    fn renders_500_pins_with_bounded_paint_time() {
        let mut snap = sample_snapshot("en", false);
        let mut pins = Vec::with_capacity(500);
        for i in 0..500usize {
            let row = (i / 25) as f64;
            let col = (i % 25) as f64;
            pins.push(RadarPin {
                id: format!("p{i}"),
                lat: -7185.0 + (row - 10.0) * 14.0,
                lng: -5075.0 + (col - 12.0) * 14.0,
                label_id: if i % 2 == 0 { 5 } else { 17 },
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: "Anemoculus".to_owned(),
            });
        }
        snap.pins = Arc::new(pins);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 16, 4 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // Warm once at 1920x1080 to populate overscanned TileCanvasCache, baked pins & UI caches.
        let warm = render_world_map(
            &snap, &ui, 1920.0, 1080.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("warm 500-pin render");
        wm_cache.main_pixmap = Some(warm.pixmap);
        assert!(warm.visible_pins >= 100);

        // Measure 15 consecutive interactive drag-pan frames at 1920x1080 with 500 pins.
        ui.dragging = true;
        ui.follow_player = false;
        let tc_before = wm_cache.tile_canvas_hits;
        let mut pan_ms = Vec::with_capacity(15);
        for _ in 0..15 {
            ui.camera.center_wx += 12.0;
            ui.camera.center_wy += 7.0;
            let out = render_world_map(
                &snap, &ui, 1920.0, 1080.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("500-pin 1080p drag-pan render");
            pan_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }
        assert_eq!(
            wm_cache.tile_canvas_hits - tc_before,
            15,
            "all 15 drag frames inside overscan window must hit TileCanvasCache"
        );

        // Measure 6 interactive smooth-zoom frames at 1920x1080 (scaled TileCanvas blit path).
        ui.dragging = false;
        ui.fast_interactive = true;
        let mut zoom_ms = Vec::with_capacity(6);
        for _ in 0..6 {
            ui.camera.zoom += 0.08;
            let out = render_world_map(
                &snap, &ui, 1920.0, 1080.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("500-pin 1080p smooth-zoom render");
            zoom_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }

        pan_ms.sort_by(|a, b| a.total_cmp(b));
        zoom_ms.sort_by(|a, b| a.total_cmp(b));
        let pan_med = pan_ms[pan_ms.len() / 2];
        let pan_p90 = pan_ms[(pan_ms.len() * 9 / 10).min(pan_ms.len() - 1)];
        let zoom_med = zoom_ms[zoom_ms.len() / 2];
        eprintln!(
            "[wm-bench 1920x1080 500-pins] cold={:.2}ms | drag_pan median={:.2}ms ({:.0} FPS) p90={:.2}ms | smooth_zoom median={:.2}ms ({:.0} FPS)",
            warm.paint_ms,
            pan_med,
            1000.0 / pan_med.max(0.01),
            pan_p90,
            zoom_med,
            1000.0 / zoom_med.max(0.01),
        );
        assert!(pan_p90.is_finite() && pan_p90 >= 0.0);
        assert!(
            pan_p90 < 250.0,
            "500-pin 1080p warm pan p90 took too long: {pan_p90:.2} ms"
        );
    }

    #[test]
    fn target_lock_pill_focus_star_manual_pick_and_17_hotkeys() {
        let mut snap = sample_snapshot("en", false);
        snap.hotkeys = [
            "world_map_toggle", "nav_mark", "nav_undo", "nav_next", "nav_guide",
            "nav_guide_next", "nav_toggle", "radar_toggle", "nav_unlock", "nav_layout",
            "route_prev", "route_next", "route_stop", "nav_detour", "nav_floor", "switch", "debug",
        ]
        .into_iter()
        .map(|act| HotkeyRow {
            action: act.to_owned(),
            label: act.to_owned(),
            binding: "alt+k".to_owned(),
            severity: "ok".to_owned(),
            conflict_hint: String::new(),
        })
        .collect();
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 16, 4 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        let map_out = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("map render");
        wm_cache.main_pixmap = Some(map_out.pixmap);
        assert!(map_out.hits.iter().any(|h| h.target == WorldMapHitTarget::FocusLockedTarget));
        assert!(map_out.hits.iter().any(|h| h.target == WorldMapHitTarget::UnlockTarget));
        assert!(map_out.hits.iter().any(|h| h.target == WorldMapHitTarget::ToggleFocusLabel(5)));
        assert!(map_out.hits.iter().any(|h| h.target == WorldMapHitTarget::ClearFocusKeys));
        assert!(map_out.hits.iter().any(|h| h.target == WorldMapHitTarget::ToggleManualPick));

        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::ToggleFocusLabel(5), &snap),
            Some(WorldMapAction::ToggleFocusLabel { map_id: 2, label_id: 5 })
        );
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::UnlockTarget, &snap),
            Some(WorldMapAction::UnlockTarget)
        );
        assert!(ui.apply_hit(WorldMapHitTarget::ToggleManualPick, &snap).is_none());
        assert!(ui.manual_pick_mode);

        // Settings -> Hotkeys renders all 17 hotkey slots (no 14-row cap).
        ui.right_drawer = RightDrawerMode::Settings(SettingsTab::Hotkeys);
        let hk_out = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("hotkeys drawer render");
        let rec_hits = hk_out
            .hits
            .iter()
            .filter(|h| matches!(h.target, WorldMapHitTarget::RecordHotkey(_)))
            .count();
        assert_eq!(rec_hits, 17, "expected all 17 hotkey rows, got {rec_hits}");
    }

    #[test]
    fn overscanned_tile_canvas_hits_cache_and_zero_jitter_lockstep_on_pan() {
        let snap = sample_snapshot("vi", false);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 16, 4 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        let out1 = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("cold render");
        wm_cache.main_pixmap = Some(out1.pixmap);
        let pin1 = out1
            .hits
            .iter()
            .find(|h| h.target == WorldMapHitTarget::PinHit("900101".to_owned()))
            .expect("pin 900101 on frame 1")
            .rect
            .clone();

        // Pan by fractional world delta inside the ±256 px overscan window while dragging.
        ui.dragging = true;
        ui.follow_player = false;
        let scale = 2f64.powf(ui.camera.zoom);
        let dx_px = 37.4;
        let dy_px = -21.6;
        ui.camera.center_wx += dx_px / scale;
        ui.camera.center_wy += dy_px / scale;

        let ui_hits_before = wm_cache.ui_cache_hits;
        let tc_hits_before = wm_cache.tile_canvas_hits;
        let out2 = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("pan render");
        wm_cache.main_pixmap = Some(out2.pixmap);
        assert_eq!(wm_cache.tile_canvas_hits, tc_hits_before + 1, "expected fast overscan pan blit");
        // Sidebar + top pills + floating controls + telemetry must all hit cache during drag.
        assert!(
            wm_cache.ui_cache_hits >= ui_hits_before + 3,
            "expected >= 3 UI layer cache hits during drag pan, got {}",
            wm_cache.ui_cache_hits - ui_hits_before
        );

        let pin2 = out2
            .hits
            .iter()
            .find(|h| h.target == WorldMapHitTarget::PinHit("900101".to_owned()))
            .expect("pin 900101 on frame 2")
            .rect
            .clone();
        // Pin shift must equal exact integer rounded pan shift (0 px terrain-vs-pin wobble).
        assert!(
            ((pin1.x - pin2.x) - dx_px.round() as f32).abs() < 0.01,
            "pin X delta must lockstep integer pan: before={} after={} expected_shift={}",
            pin1.x,
            pin2.x,
            dx_px.round()
        );
        assert!(
            ((pin1.y - pin2.y) - dy_px.round() as f32).abs() < 0.01,
            "pin Y delta must lockstep integer pan: before={} after={} expected_shift={}",
            pin1.y,
            pin2.y,
            dy_px.round()
        );
    }

    #[test]
    fn recenter_works_from_other_map_and_shows_toast_when_no_pos() {
        let mut snap = sample_snapshot("vi", false);
        snap.viewed_map_id = 7;
        snap.player_map_id = 2;
        snap.player_map_name = "Teyvat".to_owned();
        let mut ui = WorldMapUiState {
            follow_player: false,
            ..Default::default()
        };

        // Bottom-right reticle (`ToggleFollow`) and bottom-center pill (`CenterPlayer`) both switch back.
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::ToggleFollow, &snap),
            Some(WorldMapAction::SelectMap(2))
        );
        assert!(ui.follow_player);
        assert!(ui.active_toast().is_some());

        ui.follow_player = false;
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::CenterPlayer, &snap),
            Some(WorldMapAction::SelectMap(2))
        );
        assert!(ui.follow_player);

        // When no player position is available yet, clicking shows an informative toast (never silent no-op).
        snap.player_pos = None;
        ui.inline_toast = None;
        assert_eq!(ui.apply_hit(WorldMapHitTarget::ToggleFollow, &snap), None);
        assert!(
            ui.active_toast().is_some(),
            "expected informative toast when player_pos is missing"
        );
    }

    #[test]
    fn every_rendered_hit_target_has_non_noop_handler() {
        let mut snap = sample_snapshot("vi", true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 16, 4 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        let mut all_targets: Vec<WorldMapHitTarget> = Vec::new();
        let states: Vec<WorldMapUiState> = vec![
            WorldMapUiState {
                follow_player: false,
                manual_pick_mode: true,
                context_menu: Some(layout::ContextMenuState {
                    lx: 600.0,
                    ly: 400.0,
                    world_wx: -5050.0,
                    world_wy: -7165.0,
                }),
                ..Default::default()
            },
            WorldMapUiState {
                selected_pin_id: Some("900101".to_owned()),
                right_drawer: RightDrawerMode::PinDetail("900101".to_owned()),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Settings(SettingsTab::Control),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Settings(SettingsTab::Hotkeys),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Settings(SettingsTab::RoutesDiag),
                ..Default::default()
            },
            WorldMapUiState {
                region_picker_open: true,
                ..Default::default()
            },
            WorldMapUiState {
                route_reset_menu_open: true,
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::RouteSections,
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Routes(RoutesDrawerTab::Library),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Routes(RoutesDrawerTab::Import),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Routes(RoutesDrawerTab::Community),
                ..Default::default()
            },
            WorldMapUiState {
                right_drawer: RightDrawerMode::Settings(SettingsTab::Control),
                drawer_scroll_y: 420.0,
                ..Default::default()
            },
            WorldMapUiState {
                lang_menu_open: true,
                ..Default::default()
            },
        ];
        snap.manual_floor_locked = true;
        for u in &states {
            let out = render_world_map(
                &snap, u, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("render for hit audit");
            wm_cache.main_pixmap = Some(out.pixmap);
            for hr in out.hits {
                if !matches!(
                    hr.target,
                    WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PanelBlocker
                ) && !all_targets.contains(&hr.target)
                {
                    all_targets.push(hr.target);
                }
            }
        }
        assert!(all_targets.len() >= 30, "expected rich set of UI controls, got {}", all_targets.len());

        // Also audit the empty-map onboarding card hit targets (`DismissEmptyGuide`, `ToggleRoutesDrawer`).
        let mut empty_snap = sample_snapshot("vi", false);
        empty_snap.pins = Arc::new(Vec::new());
        empty_snap.target = None;
        empty_snap.pin_source_mode = "no_browser_local".to_owned();
        let empty_ui = WorldMapUiState::default();
        let empty_out = render_world_map(
            &empty_snap, &empty_ui, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("render empty map onboarding card");
        for hr in empty_out.hits {
            if !matches!(
                hr.target,
                WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PanelBlocker
            ) && !all_targets.contains(&hr.target)
            {
                all_targets.push(hr.target);
            }
        }
        assert!(
            all_targets.contains(&WorldMapHitTarget::DismissEmptyGuide),
            "empty-map onboarding card must expose DismissEmptyGuide"
        );

        // Also audit the live Web Map override sidebar button (`SyncFiltersFromWeb`).
        let mut live_ov_snap = sample_snapshot("vi", false);
        live_ov_snap.pin_source_mode = "browser_live".to_owned();
        live_ov_snap.active_web_provider = "hoyolab".to_owned();
        live_ov_snap.web_filter_overridden = true;
        let live_ov_out = render_world_map(
            &live_ov_snap, &WorldMapUiState::default(), 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("render live override sidebar");
        for hr in live_ov_out.hits {
            if !matches!(
                hr.target,
                WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PanelBlocker
            ) && !all_targets.contains(&hr.target)
            {
                all_targets.push(hr.target);
            }
        }
        assert!(
            all_targets.contains(&WorldMapHitTarget::SyncFiltersFromWeb),
            "live override sidebar must expose SyncFiltersFromWeb"
        );
        assert!(
            all_targets.contains(&WorldMapHitTarget::CycleGuideSource),
            "Control tab must expose CycleGuideSource"
        );

        // Verify every single rendered control either emits an Action OR mutates UI state/toast.
        for target in all_targets {
            let mut u = WorldMapUiState {
                follow_player: false,
                context_menu: Some(layout::ContextMenuState {
                    lx: 600.0,
                    ly: 400.0,
                    world_wx: -5050.0,
                    world_wy: -7165.0,
                }),
                ..Default::default()
            };
            if matches!(target, WorldMapHitTarget::SettingsTab(SettingsTab::Control)) {
                u.right_drawer = RightDrawerMode::Settings(SettingsTab::Hotkeys);
            }
            if matches!(target, WorldMapHitTarget::DrawerClose) {
                u.right_drawer = RightDrawerMode::Settings(SettingsTab::Control);
            }
            if matches!(target, WorldMapHitTarget::SetFloor(None)) {
                u.selected_floor_id = Some(1);
                u.view_underground = true;
            }
            if matches!(target, WorldMapHitTarget::ClearSearch) {
                u.search_query = "abc".to_owned();
            }
            if matches!(target, WorldMapHitTarget::JumpToGroup(_)) {
                u.sidebar_max_scroll_y = 1000.0;
                u.sidebar_scroll_y = 999.0;
            }
            if matches!(target, WorldMapHitTarget::ClearRouteSectionSearch) {
                u.route_sec_search_query = "abc".to_owned();
            }
            if matches!(
                target,
                WorldMapHitTarget::ClearRouteShareUrl | WorldMapHitTarget::ImportRouteShareUrl
            ) {
                u.route_share_url_query =
                    "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=123"
                        .to_owned();
            }
            if matches!(target, WorldMapHitTarget::ClearRouteSearch) {
                u.route_search_query = "abc".to_owned();
            }
            if matches!(target, WorldMapHitTarget::SubmitRouteSearch) {
                u.right_drawer = RightDrawerMode::Routes(RoutesDrawerTab::Community);
            }
            let before_zoom = u.camera.zoom;
            let before_cx = u.camera.center_wx;
            let before_cy = u.camera.center_wy;
            let before_sb = u.sidebar_collapsed;
            let before_sel_only = u.selected_only;
            let before_focus = u.focused_input;
            let before_drawer = u.right_drawer.clone();
            let before_follow = u.follow_player;
            let before_floor = u.selected_floor_id;
            let before_ug = u.view_underground;
            let before_pick = u.manual_pick_mode;
            let before_lock_fl = u.manual_lock_floor;
            let before_slider = u.active_slider_drag;
            let before_rec = u.recording_hotkey.clone();
            let before_grp_len = u.collapsed_groups.len();
            let before_confirms = (
                u.quit_confirm_armed,
                u.reset_hk_confirm_armed,
                u.clear_route_confirm_armed,
                u.clear_pending_confirm_armed,
                u.delete_route_confirm.clone(),
            );
            let before_q = u.search_query.clone();
            let before_reg_open = u.region_picker_open;
            let before_lang_open = u.lang_menu_open;
            let before_rt_reset_open = u.route_reset_menu_open;
            let before_rt_hide_done = u.route_sec_hide_done;
            let before_sb_scroll = u.sidebar_scroll_y;
            let before_rt_sec_q = u.route_sec_search_query.clone();
            let before_rt_url_q = u.route_share_url_query.clone();
            let before_rt_q = u.route_search_query.clone();
            let before_empty_dismissed = u.empty_guide_dismissed;

            let act = u.apply_hit(target.clone(), &snap);
            let mutated = act.is_some()
                || (u.camera.zoom - before_zoom).abs() > 1e-6
                || (u.camera.center_wx - before_cx).abs() > 1e-6
                || (u.camera.center_wy - before_cy).abs() > 1e-6
                || u.sidebar_collapsed != before_sb
                || u.selected_only != before_sel_only
                || u.focused_input != before_focus
                || u.right_drawer != before_drawer
                || u.follow_player != before_follow
                || u.selected_floor_id != before_floor
                || u.view_underground != before_ug
                || u.manual_pick_mode != before_pick
                || u.manual_lock_floor != before_lock_fl
                || u.active_slider_drag != before_slider
                || u.recording_hotkey != before_rec
                || u.collapsed_groups.len() != before_grp_len
                || (
                    u.quit_confirm_armed,
                    u.reset_hk_confirm_armed,
                    u.clear_route_confirm_armed,
                    u.clear_pending_confirm_armed,
                    u.delete_route_confirm.clone(),
                ) != before_confirms
                || u.search_query != before_q
                || u.region_picker_open != before_reg_open
                || u.lang_menu_open != before_lang_open
                || u.route_reset_menu_open != before_rt_reset_open
                || u.route_sec_hide_done != before_rt_hide_done
                || (u.sidebar_scroll_y - before_sb_scroll).abs() > 1e-6
                || u.route_sec_search_query != before_rt_sec_q
                || u.route_share_url_query != before_rt_url_q
                || u.route_search_query != before_rt_q
                || u.empty_guide_dismissed != before_empty_dismissed
                || u.active_toast().is_some();
            assert!(
                mutated,
                "rendered hit target {target:?} acted as a dead placeholder!"
            );
        }
    }

    #[test]
    fn sidebar_icons_refresh_immediately_when_decoded_from_disk_without_scroll() {
        struct StaticDiskAssets;
        impl RadarAssetSource for StaticDiskAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
                Arc::new(gh_core::multimap::MultimapDb::default())
            }
            fn tile_generation(&self) -> u64 {
                0
            }
            fn icon_generation(&self) -> u64 {
                // Disk-cached icons NEVER bump network `icon_generation()`.
                0
            }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> {
                None
            }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> {
                None
            }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> {
                None
            }
        }

        let snap = sample_snapshot("vi", false);
        let ui = WorldMapUiState::default();
        let bank = Mutex::new(DecodedAssetBank::with_limits(8, 4 << 20, 64, 8 << 20, 2, 4 << 20));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();
        let assets = StaticDiskAssets;

        // Frame 1: icon 5 missing -> sidebar draws fallback monogram and caches sidebar_layer.
        let out1 = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("frame 1");
        let px1 = out1.pixmap.data().to_vec();
        wm_cache.main_pixmap = Some(out1.pixmap);

        // Background decoder finishes reading cached icon 5 from disk (`icon_generation()` stays 0!).
        let mut icon_pm = tiny_skia::Pixmap::new(32, 32).unwrap();
        icon_pm.fill(tiny_skia::Color::from_rgba8(230, 60, 40, 255));
        bank.lock()
            .unwrap()
            .insert_icon(crate::map_viewport::IconKey::Label(2, 5), Arc::new(icon_pm));

        // Frame 2: ZERO scrolling -> sidebar_layer MUST invalidate via bank.icon_rev and draw the icon!
        let out2 = render_world_map(
            &snap, &ui, 1280.0, 780.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("frame 2");
        assert_ne!(
            px1,
            out2.pixmap.data(),
            "sidebar must repaint real decoded icon without scrolling even when icon_generation == 0"
        );
    }

    #[test]
    fn real_tile_2560x1440_500_pins_pan_edge_crossing_and_zoom_perf() {
        let db_json = serde_json::json!({
            "maps": {
                "2": {
                    "name": "Teyvat",
                    "detail_v2": {
                        "map_version": "test_v1",
                        "total_size": [24576.0, 24576.0],
                        "padding": [0.0, 0.0],
                        "min_zoom": -2,
                        "max_zoom": 0,
                        "origin": [12288.0, 12288.0],
                        "original_map_size": [24576.0, 24576.0]
                    }
                }
            }
        });
        let db = Arc::new(
            gh_core::multimap::MultimapDb::from_json_str(&db_json.to_string())
                .expect("test multimap db"),
        );
        struct TileMockAssets {
            db: Arc<gh_core::multimap::MultimapDb>,
        }
        impl RadarAssetSource for TileMockAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
                Arc::clone(&self.db)
            }
            fn tile_generation(&self) -> u64 { 0 }
            fn icon_generation(&self) -> u64 { 0 }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> { None }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> { None }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> { None }
        }
        let assets = TileMockAssets { db };

        // Populate real opaque 256x256 terrain tiles across z=-1 covering full 2560x1440 + overscan.
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            512,
            160 << 20,
            64,
            8 << 20,
            2,
            4 << 20,
        ));
        {
            let mut b = bank.lock().unwrap();
            let mut tile_pm = tiny_skia::Pixmap::new(256, 256).unwrap();
            for (idx, px) in tile_pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[0] = ((idx & 0xFF) as u8).saturating_add(30);
                px[1] = (((idx >> 8) & 0xFF) as u8).saturating_add(50);
                px[2] = 68;
                px[3] = 255;
            }
            let shared_tile = Arc::new(tile_pm);
            for ty in 2..20 {
                for tx in 5..28 {
                    b.insert_tile((2, -1, tx, ty), Arc::clone(&shared_tile));
                }
            }
        }

        let mut snap = sample_snapshot("vi", false);
        let mut pins = Vec::with_capacity(500);
        for i in 0..500usize {
            let row = (i / 25) as f64;
            let col = (i % 25) as f64;
            pins.push(RadarPin {
                id: format!("p{i}"),
                lat: -7185.0 + (row - 10.0) * 18.0,
                lng: -5075.0 + (col - 12.0) * 18.0,
                label_id: if i % 2 == 0 { 5 } else { 17 },
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: "Anemoculus".to_owned(),
            });
        }
        snap.pins = Arc::new(pins);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // 1. Cold 2560x1440 Bilinear render with real tiles + 500 pins.
        let cold = render_world_map(
            &snap, &ui, 2560.0, 1440.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("cold 1440p real-tile render");
        wm_cache.main_pixmap = Some(cold.pixmap);

        // 2. 15 drag-pan frames inside overscan (even while a new tile arrives -> MUST NOT rebuild!).
        ui.dragging = true;
        ui.follow_player = false;
        let tc_before = wm_cache.tile_canvas_hits;
        let mut pan_ms = Vec::with_capacity(15);
        for step in 0..15 {
            if step == 5 {
                let extra = Arc::new(tiny_skia::Pixmap::new(256, 256).unwrap());
                bank.lock().unwrap().insert_tile((2, 0, 1, 1), extra);
            }
            ui.camera.center_wx += 14.0;
            ui.camera.center_wy += 8.0;
            let out = render_world_map(
                &snap, &ui, 2560.0, 1440.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("1440p pan frame");
            pan_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }
        assert_eq!(
            wm_cache.tile_canvas_hits - tc_before,
            15,
            "mid-drag tile arrival must NOT flush TileCanvasCache"
        );

        // 3. Cross ±256 px overscan edge mid-drag -> fast direct opaque tile blitter.
        ui.camera.center_wx += 900.0;
        let edge_out = render_world_map(
            &snap, &ui, 2560.0, 1440.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("1440p edge-cross frame");
        wm_cache.main_pixmap = Some(edge_out.pixmap);

        // 4. Smooth zoom frames at 2560x1440.
        ui.dragging = false;
        ui.fast_interactive = true;
        let mut zoom_ms = Vec::with_capacity(8);
        for _ in 0..8 {
            ui.camera.zoom += 0.06;
            let out = render_world_map(
                &snap, &ui, 2560.0, 1440.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("1440p smooth zoom frame");
            zoom_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }

        // 5. HQ Bilinear settle after interaction ends.
        ui.fast_interactive = false;
        let settle_out = render_world_map(
            &snap, &ui, 2560.0, 1440.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("1440p HQ settle frame");
        wm_cache.main_pixmap = Some(settle_out.pixmap);

        pan_ms.sort_by(|a, b| a.total_cmp(b));
        zoom_ms.sort_by(|a, b| a.total_cmp(b));
        let pan_med = pan_ms[pan_ms.len() / 2];
        let pan_p90 = pan_ms[(pan_ms.len() * 9 / 10).min(pan_ms.len() - 1)];
        let zoom_med = zoom_ms[zoom_ms.len() / 2];
        eprintln!(
            "[wm-bench 2560x1440 REAL-TILES 500-pins] cold_hq={:.2}ms | drag_pan med={:.2}ms ({:.0} FPS) p90={:.2}ms | edge_cross={:.2}ms ({:.0} FPS) | smooth_zoom med={:.2}ms ({:.0} FPS) | hq_settle={:.2}ms",
            cold.paint_ms,
            pan_med,
            1000.0 / pan_med.max(0.01),
            pan_p90,
            edge_out.paint_ms,
            1000.0 / edge_out.paint_ms.max(0.01),
            zoom_med,
            1000.0 / zoom_med.max(0.01),
            settle_out.paint_ms,
        );
        assert!(pan_p90 < 350.0, "1440p pan too slow: {pan_p90:.2} ms");
    }

    #[test]
    fn fractional_zoom_2560x1440_tiles_never_evict_or_glitch_loop() {
        // Reproduces the real-world 2560x1440 fractional-zoom black-square flashing bug:
        // at zoom = -0.95 (dpi 1.0), ceil(-0.95) = 0 draws 256px tiles at ~132px -> ~360 tiles
        // across the 3072x1952 overscanned TileCanvasCache, far exceeding the old 96-tile LRU cap.
        let db_json = serde_json::json!({
            "maps": {
                "2": {
                    "name": "Teyvat",
                    "detail_v2": {
                        "map_version": "test_v1",
                        "total_size": [24576.0, 24576.0],
                        "padding": [0.0, 0.0],
                        "min_zoom": -2,
                        "max_zoom": 0,
                        "origin": [12288.0, 12288.0],
                        "original_map_size": [24576.0, 24576.0]
                    }
                }
            }
        });
        let db = Arc::new(
            gh_core::multimap::MultimapDb::from_json_str(&db_json.to_string())
                .expect("test multimap db"),
        );
        struct FixedAssets {
            db: Arc<gh_core::multimap::MultimapDb>,
        }
        impl RadarAssetSource for FixedAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
                Arc::clone(&self.db)
            }
            fn tile_generation(&self) -> u64 { 0 }
            fn icon_generation(&self) -> u64 { 0 }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> { None }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> { None }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> { None }
        }
        let assets = FixedAssets { db };

        // Start intentionally with the OLD cramped 96-tile cap to prove dynamic anti-thrash floor works!
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            96,
            64 << 20,
            64,
            8 << 20,
            2,
            4 << 20,
        ));
        let mut tile_pm = tiny_skia::Pixmap::new(256, 256).unwrap();
        for px in tile_pm.data_mut().as_chunks_mut::<4>().0.iter_mut() {
            *px = [92, 134, 88, 255]; // distinct terrain green (far from dark ocean [0x14,0x1A,0x26])
        }
        let green_tile = Arc::new(tile_pm);

        let snap = sample_snapshot("vi", false);
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);
        ui.camera.zoom = -0.95; // worst-case fractional zoom right above -1.0 -> tz = 0 (~360 tiles!)
        ui.sidebar_collapsed = true;
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // Cycle 1: Render discovers all missing tiles & expands LRU capacity past visible count.
        let mut requested: Vec<(i32, i32, i32)> = Vec::new();
        {
            let mut on_tile = |tz: i32, tx: i32, ty: i32| requested.push((tz, tx, ty));
            let mut on_icon = |_: crate::map_viewport::IconKey| {};
            let mut on_ui = |_: crate::map_viewport::MarkerUiKind| {};
            let mut on_ug = |_: i32, _: i32, _: i32| {};
            let out1 = render_world_map(
                &snap,
                &ui,
                2560.0,
                1440.0,
                1.0,
                Some(&assets),
                &bank,
                &mut wm_cache,
                &mut theme,
                &mut fonts,
                Some(render::MissingAssetCallbacks {
                    on_missing_tile: &mut on_tile,
                    on_missing_icon: &mut on_icon,
                    on_missing_ui: &mut on_ui,
                    on_missing_ug: &mut on_ug,
                }),
            )
            .expect("cycle 1");
            wm_cache.main_pixmap = Some(out1.pixmap);
        }
        assert!(
            requested.len() > 200,
            "test must cover >200 tiles at 2560x1440 fractional zoom, got {}",
            requested.len()
        );
        // Simulate background decoder workers inserting every requested tile.
        {
            let mut b = bank.lock().unwrap();
            for &(tz, tx, ty) in &requested {
                b.insert_tile((2, tz, tx, ty), Arc::clone(&green_tile));
            }
        }

        // Cycles 2..5: Re-render stationary viewport -> MUST have 0 missing tiles, 0 ocean pixels
        // across the map interior, and stable bank.content_rev (zero eviction thrashing!).
        let rev_settled = bank.lock().unwrap().content_rev;
        for cycle in 2..=5 {
            let mut miss_count = 0usize;
            let mut on_tile = |_: i32, _: i32, _: i32| miss_count += 1;
            let mut on_icon = |_: crate::map_viewport::IconKey| {};
            let mut on_ui = |_: crate::map_viewport::MarkerUiKind| {};
            let mut on_ug = |_: i32, _: i32, _: i32| {};
            let out = render_world_map(
                &snap,
                &ui,
                2560.0,
                1440.0,
                1.0,
                Some(&assets),
                &bank,
                &mut wm_cache,
                &mut theme,
                &mut fonts,
                Some(render::MissingAssetCallbacks {
                    on_missing_tile: &mut on_tile,
                    on_missing_icon: &mut on_icon,
                    on_missing_ui: &mut on_ui,
                    on_missing_ug: &mut on_ug,
                }),
            )
            .expect("settled cycle");
            assert_eq!(
                miss_count, 0,
                "cycle {cycle}: visible tiles were evicted into a black-square thrashing loop!"
            );
            // Sample a 6x4 interior grid on the rendered TileCanvasCache: every point must be green terrain, never dark ocean!
            let tc = wm_cache.tile_canvas.as_ref().expect("tile canvas present");
            for gy in 1..=4 {
                for gx in 1..=6 {
                    let px = tc.pixmap.pixel(gx * 420, gy * 360).expect("sample pixel");
                    assert!(
                        px.green() > 110 && px.red() > 70,
                        "cycle {cycle}: sample ({gx},{gy}) rendered blank ocean glitch: {px:?}"
                    );
                }
            }
            wm_cache.main_pixmap = Some(out.pixmap);
        }
        assert_eq!(bank.lock().unwrap().content_rev, rev_settled);
        // Verify overview tiles stay pinned in overview_tiles even after 200+ high-zoom inserts.
        assert!(
            !bank.lock().unwrap().overview_tiles.is_empty(),
            "min_zoom overview tiles must stay pinned against high-zoom LRU eviction"
        );
    }

    #[test]
    fn routes_drawer_tabs_search_community_preview_and_delete_confirm_work() {
        let mut snap = sample_snapshot("vi", false);
        snap.comm_preview = Some(CommunityPreviewUiData {
            pack_id: "pack_a".to_owned(),
            source: "bettergi".to_owned(),
            title: "Philia Mushrooms".to_owned(),
            map_id: 2,
            branches: vec![CommunityPreviewBranchRow {
                label: "Mondstadt".to_owned(),
                segments: vec![
                    CommunityPreviewSegRow {
                        rel_path: "a/seg1.json".to_owned(),
                        label: "Springvale".to_owned(),
                        spot_count_hint: 12,
                        default_selected: true,
                    },
                    CommunityPreviewSegRow {
                        rel_path: "a/seg2.json".to_owned(),
                        label: "Dawn Winery".to_owned(),
                        spot_count_hint: 8,
                        default_selected: false,
                    },
                ],
            }],
        });

        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snap, true);

        // Open Routes Drawer -> starts on Library because sample_snapshot has saved_route_rows.
        let act = ui.apply_hit(WorldMapHitTarget::ToggleRoutesDrawer, &snap);
        assert_eq!(ui.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Library));
        assert_eq!(act, Some(WorldMapAction::RefreshSavedRoutes));

        // 2-click DeleteSavedRoute confirm.
        let fname = snap.saved_route_rows[0].filename.clone();
        assert_eq!(ui.apply_hit(WorldMapHitTarget::DeleteSavedRoute(fname.clone()), &snap), None);
        assert_eq!(ui.delete_route_confirm.as_deref(), Some(fname.as_str()));
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::DeleteSavedRoute(fname.clone()), &snap),
            Some(WorldMapAction::DeleteSavedRoute(fname))
        );

        // Switch to Community tab, change category & current-map-only toggle.
        let _ = ui.apply_hit(WorldMapHitTarget::RoutesTab(RoutesDrawerTab::Community), &snap);
        assert_eq!(ui.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Community));
        let cat_act = ui.apply_hit(WorldMapHitTarget::SetCommCategory("oculi".to_owned()), &snap);
        assert!(matches!(
            cat_act,
            Some(WorldMapAction::FetchCommunityCatalog { ref category, offset: 0, .. })
                if category == "oculi"
        ));
        let map_only = ui.apply_hit(WorldMapHitTarget::ToggleCommCurrentMapOnly, &snap);
        assert!(ui.comm_current_map_only);
        assert!(matches!(
            map_only,
            Some(WorldMapAction::FetchCommunityCatalog { map_id: Some(2), offset: 0, .. })
        ));

        // Preview branch presets & toggle path -> download selected paths.
        assert_eq!(ui.apply_hit(WorldMapHitTarget::CommPreviewPreset(1), &snap), None);
        let dl_all = ui.apply_hit(WorldMapHitTarget::CommPreviewDownloadSelected, &snap);
        match dl_all {
            Some(WorldMapAction::DownloadCommunityPack { selected_paths, .. }) => {
                assert_eq!(selected_paths, vec!["a/seg1.json", "a/seg2.json"]);
            }
            other => panic!("expected DownloadCommunityPack with 2 paths, got {other:?}"),
        }
        assert_eq!(
            ui.apply_hit(WorldMapHitTarget::CommPreviewTogglePath("a/seg2.json".to_owned()), &snap),
            None
        );
        let dl_one = ui.apply_hit(WorldMapHitTarget::CommPreviewDownloadSelected, &snap);
        match dl_one {
            Some(WorldMapAction::DownloadCommunityPack { selected_paths, .. }) => {
                assert_eq!(selected_paths, vec!["a/seg1.json"]);
            }
            other => panic!("expected DownloadCommunityPack with 1 path, got {other:?}"),
        }

        // Render both Library & Community (with Preview) cleanly without panicking.
        let mut ui_lib = WorldMapUiState::default();
        ui_lib.sync_to_player(&snap, true);
        ui_lib.right_drawer = RightDrawerMode::Routes(RoutesDrawerTab::Library);
        assert!(render_world_map_png(&snap, &ui_lib, DEFAULT_WM_W, DEFAULT_WM_H, 1.0, None).is_ok());

        let mut ui_comm = WorldMapUiState::default();
        ui_comm.sync_to_player(&snap, true);
        ui_comm.right_drawer = RightDrawerMode::Routes(RoutesDrawerTab::Community);
        assert!(render_world_map_png(&snap, &ui_comm, DEFAULT_WM_W, DEFAULT_WM_H, 1.0, None).is_ok());

        // Region picker, SelectArea(2), JumpToGroup, RouteSections drawer, Reset menu, Import tab.
        assert_eq!(ui.apply_hit(WorldMapHitTarget::ToggleRegionPicker, &snap), None);
        assert!(ui.region_picker_open);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::SelectArea(2), &snap), Some(WorldMapAction::SelectArea(2)));
        assert!(!ui.region_picker_open);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::JumpToGroup(2), &snap), None);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::ToggleRouteSectionsDrawer, &snap), None);
        assert_eq!(ui.right_drawer, RightDrawerMode::RouteSections);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::ToggleRouteResetMenu, &snap), None);
        assert!(ui.route_reset_menu_open);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::FocusActiveRouteSection, &snap), None);
        assert!(!ui.follow_player);
        assert_eq!(ui.apply_hit(WorldMapHitTarget::RoutesTab(RoutesDrawerTab::Import), &snap), None);
        assert_eq!(ui.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Import));
        assert_eq!(ui.apply_hit(WorldMapHitTarget::ToggleWaypoints, &snap), Some(WorldMapAction::ToggleWaypoints));

        // Verify outer Active-Categories Rail renders Focus Star (`ToggleFocusLabel`) even when sidebar is collapsed.
        let mut ui_col = WorldMapUiState::default();
        ui_col.sync_to_player(&snap, true);
        ui_col.sidebar_collapsed = true;
        let mut fonts = HudFonts::new();
        let mut theme = crate::ui_theme::ThemeAssets::new();
        let mut cache = WorldMapAssetsCache::new();
        let bank = Mutex::new(crate::map_viewport::DecodedAssetBank::with_limits(
            16, 4 << 20, 16, 4 << 20, 2, 4 << 20,
        ));
        let out_col = render::render_world_map(
            &snap, &ui_col, DEFAULT_WM_W, DEFAULT_WM_H, 1.0, None, &bank, &mut cache, &mut theme, &mut fonts, None,
        ).unwrap();
        assert!(
            out_col.hits.iter().any(|h| matches!(h.target, WorldMapHitTarget::ToggleFocusLabel(5))),
            "collapsed sidebar outer cart rail must expose Focus Star hit target for active label 5"
        );
    }

    #[test]
    fn world_map_ux_floor_override_sub_hits_clamp_panel_blocker_ime_and_guide_cache() {
        let mut snap = sample_snapshot("vi", true);
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            32, 8 << 20, 32, 8 << 20, 4, 4 << 20,
        ));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // 1. FloorViewMode::Surface overrides an underground player and hides UG pins.
        snap.player_is_underground = true;
        snap.player_floor_id = Some(101);
        snap.player_floor_short = "B1".to_owned();
        snap.available_floors = vec![(101, "B1".to_owned())];
        snap.pins = Arc::new(vec![
            RadarPin {
                id: "surf1".to_owned(),
                lat: -7165.0,
                lng: -5050.0,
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
                id: "ug1".to_owned(),
                lat: -7160.0,
                lng: -5045.0,
                label_id: 5,
                icon_url: None,
                floor_id: Some("101".to_owned()),
                marked: false,
                is_underground: true,
                icon_sign: 0,
                z_level: -1,
                category: "Anemoculus".to_owned(),
            },
        ]);
        let mut ui_surf = WorldMapUiState {
            floor_view_mode: FloorViewMode::Surface,
            selected_floor_id: Some(101),
            view_underground: true,
            ..Default::default()
        };
        ui_surf.sync_to_player(&snap, false);
        ui_surf.camera.center_wx = -5050.0;
        ui_surf.camera.center_wy = -7165.0;
        let out_surf = render_world_map(
            &snap, &ui_surf, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("surface override render");
        assert!(out_surf.visible_pins_screen.iter().any(|(_, _, id, sf)| id == "surf1" && *sf));
        assert!(out_surf.visible_pins_screen.iter().any(|(_, _, id, sf)| id == "ug1" && !*sf));

        // 2. PanelBlocker covers both Telemetry pill and Zoom% badge so clicks/scrolls never hit map.
        let dr_none_w = 1280.0 - 14.0;
        let zoom_hit = hit_test_world_map(&out_surf.hits, dr_none_w - 18.0, 780.0 - 16.0 - 32.0 - 14.0);
        assert_eq!(zoom_hit, Some(WorldMapHitTarget::PanelBlocker), "Zoom% badge must block clicks/scroll");
        let tel_x = layout::SIDEBAR_MARGIN + layout::SIDEBAR_W + 100.0;
        let tel_hit = hit_test_world_map(&out_surf.hits, tel_x, 780.0 - 29.0);
        assert_eq!(tel_hit, Some(WorldMapHitTarget::PanelBlocker), "Telemetry pill must block clicks/scroll");

        // 3. sub_hits vertical clamp in Settings(Control) and RouteSections drawers.
        let mut snap_sec = sample_snapshot("vi", false);
        snap_sec.route_sections = (0..30)
            .map(|i| RouteSectionRow {
                index: i,
                name: format!("Section {i}"),
                color_rgba: [0x38, 0xBD, 0xF8, 0xFF],
                done: 0,
                total: 2,
                enabled: true,
                last_completed_at_ms: 0,
                is_respawned: false,
            })
            .collect();
        for drawer in [
            RightDrawerMode::Settings(SettingsTab::Control),
            RightDrawerMode::RouteSections,
        ] {
            let ui_dr = WorldMapUiState {
                right_drawer: drawer.clone(),
                drawer_scroll_y: 600.0,
                ..Default::default()
            };
            let dr_rect = ui_dr.drawer_rect(1280.0, 780.0).expect("drawer rect");
            let out_dr = render_world_map(
                &snap_sec, &ui_dr, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("scrolled drawer render");
            for hr in &out_dr.hits {
                if matches!(hr.target, WorldMapHitTarget::PanelBlocker | WorldMapHitTarget::CanvasEmpty) {
                    continue;
                }
                if hr.rect.x >= dr_rect.x
                    && hr.rect.x < dr_rect.x + dr_rect.w
                    && hr.rect.y + hr.rect.h > dr_rect.y
                {
                    assert!(
                        hr.rect.y >= dr_rect.y - 2.0 && hr.rect.y + hr.rect.h <= dr_rect.y + dr_rect.h + 2.0,
                        "drawer {drawer:?} leaked out-of-bounds hit {:?} at {:?} (drawer {:?})",
                        hr.target, hr.rect, dr_rect
                    );
                }
            }
        }

        // 4. IME isolation across input fields.
        let mut ui_ime = WorldMapUiState::default();
        ui_ime.focus_field(InputField::SearchPins);
        ui_ime.ime_composition = "nhập".to_owned();
        ui_ime.append_text("ab");
        ui_ime.focus_field(InputField::DiagNote);
        assert!(ui_ime.ime_composition.is_empty(), "switching field must clear IME composition");
        assert!(ui_ime.diag_note.is_empty());
        ui_ime.append_text("xyz");
        assert_eq!(ui_ime.search_query, "ab");
        assert_eq!(ui_ime.diag_note, "xyz");

        // 5. PinDetail clears stale guide_img_cache when switching to a pin without an image
        //    or while pending with live RadarAssetSource.
        let dummy_pm = Arc::new(tiny_skia::Pixmap::new(8, 8).unwrap());
        wm_cache.guide_img_cache = Some(("900101".to_owned(), 4, Arc::clone(&dummy_pm)));
        let mut snap_no_img = sample_snapshot("vi", true);
        if let Some(ref mut det) = snap_no_img.selected_pin_detail {
            det.pin_id = "900202".to_owned();
            det.guide_image_bytes = None;
        }
        let ui_det = WorldMapUiState {
            selected_pin_id: Some("900202".to_owned()),
            right_drawer: RightDrawerMode::PinDetail("900202".to_owned()),
            ..Default::default()
        };
        let _ = render_world_map(
            &snap_no_img, &ui_det, 1280.0, 780.0, 1.0, None, &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("pin detail render");
        assert!(
            wm_cache.guide_img_cache.is_none(),
            "switching to pin without image must clear previous pin's guide_img_cache"
        );

        struct EmptyAssets;
        impl RadarAssetSource for EmptyAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
                Arc::new(gh_core::multimap::MultimapDb::default())
            }
            fn tile_generation(&self) -> u64 { 0 }
            fn icon_generation(&self) -> u64 { 0 }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> { None }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> { None }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> { None }
        }
        wm_cache.guide_img_cache = Some(("900101".to_owned(), 4, Arc::clone(&dummy_pm)));
        if let Some(ref mut det) = snap_no_img.selected_pin_detail {
            det.pin_id = "900303".to_owned();
            det.guide_image_bytes = Some(Arc::from([1u8, 2, 3, 4]));
        }
        let assets = EmptyAssets;
        let ui_det3 = WorldMapUiState {
            selected_pin_id: Some("900303".to_owned()),
            right_drawer: RightDrawerMode::PinDetail("900303".to_owned()),
            ..Default::default()
        };
        let _ = render_world_map(
            &snap_no_img, &ui_det3, 1280.0, 780.0, 1.0, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("pin detail async pending render");
        assert!(
            wm_cache.guide_img_cache.is_none(),
            "live async decode miss must clear stale guide_img_cache"
        );

        // 6. Fractional wheel step scaling matches win32_host WM_MOUSEWHEEL formula.
        let zoom_step_for_delta = |delta: f64| WM_ZOOM_STEP * (delta / 120.0).clamp(-3.0, 3.0);
        assert!((zoom_step_for_delta(30.0) - WM_ZOOM_STEP * 0.25).abs() < 1e-9);
        assert!((zoom_step_for_delta(120.0) - WM_ZOOM_STEP).abs() < 1e-9);
        assert!((zoom_step_for_delta(600.0) - WM_ZOOM_STEP * 3.0).abs() < 1e-9);
        assert!((zoom_step_for_delta(-600.0) + WM_ZOOM_STEP * 3.0).abs() < 1e-9);
    }

    #[test]
    fn stress_5000_pins_active_route_underground_2560x1440() {
        let db_json = serde_json::json!({
            "maps": {
                "2": {
                    "name": "Teyvat",
                    "detail_v2": {
                        "map_version": "stress_v1",
                        "total_size": [24576.0, 24576.0],
                        "padding": [0.0, 0.0],
                        "min_zoom": -2,
                        "max_zoom": 0,
                        "origin": [12288.0, 12288.0],
                        "original_map_size": [24576.0, 24576.0]
                    },
                    "point_groups": [{
                        "id": 10,
                        "name": "Stress Cave",
                        "floors": [{
                            "id": 101,
                            "floor_name": "B1",
                            "floor_name_short": "B1",
                            "index": 0,
                            "overlay": {
                                "url": "https://example.invalid/ug_101.png",
                                "l_x": -5600.0,
                                "l_y": -7700.0,
                                "r_x": -4500.0,
                                "r_y": -6600.0,
                                "reflect_y": false
                            }
                        }]
                    }]
                }
            }
        });
        let db = Arc::new(
            gh_core::multimap::MultimapDb::from_json_str(&db_json.to_string())
                .expect("stress multimap db"),
        );
        struct StressAssets {
            db: Arc<gh_core::multimap::MultimapDb>,
        }
        impl RadarAssetSource for StressAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> { Arc::clone(&self.db) }
            fn tile_generation(&self) -> u64 { 0 }
            fn icon_generation(&self) -> u64 { 0 }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> { None }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> { None }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> { None }
        }
        let assets = StressAssets { db };

        let bank = Mutex::new(DecodedAssetBank::with_limits(
            512, 160 << 20, 64, 8 << 20, 8, 16 << 20,
        ));
        {
            let mut b = bank.lock().unwrap();
            let mut tile_pm = tiny_skia::Pixmap::new(256, 256).unwrap();
            for (idx, px) in tile_pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[0] = ((idx & 0xFF) as u8).saturating_add(24);
                px[1] = (((idx >> 8) & 0xFF) as u8).saturating_add(42);
                px[2] = 60;
                px[3] = 255;
            }
            let shared_tile = Arc::new(tile_pm);
            for ty in 2..20 {
                for tx in 5..28 {
                    b.insert_tile((2, -1, tx, ty), Arc::clone(&shared_tile));
                }
            }
            let mut ug_pm = tiny_skia::Pixmap::new(256, 256).unwrap();
            ug_pm.fill(tiny_skia::Color::from_rgba8(68, 92, 128, 220));
            b.insert_ug((2, 10, 101), Arc::new(ug_pm));
        }

        let mut snap = sample_snapshot("vi", false);
        snap.available_floors = vec![(101, "B1".to_owned())];
        snap.player_is_underground = true;
        snap.player_floor_id = Some(101);
        snap.player_floor_short = "B1".to_owned();
        let labels = [5i32, 17, 18, 19, 20];
        let mut pins = Vec::with_capacity(5_000);
        for i in 0..5_000usize {
            let row = (i / 100) as f64;
            let col = (i % 100) as f64;
            let is_ug = i % 2 == 0;
            pins.push(RadarPin {
                id: format!("sp{i}"),
                lat: -7185.0 + (row - 25.0) * 18.0,
                lng: -5075.0 + (col - 50.0) * 18.0,
                label_id: labels[i % labels.len()],
                icon_url: None,
                floor_id: is_ug.then(|| "101".to_owned()),
                marked: false,
                is_underground: is_ug,
                icon_sign: 0,
                z_level: if is_ug { -1 } else { 0 },
                category: "Stress".to_owned(),
            });
        }
        snap.pins = Arc::new(pins);
        snap.route_active_stops = (0..15)
            .map(|i| RouteStopMarker {
                step: i + 1,
                pin_id: format!("st{i}"),
                lat: -7300.0 + (i as f64) * 20.0,
                lng: -5220.0 + (i as f64) * 24.0,
                done: i < 3,
            })
            .collect();
        snap.route_legs = Arc::new(
            (0..20)
                .map(|i| crate::radar_map::RadarRouteLeg {
                    from_lat: -7320.0 + (i as f64) * 18.0,
                    from_lng: -5260.0 + (i as f64) * 22.0,
                    to_lat: -7302.0 + (i as f64) * 18.0,
                    to_lng: -5238.0 + (i as f64) * 22.0,
                    done: i < 4,
                    step_index: i,
                    color: [0x38, 0xBD, 0xF8, 0xFF],
                    emphasized: i < 14,
                })
                .collect(),
        );
        snap.route_overview_badges = (0..12)
            .map(|i| RouteOverviewBadge {
                section_index: i,
                lat: -7450.0 + (i as f64) * 45.0,
                lng: -5350.0 + (i as f64) * 48.0,
                color_rgba: [0x38, 0xBD, 0xF8, 0xFF],
                enabled: i % 3 != 0,
            })
            .collect();
        snap.route_teleport_leg = Some(((-5300.0, -7330.0), (-5220.0, -7300.0)));

        let dpi = 1.5f32;
        let lw = 2560.0 / dpi;
        let lh = 1440.0 / dpi;
        let mut ui = WorldMapUiState {
            floor_view_mode: FloorViewMode::Floor(101),
            selected_floor_id: Some(101),
            view_underground: true,
            ..Default::default()
        };
        ui.sync_to_player(&snap, true);
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // Warm cold frame (physical 2560x1440 at 150% DPI).
        let cold = render_world_map(
            &snap, &ui, lw, lh, dpi, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("cold stress frame");
        wm_cache.main_pixmap = Some(cold.pixmap);

        // 15 drag-pan frames.
        ui.dragging = true;
        ui.follow_player = false;
        let mut pan_ms = Vec::with_capacity(15);
        for _ in 0..15 {
            ui.camera.center_wx += 12.0;
            ui.camera.center_wy += 7.0;
            let out = render_world_map(
                &snap, &ui, lw, lh, dpi, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("stress pan frame");
            pan_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }

        // 8 smooth-zoom frames.
        ui.dragging = false;
        ui.fast_interactive = true;
        let mut zoom_ms = Vec::with_capacity(8);
        for _ in 0..8 {
            ui.camera.zoom += 0.05;
            let out = render_world_map(
                &snap, &ui, lw, lh, dpi, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("stress zoom frame");
            zoom_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }

        // 15 stationary-camera player-glide frames (must engage dirty_rect_px fast path!).
        ui.fast_interactive = false;
        ui.player_gliding = true;
        let settle = render_world_map(
            &snap, &ui, lw, lh, dpi, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
        )
        .expect("stress settle frame");
        wm_cache.main_pixmap = Some(settle.pixmap);

        let mut glide_ms = Vec::with_capacity(15);
        let mut dirty_hits = 0usize;
        for step in 0..15 {
            ui.live_pose_override = Some(layout::LivePlayerPose {
                map_id: 2,
                pos: Some((ui.camera.center_wx + step as f64 * 2.5, ui.camera.center_wy + step as f64 * 1.5)),
                body_deg: Some(step as f64 * 12.0),
                cam_deg: Some(step as f64 * 12.0 + 10.0),
                is_underground: true,
                floor_id: Some(101),
                floor_short: "B1".to_owned(),
            });
            let out = render_world_map(
                &snap, &ui, lw, lh, dpi, Some(&assets), &bank, &mut wm_cache, &mut theme, &mut fonts, None,
            )
            .expect("stress glide frame");
            if out.dirty_rect_px.is_some() {
                dirty_hits += 1;
            }
            glide_ms.push(out.paint_ms);
            wm_cache.main_pixmap = Some(out.pixmap);
        }

        pan_ms.sort_by(|a, b| a.total_cmp(b));
        zoom_ms.sort_by(|a, b| a.total_cmp(b));
        glide_ms.sort_by(|a, b| a.total_cmp(b));
        let pan_med = pan_ms[pan_ms.len() / 2];
        let zoom_med = zoom_ms[zoom_ms.len() / 2];
        let glide_med = glide_ms[glide_ms.len() / 2];
        let pan_p90 = pan_ms[(pan_ms.len() * 9 / 10).min(pan_ms.len() - 1)];
        let zoom_p90 = zoom_ms[(zoom_ms.len() * 9 / 10).min(zoom_ms.len() - 1)];
        let glide_p90 = glide_ms[(glide_ms.len() * 9 / 10).min(glide_ms.len() - 1)];
        eprintln!(
            "[wm-stress 5000-pins+route+UG 2560x1440 dpi=1.5] cold={:.2}ms | drag_pan med={:.2}ms ({:.0} FPS) p90={:.2}ms | smooth_zoom med={:.2}ms ({:.0} FPS) p90={:.2}ms | player_glide med={:.2}ms ({:.0} FPS) p90={:.2}ms | dirty_rect_hits={dirty_hits}/15",
            cold.paint_ms,
            pan_med, 1000.0 / pan_med.max(0.01), pan_p90,
            zoom_med, 1000.0 / zoom_med.max(0.01), zoom_p90,
            glide_med, 1000.0 / glide_med.max(0.01), glide_p90,
        );
        assert!(dirty_hits >= 10, "expected static-scene dirty-rect fast path on player glide, got {dirty_hits}/15");
        #[cfg(not(debug_assertions))]
        {
            assert!(pan_med < 16.0, "release drag_pan median >= 16ms: {pan_med:.2}ms");
            assert!(zoom_med < 16.0, "release smooth_zoom median >= 16ms: {zoom_med:.2}ms");
            assert!(glide_med < 16.0, "release player_glide median >= 16ms: {glide_med:.2}ms");
        }
        #[cfg(debug_assertions)]
        {
            assert!(pan_med < 1000.0, "debug drag_pan too slow: {pan_med:.2}ms");
            assert!(zoom_med < 1000.0, "debug smooth_zoom too slow: {zoom_med:.2}ms");
            assert!(glide_med < 500.0, "debug player_glide too slow: {glide_med:.2}ms");
        }
    }

    #[test]
    fn tile_canvas_rebuilds_when_tile_generation_advances_after_blurry_fallback() {
        use crate::map_viewport::{IconKey, MarkerUiKind};
        use crate::world_map::render::MissingAssetCallbacks;
        use std::sync::atomic::{AtomicU64, Ordering};
        use tiny_skia::{Color, Pixmap};

        struct DelayedTileAssets {
            db: Arc<gh_core::multimap::MultimapDb>,
            tile_gen: AtomicU64,
        }
        impl RadarAssetSource for DelayedTileAssets {
            fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
                Arc::clone(&self.db)
            }
            fn tile_generation(&self) -> u64 {
                self.tile_gen.load(Ordering::Acquire)
            }
            fn icon_generation(&self) -> u64 {
                0
            }
            fn get_color_tile_bytes(&self, _m: i32, _z: i32, _x: i32, _y: i32) -> Option<Vec<u8>> {
                None
            }
            fn prefetch_color_tiles_async(&self, _m: i32, _t: &[(i32, i32, i32)]) {}
            fn get_ug_overlay_bytes(&self, _m: i32, _g: i32, _f: i32) -> Option<Vec<u8>> {
                None
            }
            fn get_icon_bytes_or_request(&self, _m: i32, _l: i32) -> Option<Vec<u8>> {
                None
            }
        }

        let db_json = serde_json::json!({
            "maps": [{
                "id": 2,
                "name": "Teyvat",
                "detail_v2": {
                    "map_version": "test-v1",
                    "origin": [1024, 1024],
                    "min_zoom": -2,
                    "max_zoom": 0,
                    "total_size": [2048, 2048],
                    "tile_size": 256
                }
            }]
        });
        let db = Arc::new(
            gh_core::multimap::MultimapDb::from_json_str(&db_json.to_string()).unwrap(),
        );
        let assets = DelayedTileAssets {
            db,
            tile_gen: AtomicU64::new(1),
        };
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            64,
            16 * 1024 * 1024,
            64,
            4 * 1024 * 1024,
            2,
            4 * 1024 * 1024,
        ));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();
        let mut snap = sample_snapshot("en", false);
        snap.viewed_map_id = 2;
        snap.pins = Arc::new(Vec::new());
        let mut ui = WorldMapUiState::default();
        ui.camera.center_wx = 0.0;
        ui.camera.center_wy = 0.0;
        ui.camera.zoom = -0.35;

        let mut on_tile_1 = Vec::new();
        let mut cb1 = |z: i32, tx: i32, ty: i32| on_tile_1.push((z, tx, ty));
        let mut cb_icon = |_: IconKey| {};
        let mut cb_ui = |_: MarkerUiKind| {};
        let mut cb_ug = |_: i32, _: i32, _: i32| {};
        let out1 = render_world_map(
            &snap,
            &ui,
            640.0,
            480.0,
            1.0,
            Some(&assets),
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            Some(MissingAssetCallbacks {
                on_missing_tile: &mut cb1,
                on_missing_icon: &mut cb_icon,
                on_missing_ui: &mut cb_ui,
                on_missing_ug: &mut cb_ug,
            }),
        )
        .unwrap();
        assert!(out1.has_missing_tiles, "missing tiles must be flagged");
        assert!(!on_tile_1.is_empty(), "frame 1 must request missing tiles");
        assert!(
            wm_cache.static_scene_key.is_some(),
            "static_scene_key stays armed for 144Hz player glide while tile_gen is unchanged"
        );
        wm_cache.main_pixmap = Some(out1.pixmap);

        // Same camera, same bank_rev, same tile_gen -> Path 1 reuses canvas cleanly (no churn).
        let mut on_tile_2 = Vec::new();
        let mut cb2 = |z: i32, tx: i32, ty: i32| on_tile_2.push((z, tx, ty));
        let out2 = render_world_map(
            &snap,
            &ui,
            640.0,
            480.0,
            1.0,
            Some(&assets),
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            Some(MissingAssetCallbacks {
                on_missing_tile: &mut cb2,
                on_missing_icon: &mut cb_icon,
                on_missing_ui: &mut cb_ui,
                on_missing_ug: &mut cb_ug,
            }),
        )
        .unwrap();
        assert!(out2.has_missing_tiles, "canvas still missing tiles while tile_gen unchanged");
        assert!(on_tile_2.is_empty(), "unchanged tile_gen must reuse fallback canvas");
        wm_cache.main_pixmap = Some(out2.pixmap);

        // Now async HTTP completes -> tile_generation advances while bank_rev stays unchanged!
        assets.tile_gen.store(2, Ordering::Release);
        let mut on_tile_3 = Vec::new();
        let mut cb3 = |z: i32, tx: i32, ty: i32| on_tile_3.push((z, tx, ty));
        let out3 = render_world_map(
            &snap,
            &ui,
            640.0,
            480.0,
            1.0,
            Some(&assets),
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            Some(MissingAssetCallbacks {
                on_missing_tile: &mut cb3,
                on_missing_icon: &mut cb_icon,
                on_missing_ui: &mut cb_ui,
                on_missing_ug: &mut cb_ug,
            }),
        )
        .unwrap();
        assert!(
            !on_tile_3.is_empty(),
            "tile_generation bump must bypass Path 1 and re-request downloaded tiles with zero camera move"
        );
        wm_cache.main_pixmap = Some(out3.pixmap);

        // Populate every requested exact tile in the bank -> canvas settles cleanly with has_missing_tiles=false.
        {
            let mut b = bank.lock().unwrap();
            let mut tile_pm = Pixmap::new(256, 256).unwrap();
            tile_pm.fill(Color::from_rgba8(64, 128, 96, 255));
            let tile_arc = Arc::new(tile_pm);
            for (z, tx, ty) in on_tile_3 {
                b.insert_tile((2, z, tx, ty), Arc::clone(&tile_arc));
            }
        }
        let mut on_tile_4 = Vec::new();
        let mut cb4 = |z: i32, tx: i32, ty: i32| on_tile_4.push((z, tx, ty));
        let out4 = render_world_map(
            &snap,
            &ui,
            640.0,
            480.0,
            1.0,
            Some(&assets),
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            Some(MissingAssetCallbacks {
                on_missing_tile: &mut cb4,
                on_missing_icon: &mut cb_icon,
                on_missing_ui: &mut cb_ui,
                on_missing_ug: &mut cb_ug,
            }),
        )
        .unwrap();
        assert!(on_tile_4.is_empty(), "all visible tiles now decoded");
        assert!(!out4.has_missing_tiles, "settled crisp canvas must clear has_missing_tiles");
    }

    #[test]
    fn dismissed_empty_map_hint_stays_outside_player_dirty_rect_and_never_clips() {
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            16,
            4 * 1024 * 1024,
            16,
            1024 * 1024,
            1,
            1024 * 1024,
        ));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();
        let mut snap = sample_snapshot("vi", false);
        snap.viewed_map_id = 34;
        snap.player_map_id = 34;
        snap.player_pos = Some((0.0, 0.0));
        snap.pins = Arc::new(Vec::new());
        snap.target = None;

        let mut ui = WorldMapUiState {
            empty_guide_dismissed: true,
            follow_player: true,
            player_gliding: true,
            live_pose_override: Some(layout::LivePlayerPose {
                map_id: 34,
                pos: Some((0.0, 0.0)),
                body_deg: Some(0.0),
                cam_deg: Some(0.0),
                is_underground: false,
                floor_id: None,
                floor_short: String::new(),
            }),
            ..Default::default()
        };
        ui.camera.center_wx = 0.0;
        ui.camera.center_wy = 0.0;
        ui.camera.zoom = -0.35;

        let out1 = render_world_map(
            &snap,
            &ui,
            1280.0,
            720.0,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("empty map frame 1");
        let frame1_bytes = out1.pixmap.data().to_vec();
        wm_cache.main_pixmap = Some(out1.pixmap);

        // Move the player slightly within center so the dirty-rect fast path fires.
        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 34,
            pos: Some((12.0, 8.0)),
            body_deg: Some(25.0),
            cam_deg: Some(30.0),
            is_underground: false,
            floor_id: None,
            floor_short: String::new(),
        });
        let out2 = render_world_map(
            &snap,
            &ui,
            1280.0,
            720.0,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("empty map frame 2");
        assert!(
            out2.dirty_rect_px.is_some(),
            "small player move must use dirty-rect fast path"
        );
        let dirty = out2.dirty_rect_px.unwrap();
        let pill_top = 720 - 114;
        let pill_bot = 720 - 78;
        assert!(
            dirty.1.saturating_add(dirty.3) <= pill_top,
            "player dirty rect {dirty:?} must not intersect bottom hint pill y=[{pill_top}, {pill_bot}]"
        );

        let w = 1280usize;
        let frame2_bytes = out2.pixmap.data();
        // Bottom hint pill must contain drawn pixels and remain bit-identical across frames.
        let mut pill_changed_from_bg = 0usize;
        let bg_sample = &frame1_bytes[((pill_top as usize - 20) * w + 640) * 4..((pill_top as usize - 20) * w + 640) * 4 + 4];
        for y in pill_top..pill_bot {
            let row0 = (y as usize * w + 500) * 4;
            let row1 = (y as usize * w + 1060) * 4;
            assert_eq!(
                &frame1_bytes[row0..row1],
                &frame2_bytes[row0..row1],
                "bottom empty-map hint pill row {y} must be untouched by player glide"
            );
            for x in 600..960 {
                let off = (y as usize * w + x) * 4;
                if &frame1_bytes[off..off + 4] != bg_sample {
                    pill_changed_from_bg += 1;
                }
            }
        }
        assert!(
            pill_changed_from_bg > 500,
            "bottom empty-map hint pill must render visibly (got {pill_changed_from_bg} px)"
        );

        // No naked clipped center-screen text should be rendered outside the player arrow (x > 900):
        // compare bit-for-bit against an identical render with 1 off-screen pin so background
        // grid/gradient/watermark pixels cancel out cleanly.
        let mut snap_with_offscreen = snap.clone();
        snap_with_offscreen.pins = Arc::new(vec![RadarPin {
            id: "offscreen-1".to_owned(),
            lat: 99_999.0,
            lng: 99_999.0,
            label_id: 17,
            icon_url: None,
            floor_id: None,
            marked: false,
            is_underground: false,
            icon_sign: 0,
            z_level: 0,
            category: String::new(),
        }]);
        let mut base_cache = WorldMapAssetsCache::new();
        let base_out = render_world_map(
            &snap_with_offscreen,
            &ui,
            1280.0,
            720.0,
            1.0,
            None,
            &bank,
            &mut base_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("offscreen pin baseline");
        let base_bytes = base_out.pixmap.data();
        let mut center_stray_px = 0usize;
        for y in 346usize..376usize {
            for x in 900usize..1040usize {
                let off = (y * w + x) * 4;
                if frame1_bytes[off..off + 4] != base_bytes[off..off + 4] {
                    center_stray_px += 1;
                }
            }
        }
        assert_eq!(
            center_stray_px, 0,
            "center-screen area outside player arrow must not have clipped empty_map text"
        );
    }

    #[test]
    fn world_map_f4_f5_f7_f8_f12_f13_f14_render_invariants() {
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            4,
            1024 * 1024,
            16,
            1024 * 1024,
            1,
            1024 * 1024,
        ));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        // F4 + F5 + F12: foreign synthetic category (`label_id == 0`) with `catalog_available == false`
        // must render in sidebar without DownloadCatalog, never spawn dead Focus Star on outer rail,
        // and size SyncFiltersFromWeb dynamically within [58, 92].
        let mut snap = sample_snapshot("en", false);
        snap.catalog_available = false;
        snap.pin_source_mode = "browser_live".to_owned();
        snap.active_web_provider = "appsample".to_owned();
        snap.web_filter_overridden = true;
        snap.groups = vec![PinCategoryGroup {
            group_id: 901,
            name: "Foreign".to_owned(),
            items: vec![PinCategoryItem {
                label_id: 0,
                name: "Foreign Chest".to_owned(),
                alt_name: String::new(),
                total_count: 10,
                collected_count: 2,
                selected: true,
            }],
        }];
        let mut ui = WorldMapUiState {
            empty_guide_dismissed: true,
            follow_player: false,
            ..Default::default()
        };
        ui.camera.center_wx = -5075.0;
        ui.camera.center_wy = -7185.0;
        let out_foreign = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("foreign categories render");
        assert!(
            wm_cache.active_rail_layer.is_none(),
            "F4: label_id==0 category must not activate outer active categories rail"
        );
        assert!(
            !out_foreign
                .hits
                .iter()
                .any(|h| matches!(h.target, WorldMapHitTarget::ToggleFocusLabel(0))),
            "F4: label_id==0 must not emit dead ToggleFocusLabel(0) hit"
        );
        assert!(
            !out_foreign
                .hits
                .iter()
                .any(|h| matches!(h.target, WorldMapHitTarget::DownloadCatalog)),
            "F5: non-empty foreign groups must render instead of DownloadCatalog empty state"
        );
        assert!(
            out_foreign
                .hits
                .iter()
                .any(|h| matches!(h.target, WorldMapHitTarget::JumpToGroup(901))),
            "F5: foreign group jump rail item must render"
        );
        let sync_hit = out_foreign
            .hits
            .iter()
            .find(|h| matches!(h.target, WorldMapHitTarget::SyncFiltersFromWeb))
            .expect("F12: SyncFiltersFromWeb button must render when overridden");
        assert!(
            (58.0..=92.0).contains(&sync_hit.rect.w),
            "F12: dynamic SyncFiltersFromWeb width out of bounds: {}",
            sync_hit.rect.w
        );
        wm_cache.main_pixmap = Some(out_foreign.pixmap);

        // F7: mutating middle pin `marked` state must invalidate `static_scene_layer1_key`.
        snap.show_marked = true;
        snap.snapshot_rev = 10;
        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 2,
            pos: Some((-5075.0, -7185.0)),
            body_deg: Some(0.0),
            cam_deg: Some(0.0),
            is_underground: false,
            floor_id: None,
            floor_short: String::new(),
        });
        let out_f7_a = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f7 baseline");
        let k1 = wm_cache
            .static_scene_layer1_key
            .expect("layer1 key must be populated");
        wm_cache.main_pixmap = Some(out_f7_a.pixmap);

        let mut mod_pins = (*snap.pins).clone();
        assert!(mod_pins.len() >= 3);
        mod_pins[1].marked = !mod_pins[1].marked;
        snap.pins = Arc::new(mod_pins);
        snap.snapshot_rev = 11;
        let out_f7_b = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f7 middle pin change");
        assert_ne!(
            wm_cache.static_scene_layer1_key,
            Some(k1),
            "F7: changing middle pin marked state must change static_scene_layer1_key"
        );
        wm_cache.main_pixmap = Some(out_f7_b.pixmap);

        // F8 + F13: same-floor move takes dirty-rect fast path, floor transition without PNG
        // and tooltip-drawing hovered controls must bypass dirty-rect fast path.
        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 2,
            pos: Some((-5070.0, -7185.0)),
            body_deg: Some(15.0),
            cam_deg: Some(15.0),
            is_underground: false,
            floor_id: None,
            floor_short: String::new(),
        });
        let out_fast = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("same-floor dirty-rect fast path");
        assert!(out_fast.dirty_rect_px.is_some());
        wm_cache.main_pixmap = Some(out_fast.pixmap);

        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 2,
            pos: Some((-5070.0, -7185.0)),
            body_deg: Some(15.0),
            cam_deg: Some(15.0),
            is_underground: true,
            floor_id: Some(42),
            floor_short: "B1".to_owned(),
        });
        let out_f8_a = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f8 surface -> ug");
        assert!(
            out_f8_a.dirty_rect_px.is_none(),
            "F8: surface->underground transition must full-repaint pin floor state"
        );
        wm_cache.main_pixmap = Some(out_f8_a.pixmap);

        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 2,
            pos: Some((-5070.0, -7185.0)),
            body_deg: Some(15.0),
            cam_deg: Some(15.0),
            is_underground: true,
            floor_id: Some(43),
            floor_short: "B2".to_owned(),
        });
        let out_f8_b = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f8 floor 42 -> 43 without overlay PNG");
        assert!(
            out_f8_b.dirty_rect_px.is_none(),
            "F8: floor-to-floor transition without overlay PNG must full-repaint"
        );
        wm_cache.main_pixmap = Some(out_f8_b.pixmap);

        // F13: keeping a tooltip-drawing control hovered while the player moves must NOT
        // save/reuse the static dirty-rect shortcut (which would skip redrawing the tooltip).
        ui.hovered_target = Some(WorldMapHitTarget::ZoomIn);
        let out_f13_a = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f13 hover frame 1");
        assert!(
            wm_cache.static_scene_key.is_none(),
            "F13: tooltip-drawing hovered control must not arm static_scene_key"
        );
        wm_cache.main_pixmap = Some(out_f13_a.pixmap);

        ui.live_pose_override = Some(layout::LivePlayerPose {
            map_id: 2,
            pos: Some((-5065.0, -7185.0)),
            body_deg: Some(20.0),
            cam_deg: Some(20.0),
            is_underground: true,
            floor_id: Some(43),
            floor_short: "B2".to_owned(),
        });
        let out_f13_b = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f13 hover frame 2");
        assert!(
            out_f13_b.dirty_rect_px.is_none(),
            "F13: moving player while hovering tooltip control must bypass dirty-rect shortcut"
        );
        wm_cache.main_pixmap = Some(out_f13_b.pixmap);

        // F14: fast_interactive with >800 visible pins flags `vis_pins_skipped`.
        let dense_pins: Vec<RadarPin> = (0..900)
            .map(|i| RadarPin {
                id: format!("dense_{i}"),
                lat: -7185.0 + (i % 30) as f64 * 4.0,
                lng: -5075.0 + (i / 30) as f64 * 4.0,
                label_id: 5,
                icon_url: None,
                floor_id: None,
                marked: false,
                is_underground: false,
                icon_sign: 0,
                z_level: 0,
                category: "Anemoculus".to_owned(),
            })
            .collect();
        snap.pins = Arc::new(dense_pins);
        ui.hovered_target = None;
        ui.fast_interactive = true;
        let out_f14 = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("f14 dense fast interactive");
        assert!(out_f14.vis_pins_skipped);
        assert!(out_f14.visible_pins_screen.is_empty());
    }

    #[test]
    fn world_map_renders_video_follow_streamer_beacon_and_updates_pixels() {
        let mut snap = sample_snapshot("vi", false);
        let ui = WorldMapUiState {
            camera: ViewportCamera {
                center_wx: -5050.0,
                center_wy: -7165.0,
                zoom: -0.5,
                width: DEFAULT_WM_W as u32,
                height: DEFAULT_WM_H as u32,
                dpi_scale: 1.0,
            },
            ..Default::default()
        };
        let bank = Mutex::new(DecodedAssetBank::with_limits(
            4,
            1024 * 1024,
            16,
            1024 * 1024,
            1,
            1024 * 1024,
        ));
        let mut wm_cache = WorldMapAssetsCache::new();
        let mut theme = ThemeAssets::new();
        let mut fonts = HudFonts::new();

        let base = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("base wm")
        .pixmap
        .data()
        .to_vec();

        snap.streamer = Some(crate::radar_map::RadarStreamerMarker {
            map_id: snap.viewed_map_id,
            world_x: -5010.0,
            world_y: -7140.0,
            heading_deg: Some(120.0),
            paused: true,
            cooldown_s: 0,
            distance_m: Some(47.0),
            is_underground: true,
            nearest_tp_label: None,
            trail: Vec::new(),
        });
        let with_st = render_world_map(
            &snap,
            &ui,
            DEFAULT_WM_W,
            DEFAULT_WM_H,
            1.0,
            None,
            &bank,
            &mut wm_cache,
            &mut theme,
            &mut fonts,
            None,
        )
        .expect("streamer wm")
        .pixmap
        .data()
        .to_vec();
        assert_ne!(base, with_st, "streamer beacon + tether + pill must draw visible pixels on World Map");
    }
}
