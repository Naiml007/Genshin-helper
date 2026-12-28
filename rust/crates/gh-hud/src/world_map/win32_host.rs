//! Win32 event-driven host for the unified HoYoLAB-style pure-Rust Native World Map
//! (`GetMessageW`, software GDI `SetDIBitsToDevice` = 0 VRAM, `DWMWA_USE_IMMERSIVE_DARK_MODE`,
//! Per-Monitor DPI, native IME composition for VI/JA/ZH/RU, hotkey recording, volume slider
//! drag, panel-aware mouse wheel routing, background tile/icon/UG decode thread, full
//! zero-overhead teardown on close, and virtual-desktop bypass for headless testing).

use super::layout::{
    DEFAULT_WM_H, DEFAULT_WM_W, InputField, MAX_WM_PHYS_H, MAX_WM_PHYS_W, MIN_WM_H, MIN_WM_W,
    RightDrawerMode, WM_ZOOM_STEP, WorldMapAction, WorldMapHitRegion, WorldMapHitTarget,
    WorldMapSnapshot, WorldMapUiState, hit_test_pin, hit_test_world_map,
};
use super::render::{MissingAssetCallbacks, WorldMapAssetsCache, render_world_map};
use super::{WorldMapActionCallback, WorldMapPerf};
use crate::fonts::HudFonts;
use crate::map_viewport::{
    DecodedAssetBank, ICON_MISS_RETRY_AFTER, IconKey, MarkerUiKind, decode_circular_category_icon,
    decode_image_bytes_to_pixmap,
};
use crate::radar_map::RadarAssetSource;
use crate::ui_theme::{ThemeAssets, rgba_to_bgra_premul};
use gh_win32::virtual_desktop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, InvalidateRect,
    PAINTSTRUCT, ScreenToClient, SetDIBitsToDevice,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING,
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_MENU,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CW_USEDEFAULT, CreateIconFromResourceEx, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON, IDC_ARROW, LR_DEFAULTCOLOR,
    LoadCursorW, MINMAXINFO, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN,
    SM_CYSCREEN, SW_SHOW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    UnregisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

const WM_APP_WM_REFRESH: u32 = WM_APP + 51;
const WM_APP_WM_CLOSE: u32 = WM_APP + 52;
const WM_APP_WM_ASSET_READY: u32 = WM_APP + 53;

const VIRTUAL_WM_HWND: isize = 0x7FFF_FFE2;
const VIRTUAL_WM_NAME: &str = "GenshinHelperWorldMap_1";
const APP_ICON_BYTES: &[u8] = include_bytes!("../../../../../assets/icons/app.ico");

const WM_TILE_CAP: usize = 96;
const WM_TILE_BYTES: usize = 64 * 1024 * 1024;
const WM_ICON_CAP: usize = 512;
const WM_ICON_BYTES: usize = 16 * 1024 * 1024;
const WM_UG_CAP: usize = 4;
const WM_UG_BYTES: usize = 32 * 1024 * 1024;

static WM_SEQ: AtomicU64 = AtomicU64::new(1);

enum WmDecodeReq {
    Tile(i32, i32, i32, i32),
    Icon(IconKey, u64),
    UiSprite(MarkerUiKind, u64),
    Ug(i32, i32, i32),
    Shutdown,
}

struct SharedWmState {
    snapshot: Mutex<WorldMapSnapshot>,
    ui: Mutex<WorldMapUiState>,
    hits: Mutex<Vec<WorldMapHitRegion>>,
    last_png: Mutex<Option<Vec<u8>>>,
    bank: Arc<Mutex<DecodedAssetBank>>,
    assets: Arc<dyn RadarAssetSource>,
    on_action: Mutex<Option<WorldMapActionCallback>>,
    open: AtomicBool,
    hwnd: AtomicU64,
    closed_flag: AtomicBool,
    logical_size: Mutex<(f32, f32)>,
    dpi_scale: Mutex<f32>,
    last_player_push: Mutex<Option<Instant>>,
}

impl SharedWmState {
    fn new(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
    ) -> Self {
        let mut ui = WorldMapUiState::default();
        ui.sync_to_player(&snapshot, true);
        Self {
            snapshot: Mutex::new(snapshot),
            ui: Mutex::new(ui),
            hits: Mutex::new(Vec::new()),
            last_png: Mutex::new(None),
            bank: Arc::new(Mutex::new(DecodedAssetBank::with_limits(
                WM_TILE_CAP,
                WM_TILE_BYTES,
                WM_ICON_CAP,
                WM_ICON_BYTES,
                WM_UG_CAP,
                WM_UG_BYTES,
            ))),
            assets,
            on_action: Mutex::new(on_action),
            open: AtomicBool::new(false),
            hwnd: AtomicU64::new(0),
            closed_flag: AtomicBool::new(false),
            logical_size: Mutex::new((DEFAULT_WM_W, DEFAULT_WM_H)),
            dpi_scale: Mutex::new(1.0),
            last_player_push: Mutex::new(None),
        }
    }

    fn emit(&self, action: WorldMapAction) {
        let cb = self
            .on_action
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(f) = cb {
            f(action);
        }
    }

    /// Writes back ONLY computed render metadata so concurrent state mutations
    /// (e.g. `follow_player`, `selected_pin_id`, `right_drawer`, `search_query`)
    /// are never clobbered by a stale cloned `WorldMapUiState`.
    fn apply_computed_layout(
        &self,
        paint_ms: f32,
        sidebar_max_scroll_y: f32,
        drawer_max_scroll_y: f32,
        slider_track_logical: Option<(f32, f32)>,
        ime_anchor_logical: (f32, f32),
    ) {
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.last_paint_ms = paint_ms;
        ui.sidebar_max_scroll_y = sidebar_max_scroll_y;
        ui.sidebar_scroll_y = ui.sidebar_scroll_y.clamp(0.0, sidebar_max_scroll_y.max(0.0));
        ui.drawer_max_scroll_y = drawer_max_scroll_y;
        ui.drawer_scroll_y = ui.drawer_scroll_y.clamp(0.0, drawer_max_scroll_y.max(0.0));
        ui.slider_track_logical = slider_track_logical;
        ui.ime_anchor_logical = ime_anchor_logical;
    }
}

struct VirtualWmCtx {
    fonts: HudFonts,
    theme: ThemeAssets,
    wm_cache: WorldMapAssetsCache,
}

pub(super) struct RunningWindow {
    shared: Arc<SharedWmState>,
    ui_thread: Mutex<Option<JoinHandle<()>>>,
    decode_tx: Mutex<Option<mpsc::SyncSender<WmDecodeReq>>>,
    decode_thread: Mutex<Option<JoinHandle<()>>>,
    virtual_only: bool,
    virtual_ctx: Mutex<Option<VirtualWmCtx>>,
}

impl RunningWindow {
    pub fn open(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) -> Self {
        let shared = Arc::new(SharedWmState::new(snapshot, Arc::clone(&assets), on_action));
        {
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.open_count = p.open_count.saturating_add(1);
        }
        shared.open.store(true, Ordering::Release);

        if virtual_desktop::active().is_some() {
            let mut vctx = VirtualWmCtx {
                fonts: HudFonts::new(),
                theme: ThemeAssets::new(),
                wm_cache: WorldMapAssetsCache::new(),
            };
            render_to_virtual_surface(&shared, &mut vctx, perf_slot);
            return Self {
                shared,
                ui_thread: Mutex::new(None),
                decode_tx: Mutex::new(None),
                decode_thread: Mutex::new(None),
                virtual_only: true,
                virtual_ctx: Mutex::new(Some(vctx)),
            };
        }

        let (decode_tx, decode_rx) = mpsc::sync_channel::<WmDecodeReq>(128);
        let shared_dec = Arc::clone(&shared);
        let dec_thread = std::thread::Builder::new()
            .name("gh-world-map-dec".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                run_decoder_loop(shared_dec, decode_rx);
            })
            .ok();

        let shared_ui = Arc::clone(&shared);
        let perf_ui = Arc::clone(perf_slot);
        let tx_ui = decode_tx.clone();
        let ui_thread = std::thread::Builder::new()
            .name("gh-world-map".to_owned())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| run_win32_loop(shared_ui, perf_ui, tx_ui)));
            })
            .ok();

        Self {
            shared,
            ui_thread: Mutex::new(ui_thread),
            decode_tx: Mutex::new(Some(decode_tx)),
            decode_thread: Mutex::new(dec_thread),
            virtual_only: false,
            virtual_ctx: Mutex::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }

    pub fn update_snapshot(
        &self,
        snapshot: WorldMapSnapshot,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        if !self.is_open() {
            return;
        }
        let map_changed = {
            let mut s = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let changed = s.viewed_map_id != snapshot.viewed_map_id;
            *s = snapshot;
            changed
        };
        if map_changed {
            self.shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_map_assets();
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let s = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let follow = ui.follow_player;
            ui.sync_to_player(&s, follow);
        }
        self.request_repaint(perf_slot);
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
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        if !self.is_open() {
            return;
        }
        {
            let mut lp = self.shared.last_player_push.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = *lp
                && prev.elapsed() < Duration::from_millis(66)
            {
                return;
            }
            *lp = Some(Instant::now());
        }
        {
            let mut s = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            s.player_map_id = map_id;
            s.player_pos = Some((wx, wy));
            s.player_body_deg = body_deg;
            s.player_cam_deg = cam_deg;
            s.player_is_underground = is_ug;
            s.player_floor_id = floor_id;
            s.player_floor_short = floor_short;
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.sync_to_player(&s, false);
        }
        self.request_repaint(perf_slot);
    }

    fn request_repaint(&self, perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        if !self.is_open() {
            return;
        }
        if self.virtual_only {
            let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut vctx) = *guard {
                render_to_virtual_surface(&self.shared, vctx, perf_slot);
            }
            return;
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw_hwnd as *mut _)),
                    WM_APP_WM_REFRESH,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn snapshot_png_bytes(&self) -> Option<Vec<u8>> {
        self.shared
            .last_png
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn hits_snapshot(&self) -> Vec<WorldMapHitRegion> {
        self.shared
            .hits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn ui_state_json(&self, perf_slot: &Arc<Mutex<WorldMapPerf>>) -> serde_json::Value {
        let ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let perf = perf_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let right_drawer = match &ui.right_drawer {
            RightDrawerMode::None => "none",
            RightDrawerMode::PinDetail(_) => "pin_detail",
            RightDrawerMode::Settings(tab) => match tab {
                super::layout::SettingsTab::Control => "settings_control",
                super::layout::SettingsTab::Hotkeys => "settings_hotkeys",
                super::layout::SettingsTab::RoutesDiag => "settings_routes_diag",
            },
        };
        serde_json::json!({
            "open": self.is_open(),
            "viewed_map_id": snap.viewed_map_id,
            "center_wx": ui.camera.center_wx,
            "center_wy": ui.camera.center_wy,
            "zoom": ui.camera.zoom,
            "follow_player": ui.follow_player,
            "view_underground": ui.view_underground,
            "selected_floor_id": ui.selected_floor_id,
            "sidebar_collapsed": ui.sidebar_collapsed,
            "right_drawer": right_drawer,
            "selected_pin_id": ui.selected_pin_id,
            "search_query": ui.search_query,
            "perf": perf,
        })
    }

    pub fn virtual_click(
        &self,
        lx: f32,
        ly: f32,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) -> bool {
        let hit = {
            let hits = self.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
            hit_test_world_map(&hits, lx, ly)
        };
        let Some(target) = hit else {
            return false;
        };
        let action = {
            let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let is_slider = matches!(target, WorldMapHitTarget::VolumeSlider);
            let act = ui.apply_hit(target, &snap);
            if is_slider
                && let Some((sx, sw)) = ui.slider_track_logical
                && sw > 1.0
            {
                let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                ui.active_slider_drag = false;
                Some(WorldMapAction::SetAudioVolume((pct * 100.0).round() as i32))
            } else {
                act
            }
        };
        if let Some(a) = action {
            self.shared.emit(a);
        }
        if self.is_open() {
            self.request_repaint(perf_slot);
        }
        true
    }

    pub fn virtual_type(&self, text: &str, perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.append_text(text);
        }
        self.request_repaint(perf_slot);
    }

    pub fn virtual_scroll(
        &self,
        lx: f32,
        ly: f32,
        delta_y: f32,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        let (lw, lh) = *self.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            if ui.sidebar_rect(lh).is_some_and(|r| r.contains(lx, ly)) {
                ui.scroll_sidebar_by(delta_y);
            } else if ui.drawer_rect(lw, lh).is_some_and(|r| r.contains(lx, ly)) {
                ui.scroll_drawer_by(delta_y);
            } else {
                let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
                let step = if delta_y < 0.0 {
                    WM_ZOOM_STEP
                } else {
                    -WM_ZOOM_STEP
                };
                ui.zoom_at(lw, lh, dpi, lx, ly, step);
            }
        }
        self.request_repaint(perf_slot);
    }

    pub fn virtual_drag(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.dragging = true;
            ui.drag_moved = false;
            ui.drag_origin_px = (x0, y0);
            ui.drag_origin_world = (ui.camera.center_wx, ui.camera.center_wy);
            ui.apply_drag(x1, y1, dpi);
            ui.dragging = false;
            ui.drag_moved = false;
        }
        self.request_repaint(perf_slot);
    }

    pub fn virtual_zoom(
        &self,
        lx: f32,
        ly: f32,
        delta: f64,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        let (lw, lh) = *self.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
        let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.zoom_at(lw, lh, dpi, lx, ly, delta);
        }
        self.request_repaint(perf_slot);
    }

    pub fn virtual_key(&self, key: &str, perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        let action = {
            let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            match key.to_ascii_lowercase().as_str() {
                "+" | "=" => ui.apply_hit(WorldMapHitTarget::ZoomIn, &snap),
                "-" => ui.apply_hit(WorldMapHitTarget::ZoomOut, &snap),
                " " | "space" | "c" => ui.apply_hit(WorldMapHitTarget::CenterPlayer, &snap),
                "f" => ui.apply_hit(WorldMapHitTarget::ToggleFollow, &snap),
                "m" => ui.selected_pin_id.clone().map(|pid| WorldMapAction::TogglePinMark {
                    map_id: snap.viewed_map_id,
                    pin_id: pid,
                }),
                "l" => ui.selected_pin_id.clone().map(|pid| WorldMapAction::TogglePinLock {
                    map_id: snap.viewed_map_id,
                    pin_id: pid,
                }),
                "esc" | "escape" => {
                    if ui.recording_hotkey.take().is_some() {
                        None
                    } else if ui.focused_input.take().is_some() {
                        ui.ime_composition.clear();
                        None
                    } else if !matches!(ui.right_drawer, RightDrawerMode::None) {
                        ui.apply_hit(WorldMapHitTarget::DrawerClose, &snap)
                    } else {
                        Some(WorldMapAction::Closed)
                    }
                }
                _ => None,
            }
        };
        if let Some(a) = action {
            self.shared.emit(a);
        }
        if self.is_open() {
            self.request_repaint(perf_slot);
        }
    }

    pub fn close(&self, perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        self.shared.closed_flag.store(true, Ordering::Release);
        self.shared.open.store(false, Ordering::Release);
        if let Some(tx) = self.decode_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.try_send(WmDecodeReq::Shutdown);
        }
        if self.virtual_only {
            // Clear virtual_ctx FIRST so no in-flight repaint can re-present after on_destroy.
            *self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if let Some(desk) = virtual_desktop::active() {
                desk.on_destroy(VIRTUAL_WM_HWND);
            }
        } else {
            let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
            if raw_hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw_hwnd as *mut _)),
                        WM_APP_WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            if let Some(join) = self.ui_thread.lock().unwrap_or_else(|e| e.into_inner()).take()
                && join.thread().id() != std::thread::current().id()
            {
                let _ = join.join();
            }
        }
        if let Some(dec) = self.decode_thread.lock().unwrap_or_else(|e| e.into_inner()).take()
            && dec.thread().id() != std::thread::current().id()
        {
            let _ = dec.join();
        }
        self.shared.bank.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
        let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
        p.window_open = false;
        p.surface_bytes = 0;
        p.cache_bytes = 0;
    }
}

fn render_to_virtual_surface(
    shared: &SharedWmState,
    vctx: &mut VirtualWmCtx,
    perf_slot: &Arc<Mutex<WorldMapPerf>>,
) {
    if !shared.open.load(Ordering::Acquire) {
        return;
    }
    let snap = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ui = shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (lw, lh) = *shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
    let dpi = *shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());

    let mut on_tile = |tz: i32, tx: i32, ty: i32| {
        if let Some(bytes) = shared.assets.get_color_tile_bytes(snap.viewed_map_id, tz, tx, ty)
            && let Some(pm) = decode_image_bytes_to_pixmap(&bytes)
        {
            shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tiles
                .insert((snap.viewed_map_id, tz, tx, ty), pm);
        }
    };
    let mut on_icon = |key: IconKey| {
        let raw = match &key {
            IconKey::Label(mid, lid) => shared.assets.get_icon_bytes_or_request(*mid, *lid),
            IconKey::Url(url) => shared.assets.get_icon_url_bytes_or_request(url),
        };
        if let Some(bytes) = raw
            && let Some(pm) = decode_circular_category_icon(&bytes)
        {
            shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .icons
                .insert(key, pm);
        }
    };
    let mut on_ui = |kind: MarkerUiKind| {
        if let Some(bytes) = shared.assets.get_marker_ui_asset_or_request(kind.key())
            && let Some(pm) = decode_image_bytes_to_pixmap(&bytes)
        {
            shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ui_sprites
                .insert(kind, pm);
        }
    };
    let mut on_ug = |mid: i32, gid: i32, fid: i32| {
        if let Some(bytes) = shared.assets.get_ug_overlay_bytes(mid, gid, fid)
            && let Some(pm) = decode_image_bytes_to_pixmap(&bytes)
        {
            shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ug
                .insert((mid, gid, fid), pm);
        }
    };
    let missing = MissingAssetCallbacks {
        on_missing_tile: &mut on_tile,
        on_missing_icon: &mut on_icon,
        on_missing_ui: &mut on_ui,
        on_missing_ug: &mut on_ug,
    };

    if let Ok(out) = render_world_map(
        &snap,
        &ui,
        lw,
        lh,
        dpi,
        Some(shared.assets.as_ref()),
        &shared.bank,
        &mut vctx.wm_cache,
        &mut vctx.theme,
        &mut vctx.fonts,
        Some(missing),
    ) {
        if !shared.open.load(Ordering::Acquire) {
            return;
        }
        shared.apply_computed_layout(
            out.paint_ms,
            out.sidebar_max_scroll_y,
            out.drawer_max_scroll_y,
            out.slider_track_logical,
            out.ime_anchor_logical,
        );
        *shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;
        let png = out.pixmap.encode_png().ok();
        let bgra = rgba_to_bgra_premul(out.pixmap.data());
        let cache_bytes = shared
            .bank
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .approx_cache_bytes()
            .saturating_add(vctx.wm_cache.approx_bytes());
        let surface_bytes = bgra.len().saturating_add(vctx.theme.approx_bytes());
        if !shared.open.load(Ordering::Acquire) {
            return;
        }
        *shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = png;
        {
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.paint_count = p.paint_count.saturating_add(1);
            p.last_paint_ms = out.paint_ms;
            p.record_paint_sample(out.paint_ms);
            p.surface_bytes = surface_bytes;
            p.cache_bytes = cache_bytes;
        }
        if let Some(desk) = virtual_desktop::active() {
            desk.on_present(
                VIRTUAL_WM_HWND,
                VIRTUAL_WM_NAME,
                Some((40, 30)),
                (out.pixmap.width() as i32, out.pixmap.height() as i32),
                255,
                true,
                bgra,
            );
        }
    }
}

fn run_decoder_loop(shared: Arc<SharedWmState>, rx: mpsc::Receiver<WmDecodeReq>) {
    while let Ok(req) = rx.recv() {
        if shared.closed_flag.load(Ordering::Acquire) {
            break;
        }
        let mut ready = false;
        match req {
            WmDecodeReq::Shutdown => break,
            WmDecodeReq::Tile(mid, z, tx, ty) => {
                let decoded = shared
                    .assets
                    .get_color_tile_bytes(mid, z, tx, ty)
                    .and_then(|b| decode_image_bytes_to_pixmap(&b));
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                bank.pending_tiles.remove(&(mid, z, tx, ty));
                if let Some(pm) = decoded {
                    bank.tiles.insert((mid, z, tx, ty), pm);
                    ready = true;
                }
            }
            WmDecodeReq::Icon(key, icon_gen) => {
                let raw = match &key {
                    IconKey::Label(mid, lid) => shared.assets.get_icon_bytes_or_request(*mid, *lid),
                    IconKey::Url(url) => shared.assets.get_icon_url_bytes_or_request(url),
                };
                let decoded = raw.and_then(|b| decode_circular_category_icon(&b));
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                bank.pending_icons.remove(&key);
                if let Some(pm) = decoded {
                    bank.icon_miss_gen.remove(&key);
                    bank.icons.insert(key, pm);
                    ready = true;
                } else {
                    bank.icon_miss_gen.insert(key, (icon_gen, Instant::now()));
                }
            }
            WmDecodeReq::UiSprite(kind, icon_gen) => {
                let decoded = shared
                    .assets
                    .get_marker_ui_asset_or_request(kind.key())
                    .and_then(|b| decode_image_bytes_to_pixmap(&b));
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                bank.pending_ui.remove(&kind);
                if let Some(pm) = decoded {
                    bank.ui_miss_gen.remove(&kind);
                    bank.ui_sprites.insert(kind, pm);
                    ready = true;
                } else {
                    bank.ui_miss_gen.insert(kind, icon_gen);
                }
            }
            WmDecodeReq::Ug(mid, gid, fid) => {
                let decoded = shared
                    .assets
                    .get_ug_overlay_bytes(mid, gid, fid)
                    .and_then(|b| decode_image_bytes_to_pixmap(&b));
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                bank.pending_ug.remove(&(mid, gid, fid));
                if let Some(pm) = decoded {
                    bank.ug.insert((mid, gid, fid), pm);
                    ready = true;
                }
            }
        }
        if ready {
            let hwnd = shared.hwnd.load(Ordering::Acquire) as isize;
            if hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd as *mut _)),
                        WM_APP_WM_ASSET_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }
}

struct Win32WmCtx {
    shared: Arc<SharedWmState>,
    perf_slot: Arc<Mutex<WorldMapPerf>>,
    decode_tx: mpsc::SyncSender<WmDecodeReq>,
    fonts: HudFonts,
    theme: ThemeAssets,
    wm_cache: WorldMapAssetsCache,
    bgra: Vec<u8>,
    buf_w: u32,
    buf_h: u32,
    logical_w: f32,
    logical_h: f32,
    dpi_scale: f32,
    icon: Option<HICON>,
}

impl Win32WmCtx {
    fn repaint(&mut self) {
        if !self.shared.open.load(Ordering::Acquire) {
            return;
        }
        let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let icon_gen = self.shared.assets.icon_generation();
        let tx = &self.decode_tx;
        let bank_ref = &self.shared.bank;
        let mut on_tile = |tz: i32, tx_i: i32, ty_i: i32| {
            let k = (snap.viewed_map_id, tz, tx_i, ty_i);
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            if !b.tiles.contains(&k)
                && b.pending_tiles.insert(k)
                && tx.try_send(WmDecodeReq::Tile(k.0, k.1, k.2, k.3)).is_err()
            {
                b.pending_tiles.remove(&k);
            }
        };
        let mut on_icon = |key: IconKey| {
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            let recent_miss = b
                .icon_miss_gen
                .get(&key)
                .is_some_and(|&(g, at)| g == icon_gen && at.elapsed() < ICON_MISS_RETRY_AFTER);
            if !recent_miss
                && !b.icons.contains(&key)
                && b.pending_icons.insert(key.clone())
                && tx.try_send(WmDecodeReq::Icon(key.clone(), icon_gen)).is_err()
            {
                b.pending_icons.remove(&key);
            }
        };
        let mut on_ui = |kind: MarkerUiKind| {
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            if !b.ui_sprites.contains_key(&kind)
                && b.ui_miss_gen.get(&kind).copied() != Some(icon_gen)
                && b.pending_ui.insert(kind)
                && tx.try_send(WmDecodeReq::UiSprite(kind, icon_gen)).is_err()
            {
                b.pending_ui.remove(&kind);
            }
        };
        let mut on_ug = |mid: i32, gid: i32, fid: i32| {
            let k = (mid, gid, fid);
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            if !b.ug.contains(&k)
                && b.pending_ug.insert(k)
                && tx.try_send(WmDecodeReq::Ug(mid, gid, fid)).is_err()
            {
                b.pending_ug.remove(&k);
            }
        };
        let missing = MissingAssetCallbacks {
            on_missing_tile: &mut on_tile,
            on_missing_icon: &mut on_icon,
            on_missing_ui: &mut on_ui,
            on_missing_ug: &mut on_ug,
        };

        if let Ok(out) = render_world_map(
            &snap,
            &ui,
            self.logical_w,
            self.logical_h,
            self.dpi_scale,
            Some(self.shared.assets.as_ref()),
            &self.shared.bank,
            &mut self.wm_cache,
            &mut self.theme,
            &mut self.fonts,
            Some(missing),
        ) {
            self.shared.apply_computed_layout(
                out.paint_ms,
                out.sidebar_max_scroll_y,
                out.drawer_max_scroll_y,
                out.slider_track_logical,
                out.ime_anchor_logical,
            );
            *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;
            self.buf_w = out.pixmap.width();
            self.buf_h = out.pixmap.height();
            self.bgra = rgba_to_bgra_premul(out.pixmap.data());
            *self.shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) =
                out.pixmap.encode_png().ok();
            let cache_bytes = self
                .shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .approx_cache_bytes()
                .saturating_add(self.wm_cache.approx_bytes());
            let mut p = self.perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.paint_count = p.paint_count.saturating_add(1);
            p.last_paint_ms = out.paint_ms;
            p.record_paint_sample(out.paint_ms);
            p.surface_bytes = self.bgra.len().saturating_add(self.theme.approx_bytes());
            p.cache_bytes = cache_bytes;
        }
    }

    fn invalidate(&self, hwnd: HWND) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn update_ime_pos(&self, hwnd: HWND) {
        let (ax, ay) = self
            .shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ime_anchor_logical;
        unsafe {
            let himc = ImmGetContext(hwnd);
            if !himc.is_invalid() {
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT {
                        x: (ax * self.dpi_scale).round() as i32,
                        y: (ay * self.dpi_scale).round() as i32,
                    },
                    rcArea: RECT::default(),
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(hwnd, himc);
            }
        }
    }
}

fn read_ime_string(hwnd: HWND, which: u32) -> Option<String> {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return None;
        }
        let byte_len =
            ImmGetCompositionStringW(himc, IME_COMPOSITION_STRING(which), None, 0);
        let res = if byte_len > 0 && byte_len <= 512 {
            let mut buf = vec![0u16; (byte_len as usize) / 2];
            let got = ImmGetCompositionStringW(
                himc,
                IME_COMPOSITION_STRING(which),
                Some(buf.as_mut_ptr() as *mut _),
                byte_len as u32,
            );
            if got > 0 {
                buf.truncate((got as usize) / 2);
                Some(String::from_utf16_lossy(&buf))
            } else {
                None
            }
        } else {
            None
        };
        let _ = ImmReleaseContext(hwnd, himc);
        res
    }
}

fn format_recorded_hotkey(vk: u32) -> Option<String> {
    if matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
        return None;
    }
    let (ctrl, alt, shift) = unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
        )
    };
    let mut parts: Vec<String> = Vec::new();
    if ctrl {
        parts.push("ctrl".to_owned());
    }
    if alt {
        parts.push("alt".to_owned());
    }
    if shift {
        parts.push("shift".to_owned());
    }
    let key = match vk {
        0x70..=0x87 => format!("f{}", vk - 0x6F),
        0x41..=0x5A => ((vk as u8 as char).to_ascii_lowercase()).to_string(),
        0x30..=0x39 => (vk as u8 as char).to_string(),
        0xC0 => "`".to_owned(),
        0x20 => "space".to_owned(),
        _ => return None,
    };
    parts.push(key);
    Some(parts.join("+"))
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    let x = (lp.0 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wm_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win32WmCtx;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx = unsafe { &mut *ptr };
    match msg {
        WM_APP_WM_REFRESH | WM_APP_WM_ASSET_READY => {
            ctx.repaint();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_APP_WM_CLOSE | WM_CLOSE => {
            ctx.shared.open.store(false, Ordering::Release);
            ctx.shared.emit(WorldMapAction::Closed);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ctx.shared.open.store(false, Ordering::Release);
            ctx.shared.hwnd.store(0, Ordering::Release);
            ctx.wm_cache.clear();
            if let Some(icon) = ctx.icon.take() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let dpi = ctx.dpi_scale.max(1.0);
            mmi.ptMinTrackSize.x = (MIN_WM_W * dpi).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_WM_H * dpi).round() as i32;
            mmi.ptMaxTrackSize.x = MAX_WM_PHYS_W as i32;
            mmi.ptMaxTrackSize.y = MAX_WM_PHYS_H as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let mut rc = RECT::default();
            if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                let w = (rc.right - rc.left).max(1) as f32;
                let h = (rc.bottom - rc.top).max(1) as f32;
                ctx.logical_w = (w / ctx.dpi_scale).max(MIN_WM_W * 0.5);
                ctx.logical_h = (h / ctx.dpi_scale).max(MIN_WM_H * 0.5);
                *ctx.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner()) =
                    (ctx.logical_w, ctx.logical_h);
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            ctx.dpi_scale = (new_dpi / 96.0).clamp(0.75, 2.5);
            *ctx.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner()) = ctx.dpi_scale;
            ctx.repaint();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = lparam_xy(lparam);
            let lx = px as f32 / ctx.dpi_scale;
            let ly = py as f32 / ctx.dpi_scale;
            let hit = {
                let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                hit_test_world_map(&hits, lx, ly)
            };
            let is_canvas = matches!(
                hit,
                None | Some(WorldMapHitTarget::CanvasEmpty) | Some(WorldMapHitTarget::PinHit(_))
            );
            if is_canvas {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.dragging = true;
                ui.drag_moved = false;
                ui.drag_origin_px = (lx, ly);
                ui.drag_origin_world = (ui.camera.center_wx, ui.camera.center_wy);
                ui.focused_input = None;
                ui.ime_composition.clear();
                ui.recording_hotkey = None;
                ui.reset_confirms();
                unsafe {
                    let _ = SetCapture(hwnd);
                }
            } else if let Some(target) = hit {
                let action = {
                    let snap = ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    let is_slider = matches!(target, WorldMapHitTarget::VolumeSlider);
                    let act = ui.apply_hit(target, &snap);
                    if is_slider
                        && let Some((sx, sw)) = ui.slider_track_logical
                        && sw > 1.0
                    {
                        let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                        Some(WorldMapAction::SetAudioVolume((pct * 100.0).round() as i32))
                    } else {
                        act
                    }
                };
                if let Some(a) = action {
                    if matches!(a, WorldMapAction::Closed) {
                        ctx.shared.open.store(false, Ordering::Release);
                        ctx.shared.emit(a);
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                        return LRESULT(0);
                    }
                    ctx.shared.emit(a);
                }
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (px, py) = lparam_xy(lparam);
            let lx = px as f32 / ctx.dpi_scale;
            let ly = py as f32 / ctx.dpi_scale;
            let dragging_slider = ctx
                .shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active_slider_drag;
            if dragging_slider {
                let track = ctx
                    .shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .slider_track_logical;
                if let Some((sx, sw)) = track
                    && sw > 1.0
                {
                    let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                    ctx.shared
                        .emit(WorldMapAction::SetAudioVolume((pct * 100.0).round() as i32));
                }
                return LRESULT(0);
            }
            let panned = {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                if ui.dragging {
                    ui.apply_drag(lx, ly, ctx.dpi_scale)
                } else {
                    let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                    let hov = hit_test_world_map(&hits, lx, ly);
                    if hov != ui.hovered_target {
                        ui.hovered_target = hov;
                        true
                    } else {
                        false
                    }
                }
            };
            if panned {
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            let (px, py) = lparam_xy(lparam);
            let lx = px as f32 / ctx.dpi_scale;
            let ly = py as f32 / ctx.dpi_scale;
            let (was_drag, moved) = {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.active_slider_drag = false;
                let res = (ui.dragging, ui.drag_moved);
                ui.dragging = false;
                ui.drag_moved = false;
                res
            };
            if was_drag && !moved {
                let action = {
                    let snap = ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    let cam = ui.canvas_camera(ctx.logical_w, ctx.logical_h, ctx.dpi_scale);
                    let picked = hit_test_pin(
                        &snap.pins,
                        &cam,
                        lx * ctx.dpi_scale,
                        ly * ctx.dpi_scale,
                        snap.show_marked,
                        &snap.excluded_ids,
                    );
                    let tgt = picked
                        .map(WorldMapHitTarget::PinHit)
                        .unwrap_or(WorldMapHitTarget::CanvasEmpty);
                    ui.apply_hit(tgt, &snap)
                };
                if let Some(a) = action {
                    ctx.shared.emit(a);
                }
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (px, py) = lparam_xy(lparam);
            let lx = px as f32 / ctx.dpi_scale;
            let ly = py as f32 / ctx.dpi_scale;
            let over_panel = ctx
                .shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_over_panel(lx, ly, ctx.logical_w, ctx.logical_h);
            if !over_panel {
                ctx.shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .zoom_at(
                        ctx.logical_w,
                        ctx.logical_h,
                        ctx.dpi_scale,
                        lx,
                        ly,
                        WM_ZOOM_STEP,
                    );
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (sx, sy) = lparam_xy(lparam);
            let mut pt = POINT { x: sx, y: sy };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let lx = pt.x as f32 / ctx.dpi_scale;
            let ly = pt.y as f32 / ctx.dpi_scale;
            {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                if ui
                    .sidebar_rect(ctx.logical_h)
                    .is_some_and(|r| r.contains(lx, ly))
                {
                    ui.scroll_sidebar_by(-delta * 0.45);
                } else if ui
                    .drawer_rect(ctx.logical_w, ctx.logical_h)
                    .is_some_and(|r| r.contains(lx, ly))
                {
                    ui.scroll_drawer_by(-delta * 0.45);
                } else {
                    let step = if delta > 0.0 {
                        WM_ZOOM_STEP
                    } else {
                        -WM_ZOOM_STEP
                    };
                    ui.zoom_at(ctx.logical_w, ctx.logical_h, ctx.dpi_scale, lx, ly, step);
                }
            }
            ctx.repaint();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            ctx.update_ime_pos(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_IME_COMPOSITION => {
            let flags = lparam.0 as u32;
            let mut dirty = false;
            if (flags & GCS_COMPSTR.0) != 0 {
                let comp = read_ime_string(hwnd, GCS_COMPSTR.0).unwrap_or_default();
                ctx.shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ime_composition = comp;
                dirty = true;
            }
            if (flags & GCS_RESULTSTR.0) != 0
                && let Some(res) = read_ime_string(hwnd, GCS_RESULTSTR.0)
            {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.ime_composition.clear();
                ui.append_text(&res);
                dirty = true;
            }
            if dirty {
                ctx.update_ime_pos(hwnd);
                ctx.repaint();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            ctx.shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ime_composition
                .clear();
            ctx.repaint();
            ctx.invalidate(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let rec = ctx
                .shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recording_hotkey
                .clone();
            if let Some(action_key) = rec {
                if vk == VK_ESCAPE.0 as u32 {
                    ctx.shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey = None;
                } else if let Some(binding) = format_recorded_hotkey(vk) {
                    ctx.shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey = None;
                    ctx.shared.emit(WorldMapAction::SetHotkey {
                        action: action_key,
                        binding,
                    });
                }
                ctx.repaint();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
            if ctrl_down && vk == b'F' as u32 {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.sidebar_collapsed = false;
                ui.focused_input = Some(InputField::SearchPins);
                drop(ui);
                ctx.repaint();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            let has_focus = ctx
                .shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .focused_input
                .is_some();
            if has_focus {
                if vk == VK_BACK.0 as u32 {
                    ctx.shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .backspace();
                    ctx.repaint();
                    ctx.invalidate(hwnd);
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    ui.focused_input = None;
                    ui.ime_composition.clear();
                    ui.reset_confirms();
                    drop(ui);
                    ctx.repaint();
                    ctx.invalidate(hwnd);
                    return LRESULT(0);
                }
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let vk16 = vk as u16;
            let action = {
                let snap = ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                if vk16 == VK_OEM_PLUS.0 {
                    ui.apply_hit(WorldMapHitTarget::ZoomIn, &snap)
                } else if vk16 == VK_OEM_MINUS.0 {
                    ui.apply_hit(WorldMapHitTarget::ZoomOut, &snap)
                } else if vk16 == VK_SPACE.0 || vk16 == b'C' as u16 {
                    ui.apply_hit(WorldMapHitTarget::CenterPlayer, &snap)
                } else if vk16 == b'F' as u16 {
                    ui.apply_hit(WorldMapHitTarget::ToggleFollow, &snap)
                } else if vk16 == b'M' as u16 {
                    ui.selected_pin_id
                        .clone()
                        .map(|pid| WorldMapAction::TogglePinMark {
                            map_id: snap.viewed_map_id,
                            pin_id: pid,
                        })
                } else if vk16 == b'L' as u16 {
                    ui.selected_pin_id
                        .clone()
                        .map(|pid| WorldMapAction::TogglePinLock {
                            map_id: snap.viewed_map_id,
                            pin_id: pid,
                        })
                } else if vk16 == VK_ESCAPE.0 {
                    if !matches!(ui.right_drawer, RightDrawerMode::None) {
                        ui.apply_hit(WorldMapHitTarget::DrawerClose, &snap)
                    } else {
                        Some(WorldMapAction::Closed)
                    }
                } else {
                    None
                }
            };
            if let Some(a) = action {
                if matches!(a, WorldMapAction::Closed) {
                    ctx.shared.open.store(false, Ordering::Release);
                    ctx.shared.emit(a);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                ctx.shared.emit(a);
            }
            ctx.repaint();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_CHAR => {
            let code = wparam.0 as u16;
            if let Some(ch) = char::from_u32(code as u32)
                && !ch.is_control()
            {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                if ui.focused_input.is_some() {
                    let mut s = [0u8; 4];
                    ui.append_text(ch.encode_utf8(&mut s));
                    drop(ui);
                    ctx.repaint();
                    ctx.invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !ctx.bgra.is_empty() && ctx.buf_w > 0 && ctx.buf_h > 0 {
                let bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: ctx.buf_w as i32,
                        biHeight: -(ctx.buf_h as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                unsafe {
                    let _ = SetDIBitsToDevice(
                        hdc,
                        0,
                        0,
                        ctx.buf_w,
                        ctx.buf_h,
                        0,
                        0,
                        0,
                        ctx.buf_h,
                        ctx.bgra.as_ptr() as *const _,
                        &bi,
                        DIB_RGB_COLORS,
                    );
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn load_app_icon() -> Option<HICON> {
    if APP_ICON_BYTES.len() < 22 {
        return None;
    }
    let count = u16::from_le_bytes([APP_ICON_BYTES[4], APP_ICON_BYTES[5]]) as usize;
    if count == 0 {
        return None;
    }
    let off = u32::from_le_bytes(APP_ICON_BYTES[18..22].try_into().ok()?) as usize;
    let len = u32::from_le_bytes(APP_ICON_BYTES[14..18].try_into().ok()?) as usize;
    let slice = APP_ICON_BYTES.get(off..off.saturating_add(len))?;
    unsafe { CreateIconFromResourceEx(slice, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR).ok() }
}

fn run_win32_loop(
    shared: Arc<SharedWmState>,
    perf_slot: Arc<Mutex<WorldMapPerf>>,
    decode_tx: mpsc::SyncSender<WmDecodeReq>,
) {
    let seq = WM_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name: Vec<u16> = format!("GenshinHelperWorldMap_{seq}\0")
        .encode_utf16()
        .collect();
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let icon = load_app_icon();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wm_wnd_proc),
        hInstance: hinst,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hIcon: icon.unwrap_or_default(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    let mut ctx = Box::new(Win32WmCtx {
        shared: Arc::clone(&shared),
        perf_slot: Arc::clone(&perf_slot),
        decode_tx,
        fonts: HudFonts::new(),
        theme: ThemeAssets::new(),
        wm_cache: WorldMapAssetsCache::new(),
        bgra: Vec::new(),
        buf_w: 0,
        buf_h: 0,
        logical_w: DEFAULT_WM_W,
        logical_h: DEFAULT_WM_H,
        dpi_scale: 1.0,
        icon,
    });
    let style: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: DEFAULT_WM_W as i32,
        bottom: DEFAULT_WM_H as i32,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut rect, style, false, WINDOW_EX_STYLE(0));
    }
    let ww = rect.right - rect.left;
    let wh = rect.bottom - rect.top;
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = ((sw - ww) / 2).max(0);
    let y = ((sh - wh) / 2).max(0);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            w!("Genshin Helper — World Map"),
            style,
            if sw > 0 { x } else { CW_USEDEFAULT },
            if sh > 0 { y } else { CW_USEDEFAULT },
            ww,
            wh,
            None,
            None,
            Some(hinst),
            Some((&mut *ctx as *mut Win32WmCtx).cast()),
        )
    };
    let Ok(hwnd) = hwnd else {
        shared.open.store(false, Ordering::Release);
        return;
    };
    shared.hwnd.store(hwnd.0 as u64, Ordering::Release);
    let dark = 1i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let dpi = GetDpiForWindow(hwnd);
        if dpi > 0 {
            ctx.dpi_scale = (dpi as f32 / 96.0).clamp(0.75, 2.5);
            *shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner()) = ctx.dpi_scale;
        }
    }
    let _ = COLORREF(0);
    ctx.repaint();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinst));
    }
    drop(ctx);
}
