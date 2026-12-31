//! Win32 event-driven host for the unified HoYoLAB-style pure-Rust Native World Map
//! (`GetMessageW`, software GDI `SetDIBitsToDevice` = 0 VRAM, `DWMWA_USE_IMMERSIVE_DARK_MODE`,
//! Per-Monitor DPI, native IME composition for VI/JA/ZH/RU, hotkey recording, volume slider
//! drag, panel-aware mouse wheel routing, background tile/icon/UG decode thread, full
//! zero-overhead teardown on close, and virtual-desktop bypass for headless testing).

use super::layout::{
    ContextMenuState, DEFAULT_WM_H, DEFAULT_WM_W, FloorViewMode, InputField, LivePlayerPose,
    MAX_WM_PHYS_H, MAX_WM_PHYS_W, MIN_WM_H, MIN_WM_W, RightDrawerMode, RoutesDrawerTab,
    WM_ZOOM_STEP, WorldMapAction, WorldMapHitRegion, WorldMapHitTarget, WorldMapSnapshot,
    WorldMapUiState, hit_test_pin, hit_test_world_map,
};
use super::render::{MissingAssetCallbacks, WorldMapAssetsCache, render_world_map};
use super::{WorldMapActionCallback, WorldMapPerf, WorldMapSavedUi};
use crate::fonts::HudFonts;
use crate::map_viewport::{
    DecodedAssetBank, ICON_MISS_RETRY_AFTER, IconKey, MarkerUiKind, ViewportCamera,
    decode_circular_category_icon, decode_image_bytes_to_pixmap,
};
use crate::radar_map::RadarAssetSource;
use crate::ui_theme::{ThemeAssets, rgba_to_bgra_premul};
use gh_win32::virtual_desktop;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC, GetMonitorInfoW,
    HBITMAP, HDC, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, UpdateWindow, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING,
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ADD,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_SUBTRACT, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HICON,
    HTCLIENT, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL,
    IMAGE_ICON, IsIconic, IsWindow, IsZoomed, KillTimer, LR_DEFAULTCOLOR, LoadCursorW, LoadImageW,
    MINMAXINFO, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    PostMessageW, PostQuitMessage, QS_ALLINPUT, RegisterClassW, SIZE_MINIMIZED, SM_CXICON,
    SM_CXSCREEN, SM_CYICON, SM_CYSCREEN, SW_RESTORE, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UnregisterClassW, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE,
    WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ENTERSIZEMOVE,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_QUIT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER,
    WM_XBUTTONDOWN, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

const WM_MOUSELEAVE: u32 = 0x02A3;

const WM_APP_WM_REFRESH: u32 = WM_APP + 51;
const WM_APP_WM_CLOSE: u32 = WM_APP + 52;
const WM_APP_WM_ASSET_READY: u32 = WM_APP + 53;
const WM_APP_WM_BRING_TO_FRONT: u32 = WM_APP + 54;
const WM_APP_WM_CAPTURE_PNG: u32 = WM_APP + 55;
const WM_APP_WM_PLAYER_POSE: u32 = WM_APP + 56;

const WM_TELEPORT_SNAP_M: f64 = 120.0;
const WM_POS_SPRING_OMEGA: f64 = 13.5;
const WM_ROT_SMOOTH_RATE: f64 = 30.0;

const TIMER_ID_ASSET_WATCH: usize = 1;
const TIMER_ID_HQ_SETTLE: usize = 3;
const TIMER_ID_TOAST_CLEAR: usize = 5;
const ASSET_WATCH_INTERVAL_MS: u32 = 50;
const HQ_SETTLE_MS: u32 = 110;
const TOAST_CHECK_MS: u32 = 250;
const ASSET_WATCH_IDLE_TIMEOUT: Duration = Duration::from_secs(12);
const WM_DECODER_WORKERS: usize = 4;
const WM_DECODER_QUEUE_CAP: usize = 512;

const VIRTUAL_WM_HWND: isize = 0x7FFF_FFE2;
const VIRTUAL_WM_NAME: &str = "GenshinHelperWorldMap_1";

const WM_TILE_CAP: usize = 384;
const WM_TILE_BYTES: usize = 112 * 1024 * 1024;
const WM_ICON_CAP: usize = 512;
const WM_ICON_BYTES: usize = 16 * 1024 * 1024;
const WM_UG_CAP: usize = 4;
const WM_UG_BYTES: usize = 32 * 1024 * 1024;
const WM_ADAPTIVE_BG_MIN_INTERVAL_MS: f64 = 16.6;

static WM_SEQ: AtomicU64 = AtomicU64::new(1);

fn hit_test_screen_pin_or_target(
    visible_pins: &[(f32, f32, String, bool)],
    snap: &WorldMapSnapshot,
    cam: &ViewportCamera,
    lx: f32,
    ly: f32,
) -> Option<String> {
    let dpi = cam.dpi_scale.max(0.75);
    let r_logical = super::layout::PIN_HIT_RADIUS_PX;
    let r2_logical = r_logical * r_logical;
    // Prefer active route stop circles (`1, 2, 3`) and target beacon first.
    if let Some(ref tgt) = snap.target {
        let (sx, sy) = cam.world_to_px(tgt.lng, tgt.lat);
        if (sx / dpi - lx).hypot(sy / dpi - ly) <= r_logical {
            return Some(tgt.id.clone());
        }
    }
    let mut best_stop: Option<(f32, &str)> = None;
    for stop in &snap.route_active_stops {
        let (sx, sy) = cam.world_to_px(stop.lng, stop.lat);
        let dx = sx / dpi - lx;
        let dy = sy / dpi - ly;
        let d2 = dx * dx + dy * dy;
        if d2 <= 14.0 * 14.0 && best_stop.is_none_or(|b| d2 < b.0) {
            best_stop = Some((d2, stop.pin_id.as_str()));
        }
    }
    if let Some((_, pid)) = best_stop {
        return Some(pid.to_owned());
    }
    // Prefer same-floor pins over dimmed off-floor pins in O(visible) screen space.
    if !visible_pins.is_empty() {
        let mut best: Option<(bool, f32, &str)> = None;
        for (px, py, pid, same_floor) in visible_pins {
            let dx = *px - lx;
            let dy = *py - ly;
            let d2 = dx * dx + dy * dy;
            if d2 <= r2_logical {
                let rank = (!same_floor, d2, pid.as_str());
                if best.is_none_or(|b| (rank.0, rank.1) < (b.0, b.1)) {
                    best = Some(rank);
                }
            }
        }
        return best.map(|(_, _, pid)| pid.to_owned());
    }
    hit_test_pin(
        &snap.pins,
        cam,
        lx * dpi,
        ly * dpi,
        snap.show_marked,
        &snap.excluded_ids,
    )
}

fn hit_test_pin_or_target(
    snap: &WorldMapSnapshot,
    cam: &ViewportCamera,
    canvas_px_x: f32,
    canvas_px_y: f32,
) -> Option<String> {
    let dpi = cam.dpi_scale.max(0.75);
    if let Some(ref tgt) = snap.target {
        let (sx, sy) = cam.world_to_px(tgt.lng, tgt.lat);
        if (sx - canvas_px_x).hypot(sy - canvas_px_y) <= 20.0 * dpi {
            return Some(tgt.id.clone());
        }
    }
    for stop in &snap.route_active_stops {
        let (sx, sy) = cam.world_to_px(stop.lng, stop.lat);
        if (sx - canvas_px_x).hypot(sy - canvas_px_y) <= 14.0 * dpi {
            return Some(stop.pin_id.clone());
        }
    }
    hit_test_pin(
        &snap.pins,
        cam,
        canvas_px_x,
        canvas_px_y,
        snap.show_marked,
        &snap.excluded_ids,
    )
}

enum WmDecodeReq {
    Tile(i32, i32, i32, i32),
    Icon(IconKey, u64),
    UiSprite(MarkerUiKind, u64),
    Ug(i32, i32, i32),
    GuideImg(String, usize, Arc<[u8]>),
}

struct SharedWmState {
    snapshot: Mutex<Arc<WorldMapSnapshot>>,
    live_pose: Mutex<LivePlayerPose>,
    visible_pins_screen: Mutex<Vec<(f32, f32, String, bool)>>,
    ui: Mutex<WorldMapUiState>,
    hits: Mutex<Vec<WorldMapHitRegion>>,
    /// Raw premultiplied BGRA8 buffer retained ONLY in headless/virtual mode for PNG capture.
    last_frame: Mutex<Option<(u32, u32, Vec<u8>)>>,
    /// On-demand PNG capture responder for real Win32 mode (reads `DibSurface` only when asked).
    capture_png_req: Mutex<Option<mpsc::SyncSender<Option<Vec<u8>>>>>,
    on_hwnd_changed: Option<Arc<dyn Fn(Option<isize>) + Send + Sync>>,
    saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
    /// Sole persistent sender for background decoder workers; dropped in `RunningWindow::close()`
    /// so UI-thread closes never deadlock waiting on workers held alive by `Win32WmCtx`.
    decode_tx: Mutex<Option<mpsc::SyncSender<WmDecodeReq>>>,
    bank: Arc<Mutex<DecodedAssetBank>>,
    assets: Arc<dyn RadarAssetSource>,
    on_action: Mutex<Option<WorldMapActionCallback>>,
    open: AtomicBool,
    virtual_fg: AtomicBool,
    hwnd: AtomicU64,
    ui_thread_id: Mutex<Option<std::thread::ThreadId>>,
    closed_flag: AtomicBool,
    logical_size: Mutex<(f32, f32)>,
    dpi_scale: Mutex<f32>,
    dpi_scale_q: std::sync::atomic::AtomicU32,
    pose_wake_pending: AtomicBool,
    pose_urgent: AtomicBool,
    asset_wake_pending: AtomicBool,
    virtual_only_flag: AtomicBool,
    recording_bypass_active: AtomicBool,
    #[cfg(test)]
    suppress_show_for_test: AtomicBool,
}

impl SharedWmState {
    fn new(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
        on_hwnd_changed: Option<Arc<dyn Fn(Option<isize>) + Send + Sync>>,
        saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
    ) -> Self {
        let mut ui = WorldMapUiState::default();
        let had_saved = if let Some(saved) = *saved_ui.lock().unwrap_or_else(|e| e.into_inner()) {
            ui.camera.zoom = saved.zoom.clamp(super::layout::WM_MIN_ZOOM, super::layout::WM_MAX_ZOOM);
            ui.sidebar_collapsed = saved.sidebar_collapsed;
            true
        } else {
            false
        };
        let saved_zoom = ui.camera.zoom;
        if snapshot.viewed_map_id == snapshot.player_map_id && snapshot.player_pos.is_some() {
            ui.sync_to_player(&snapshot, true);
        } else {
            ui.reset_camera_for_map(&snapshot);
            if had_saved {
                ui.camera.zoom = saved_zoom;
            }
        }
        let init_pose = LivePlayerPose {
            map_id: snapshot.player_map_id,
            pos: snapshot.player_pos,
            body_deg: snapshot.player_body_deg,
            cam_deg: snapshot.player_cam_deg,
            is_underground: snapshot.player_is_underground,
            floor_id: snapshot.player_floor_id,
            floor_short: snapshot.player_floor_short.clone(),
        };
        Self {
            snapshot: Mutex::new(Arc::new(snapshot)),
            live_pose: Mutex::new(init_pose),
            visible_pins_screen: Mutex::new(Vec::new()),
            ui: Mutex::new(ui),
            hits: Mutex::new(Vec::new()),
            last_frame: Mutex::new(None),
            capture_png_req: Mutex::new(None),
            on_hwnd_changed,
            saved_ui,
            decode_tx: Mutex::new(None),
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
            virtual_fg: AtomicBool::new(true),
            hwnd: AtomicU64::new(0),
            ui_thread_id: Mutex::new(None),
            closed_flag: AtomicBool::new(false),
            logical_size: Mutex::new((DEFAULT_WM_W, DEFAULT_WM_H)),
            dpi_scale: Mutex::new(1.0),
            dpi_scale_q: std::sync::atomic::AtomicU32::new(100),
            pose_wake_pending: AtomicBool::new(false),
            pose_urgent: AtomicBool::new(false),
            asset_wake_pending: AtomicBool::new(false),
            virtual_only_flag: AtomicBool::new(false),
            recording_bypass_active: AtomicBool::new(false),
            #[cfg(test)]
            suppress_show_for_test: AtomicBool::new(false),
        }
    }

    fn notify_hwnd(&self, raw: Option<isize>) {
        if let Some(ref cb) = self.on_hwnd_changed {
            cb(raw);
        }
    }

    fn save_ui_prefs(&self, rect: Option<(i32, i32, i32, i32)>) {
        let (zoom, collapsed) = {
            let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
            (ui.camera.zoom, ui.sidebar_collapsed)
        };
        let mut guard = self.saved_ui.lock().unwrap_or_else(|e| e.into_inner());
        let (x, y, w, h) = rect.unwrap_or_else(|| {
            guard
                .map(|s| (s.x, s.y, s.w, s.h))
                .unwrap_or((-1, -1, DEFAULT_WM_W as i32, DEFAULT_WM_H as i32))
        });
        *guard = Some(WorldMapSavedUi {
            x,
            y,
            w,
            h,
            zoom,
            sidebar_collapsed: collapsed,
        });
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
    #[allow(clippy::too_many_arguments)]
    fn apply_computed_layout(
        &self,
        paint_ms: f32,
        sidebar_max_scroll_y: f32,
        group_rail_max_scroll_y: f32,
        active_rail_max_scroll_y: f32,
        drawer_max_scroll_y: f32,
        slider_track_logical: Option<(f32, f32)>,
        ime_anchor_logical: (f32, f32),
        assets_loading: bool,
    ) {
        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        ui.last_paint_ms = paint_ms;
        ui.sidebar_max_scroll_y = sidebar_max_scroll_y;
        ui.sidebar_scroll_y = ui.sidebar_scroll_y.clamp(0.0, sidebar_max_scroll_y.max(0.0));
        ui.group_rail_max_scroll_y = group_rail_max_scroll_y;
        ui.group_rail_scroll_y = ui
            .group_rail_scroll_y
            .clamp(0.0, group_rail_max_scroll_y.max(0.0));
        ui.active_rail_max_scroll_y = active_rail_max_scroll_y;
        ui.active_rail_scroll_y = ui
            .active_rail_scroll_y
            .clamp(0.0, active_rail_max_scroll_y.max(0.0));
        ui.drawer_max_scroll_y = drawer_max_scroll_y;
        ui.drawer_scroll_y = ui.drawer_scroll_y.clamp(0.0, drawer_max_scroll_y.max(0.0));
        ui.slider_track_logical = slider_track_logical;
        ui.ime_anchor_logical = ime_anchor_logical;
        ui.assets_loading = assets_loading;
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
    decode_threads: Mutex<Vec<JoinHandle<()>>>,
    virtual_only: bool,
    virtual_ctx: Mutex<Option<VirtualWmCtx>>,
}

impl RunningWindow {
    pub fn open(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
        on_hwnd_changed: Option<Arc<dyn Fn(Option<isize>) + Send + Sync>>,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
        saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
        headless: bool,
    ) -> Self {
        Self::open_inner(
            snapshot,
            assets,
            on_action,
            on_hwnd_changed,
            perf_slot,
            saved_ui,
            headless,
            false,
        )
    }

    #[cfg(test)]
    fn open_hidden_real_win32_for_test(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
        on_hwnd_changed: Option<Arc<dyn Fn(Option<isize>) + Send + Sync>>,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
        saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
    ) -> Self {
        Self::open_inner(
            snapshot,
            assets,
            on_action,
            on_hwnd_changed,
            perf_slot,
            saved_ui,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        snapshot: WorldMapSnapshot,
        assets: Arc<dyn RadarAssetSource>,
        on_action: Option<WorldMapActionCallback>,
        on_hwnd_changed: Option<Arc<dyn Fn(Option<isize>) + Send + Sync>>,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
        saved_ui: Arc<Mutex<Option<WorldMapSavedUi>>>,
        headless: bool,
        suppress_show_for_test: bool,
    ) -> Self {
        let shared = Arc::new(SharedWmState::new(
            snapshot,
            Arc::clone(&assets),
            on_action,
            on_hwnd_changed,
            saved_ui,
        ));
        #[cfg(test)]
        shared
            .suppress_show_for_test
            .store(suppress_show_for_test, Ordering::Release);
        #[cfg(not(test))]
        let _ = suppress_show_for_test;
        {
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.open_count = p.open_count.saturating_add(1);
        }
        shared.open.store(true, Ordering::Release);
        shared.virtual_fg.store(true, Ordering::Release);

        if headless || virtual_desktop::active().is_some() {
            shared.virtual_only_flag.store(true, Ordering::Release);
            let mut vctx = VirtualWmCtx {
                fonts: HudFonts::new(),
                theme: ThemeAssets::new(),
                wm_cache: WorldMapAssetsCache::new(),
            };
            render_to_virtual_surface(&shared, &mut vctx, perf_slot);
            return Self {
                shared,
                ui_thread: Mutex::new(None),
                decode_threads: Mutex::new(Vec::new()),
                virtual_only: true,
                virtual_ctx: Mutex::new(Some(vctx)),
            };
        }

        let (decode_tx, decode_rx) = mpsc::sync_channel::<WmDecodeReq>(WM_DECODER_QUEUE_CAP);
        *shared.decode_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(decode_tx);
        let shared_rx = Arc::new(Mutex::new(decode_rx));
        let mut decode_threads = Vec::with_capacity(WM_DECODER_WORKERS);
        for idx in 0..WM_DECODER_WORKERS {
            let shared_dec = Arc::clone(&shared);
            let rx_worker = Arc::clone(&shared_rx);
            if let Ok(jh) = std::thread::Builder::new()
                .name(format!("gh-world-map-dec-{idx}"))
                .spawn(move || {
                    gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
                    run_decoder_loop(shared_dec, rx_worker);
                })
            {
                decode_threads.push(jh);
            }
        }

        let shared_ui = Arc::clone(&shared);
        let perf_ui = Arc::clone(perf_slot);
        let ui_thread = std::thread::Builder::new()
            .name("gh-world-map".to_owned())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| run_win32_loop(shared_ui, perf_ui)));
            })
            .ok();

        Self {
            shared,
            ui_thread: Mutex::new(ui_thread),
            decode_threads: Mutex::new(decode_threads),
            virtual_only: false,
            virtual_ctx: Mutex::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }

    pub fn hwnd_raw(&self) -> Option<isize> {
        let raw = self.shared.hwnd.load(Ordering::Acquire) as isize;
        (raw != 0).then_some(raw)
    }

    pub fn is_foreground(&self) -> bool {
        if !self.is_open() {
            return false;
        }
        if self.virtual_only {
            return self.shared.virtual_fg.load(Ordering::Acquire);
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd == 0 {
            return false;
        }
        unsafe { GetForegroundWindow().0 as isize == raw_hwnd }
    }

    pub fn is_visible_on_screen(&self) -> bool {
        if !self.is_open() {
            return false;
        }
        if self.virtual_only {
            return true;
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd == 0 {
            return false;
        }
        let hwnd = HWND(raw_hwnd as *mut _);
        unsafe {
            if IsIconic(hwnd).as_bool() {
                return false;
            }
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg.0 as isize != raw_hwnd {
                let mut wm_rc = RECT::default();
                let mut fg_rc = RECT::default();
                if GetWindowRect(hwnd, &mut wm_rc).is_ok()
                    && GetWindowRect(fg, &mut fg_rc).is_ok()
                    && !IsIconic(fg).as_bool()
                    && fg_rc.left <= wm_rc.left
                    && fg_rc.top <= wm_rc.top
                    && fg_rc.right >= wm_rc.right
                    && fg_rc.bottom >= wm_rc.bottom
                {
                    return false;
                }
            }
        }
        true
    }

    pub fn push_toast(&self, text: String, accent: [u8; 4], perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        if !self.is_open() {
            return;
        }
        self.shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .show_toast(text, accent);
        self.request_repaint(perf_slot);
    }

    pub fn set_virtual_foreground(&self, fg: bool) {
        self.shared.virtual_fg.store(fg, Ordering::Release);
    }

    pub fn bring_to_front(&self) {
        if !self.is_open() {
            return;
        }
        if self.virtual_only {
            self.shared.virtual_fg.store(true, Ordering::Release);
            return;
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw_hwnd as *mut _)),
                    WM_APP_WM_BRING_TO_FRONT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn is_teleport_jump(&self, map_id: i32, wx: f64, wy: f64) -> bool {
        if !self.is_open() {
            return false;
        }
        let p = self.shared.live_pose.lock().unwrap_or_else(|e| e.into_inner());
        p.map_id != map_id
            || p.pos
                .is_none_or(|(px, py)| (px - wx).hypot(py - wy) > WM_TELEPORT_SNAP_M)
    }

    pub fn is_following_player(&self) -> bool {
        if !self.is_open() {
            return false;
        }
        self.shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .follow_player
    }

    pub fn should_auto_switch_map(&self, player_map_id: i32, force_on_teleport: bool) -> bool {
        if !self.is_open() {
            return false;
        }
        let (follow, dragging) = {
            let ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            (ui.follow_player, ui.dragging)
        };
        if !follow && !(force_on_teleport && !dragging) {
            return false;
        }
        let viewed = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .viewed_map_id;
        viewed != player_map_id
    }

    pub fn needs_catalog_refresh(&self) -> Option<i32> {
        if !self.is_open() {
            return None;
        }
        let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (!snap.catalog_available).then_some(snap.viewed_map_id)
    }

    pub fn current_camera_zoom_and_dpi(&self) -> (f64, f32) {
        if !self.is_open() {
            return (super::layout::WM_DEFAULT_ZOOM, 1.0);
        }
        let zoom = self
            .shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .camera
            .zoom;
        let dpi = (self.shared.dpi_scale_q.load(Ordering::Acquire) as f32 / 100.0).clamp(0.75, 2.5);
        (zoom, dpi)
    }

    pub fn update_snapshot(
        &self,
        snapshot: WorldMapSnapshot,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        if !self.is_open() {
            return;
        }
        let (map_changed, player_jumped) = {
            let mut s = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let changed = s.viewed_map_id != snapshot.viewed_map_id;
            let prev_snap_player = (s.player_map_id, s.player_pos);
            let new_snap_player = (snapshot.player_map_id, snapshot.player_pos);
            let snap_player_changed =
                new_snap_player != prev_snap_player && snapshot.player_pos.is_some();
            let mut pose = self.shared.live_pose.lock().unwrap_or_else(|e| e.into_inner());
            let jumped = snap_player_changed
                && snapshot.player_pos.is_some_and(|(wx, wy)| {
                    pose.map_id != snapshot.player_map_id
                        || pose
                            .pos
                            .is_none_or(|(px, py)| (px - wx).hypot(py - wy) > WM_TELEPORT_SNAP_M)
                });
            // Never clobber a fresher teleport `live_pose` with an unchanged stale `gs.last_pos`.
            if pose.pos.is_none() || snap_player_changed {
                pose.map_id = snapshot.player_map_id;
                pose.pos = snapshot.player_pos;
                pose.body_deg = snapshot.player_body_deg;
                pose.cam_deg = snapshot.player_cam_deg;
                pose.is_underground = snapshot.player_is_underground;
                pose.floor_id = snapshot.player_floor_id;
                pose.floor_short = snapshot.player_floor_short.clone();
            }
            *s = Arc::new(snapshot);
            (changed, jumped)
        };
        if map_changed {
            self.shared
                .bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_map_assets();
            // Always read & drop `snapshot` and `live_pose` before locking `ui` (prevents AB-BA deadlock).
            let s = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
            let pose = self.shared.live_pose.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.context_menu = None;
            ui.reset_camera_for_map(&s);
            if s.viewed_map_id == pose.map_id
                && let Some((wx, wy)) = pose.pos
            {
                ui.camera.center_wx = wx;
                ui.camera.center_wy = wy;
                ui.follow_player = true;
                ui.floor_view_mode = FloorViewMode::FollowPlayer;
                ui.view_underground = pose.is_underground;
                ui.selected_floor_id = if pose.is_underground { pose.floor_id } else { None };
                let b = pose.body_deg.or(pose.cam_deg).unwrap_or(0.0);
                let c = pose.cam_deg.unwrap_or(b);
                ui.smooth_player = Some((pose.map_id, wx, wy, b, c));
                ui.live_pose_override = Some(pose);
                ui.player_gliding = false;
            }
        } else if player_jumped {
            let pose = self.shared.live_pose.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            if !ui.dragging {
                ui.follow_player = true;
                ui.floor_view_mode = FloorViewMode::FollowPlayer;
                if let Some((wx, wy)) = pose.pos {
                    ui.camera.center_wx = wx;
                    ui.camera.center_wy = wy;
                    ui.view_underground = pose.is_underground;
                    ui.selected_floor_id = if pose.is_underground { pose.floor_id } else { None };
                    let b = pose.body_deg.or(pose.cam_deg).unwrap_or(0.0);
                    let c = pose.cam_deg.unwrap_or(b);
                    ui.smooth_player = Some((pose.map_id, wx, wy, b, c));
                    ui.live_pose_override = Some(pose);
                    ui.player_gliding = false;
                }
            }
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
        force_teleport: bool,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) {
        if !self.is_open() {
            return;
        }
        let (changed, jumped, had_no_pos, pose_clone) = {
            let mut pose = self.shared.live_pose.lock().unwrap_or_else(|e| e.into_inner());
            let had_no_pos = pose.pos.is_none();
            let pos_delta = pose
                .pos
                .map_or(f64::INFINITY, |(px, py)| (px - wx).hypot(py - wy));
            let body_delta = match (pose.body_deg, body_deg) {
                (Some(a), Some(b)) => crate::nav_hud::wrap_deg_signed(b - a).abs(),
                (None, None) => 0.0,
                _ => f64::INFINITY,
            };
            let cam_delta = match (pose.cam_deg, cam_deg) {
                (Some(a), Some(b)) => crate::nav_hud::wrap_deg_signed(b - a).abs(),
                (None, None) => 0.0,
                _ => f64::INFINITY,
            };
            let meta_changed = pose.map_id != map_id
                || pose.is_underground != is_ug
                || pose.floor_id != floor_id
                || pose.floor_short != floor_short;
            if !force_teleport && !had_no_pos && !meta_changed && pos_delta < 0.05 && body_delta < 0.1 && cam_delta < 0.1 {
                return;
            }
            let jumped = force_teleport || pos_delta > WM_TELEPORT_SNAP_M || pose.map_id != map_id;
            pose.map_id = map_id;
            pose.pos = Some((wx, wy));
            pose.body_deg = body_deg;
            pose.cam_deg = cam_deg;
            pose.is_underground = is_ug;
            pose.floor_id = floor_id;
            pose.floor_short = floor_short;
            (true, jumped, had_no_pos, pose.clone())
        };
        if !changed {
            return;
        }
        let viewed_map_id = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .viewed_map_id;
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.live_pose_override = Some(pose_clone);
            if (had_no_pos || jumped) && !ui.dragging {
                // Match Web Map `autoPanEnabled` & Radar on teleport: instantly re-follow and snap
                // both camera and `smooth_player` so ZERO frames show the arrow at the old location.
                ui.follow_player = true;
                ui.floor_view_mode = FloorViewMode::FollowPlayer;
                if viewed_map_id == map_id {
                    ui.camera.center_wx = wx;
                    ui.camera.center_wy = wy;
                    ui.view_underground = is_ug;
                    ui.selected_floor_id = if is_ug { floor_id } else { None };
                }
                let b = body_deg.or(cam_deg).unwrap_or(0.0);
                let c = cam_deg.unwrap_or(b);
                ui.smooth_player = Some((map_id, wx, wy, b, c));
                ui.player_gliding = false;
            } else if ui.follow_player && viewed_map_id == map_id {
                if self.virtual_only {
                    ui.camera.center_wx = wx;
                    ui.camera.center_wy = wy;
                }
                if ui.floor_view_mode == FloorViewMode::FollowPlayer {
                    ui.view_underground = is_ug;
                    ui.selected_floor_id = if is_ug { floor_id } else { None };
                }
            }
        }
        if self.virtual_only {
            self.request_repaint(perf_slot);
            return;
        }
        // Wake the Win32 DWM-VSync smoother immediately (coalesced), never when minimized.
        if had_no_pos || jumped {
            self.shared.pose_urgent.store(true, Ordering::Release);
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd != 0
            && !unsafe { IsIconic(HWND(raw_hwnd as *mut _)).as_bool() }
            && self
                .shared
                .pose_wake_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let posted = unsafe {
                PostMessageW(
                    Some(HWND(raw_hwnd as *mut _)),
                    WM_APP_WM_PLAYER_POSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            if posted.is_err() {
                self.shared.pose_wake_pending.store(false, Ordering::Release);
            }
        }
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
        if !self.virtual_only {
            let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
            if raw_hwnd == 0 {
                return None;
            }
            let (tx, rx) = mpsc::sync_channel::<Option<Vec<u8>>>(1);
            *self
                .shared
                .capture_png_req
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(tx);
            let on_ui_thread = self
                .shared
                .ui_thread_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|tid| tid == std::thread::current().id());
            if on_ui_thread {
                // Synchronous dispatch prevents 2s self-deadlock when DiagCapture runs on UI thread.
                unsafe {
                    let _ = SendMessageW(
                        HWND(raw_hwnd as *mut _),
                        WM_APP_WM_CAPTURE_PNG,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    );
                }
                let _ = self
                    .shared
                    .capture_png_req
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                return rx.try_recv().ok().flatten();
            }
            let posted = unsafe {
                PostMessageW(
                    Some(HWND(raw_hwnd as *mut _)),
                    WM_APP_WM_CAPTURE_PNG,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            if posted.is_err() {
                let _ = self
                    .shared
                    .capture_png_req
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                return None;
            }
            return rx.recv_timeout(Duration::from_secs(2)).ok().flatten();
        }
        let (w, h, bgra) = self
            .shared
            .last_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        if w == 0 || h == 0 || bgra.len() != (w as usize).saturating_mul(h as usize).saturating_mul(4)
        {
            return None;
        }
        let mut rgba = bgra;
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let size = IntSize::from_wh(w, h)?;
        let pm = Pixmap::from_vec(rgba, size)?;
        pm.encode_png().ok()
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
        let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
        let perf = perf_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let right_drawer = match &ui.right_drawer {
            RightDrawerMode::None => "none",
            RightDrawerMode::PinDetail(_) => "pin_detail",
            RightDrawerMode::RouteSections => "route_sections",
            RightDrawerMode::Routes(tab) => match tab {
                RoutesDrawerTab::Library => "routes_library",
                RoutesDrawerTab::Import => "routes_import",
                RoutesDrawerTab::Community => "routes_community",
            },
            RightDrawerMode::Settings(tab) => match tab {
                super::layout::SettingsTab::Control => "settings_control",
                super::layout::SettingsTab::Hotkeys => "settings_hotkeys",
                super::layout::SettingsTab::RoutesDiag => "settings_routes_diag",
            },
        };
        let focused_label_ids: Vec<u32> = snap.focused_label_ids.iter().copied().collect();
        let floor_view_mode = match ui.floor_view_mode {
            FloorViewMode::FollowPlayer => "follow",
            FloorViewMode::Surface => "surface",
            FloorViewMode::Floor(_) => "floor",
        };
        serde_json::json!({
            "open": self.is_open(),
            "viewed_map_id": snap.viewed_map_id,
            "viewed_area_id": snap.viewed_area_id,
            "region_picker_open": ui.region_picker_open,
            "lang_menu_open": ui.lang_menu_open,
            "route_reset_menu_open": ui.route_reset_menu_open,
            "show_waypoints": snap.show_waypoints,
            "center_wx": ui.camera.center_wx,
            "center_wy": ui.camera.center_wy,
            "zoom": ui.camera.zoom,
            "follow_player": ui.follow_player,
            "floor_view_mode": floor_view_mode,
            "view_underground": ui.view_underground,
            "selected_floor_id": ui.selected_floor_id,
            "sidebar_collapsed": ui.sidebar_collapsed,
            "right_drawer": right_drawer,
            "selected_pin_id": ui.selected_pin_id,
            "search_query": ui.search_query,
            "target_id": snap.target.as_ref().map(|t| t.id.clone()),
            "target_display_name": snap.target_display_name,
            "manual_pick_mode": ui.manual_pick_mode,
            "manual_floor_locked": snap.manual_floor_locked,
            "focused_label_ids": focused_label_ids,
            "hovered_pin_id": ui.hovered_pin_id,
            "context_menu_open": ui.context_menu.is_some(),
            "toast_text": ui.active_toast().map(|t| t.text.clone()),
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
        let (lw, lh) = *self.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
        let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
        let (action, rec_change) = {
            let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let was_rec = ui.recording_hotkey.is_some();
            let act = if ui.context_menu.is_some()
                && matches!(
                    target,
                    WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PinHit(_)
                )
            {
                ui.context_menu = None;
                ui.recording_hotkey = None;
                None
            } else if ui.manual_pick_mode
                && matches!(
                    target,
                    WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PinHit(_)
                )
            {
                let cam = ui.canvas_camera(lw, lh, dpi);
                let (wx, wy) = cam.px_to_world(lx * dpi, ly * dpi);
                ui.manual_pick_mode = false;
                Some(WorldMapAction::SetManualLocation {
                    map_id: snap.viewed_map_id,
                    lat: wy,
                    lng: wx,
                    is_underground: ui.view_underground || ui.selected_floor_id.is_some(),
                    floor_id: ui.selected_floor_id,
                    lock_floor: ui.manual_lock_floor || ui.selected_floor_id.is_some(),
                })
            } else {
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
            let is_rec = ui.recording_hotkey.is_some();
            (act, (is_rec != was_rec).then_some(is_rec))
        };
        if let Some(on) = rec_change {
            self.shared.emit(WorldMapAction::SetRecordingHotkey(on));
        }
        if let Some(a) = action {
            self.shared.emit(a);
        }
        if self.is_open() {
            self.request_repaint(perf_slot);
        }
        true
    }

    pub fn virtual_right_click(
        &self,
        lx: f32,
        ly: f32,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) -> bool {
        let (lw, lh) = *self.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
        let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
        let (picked, rec_off) = {
            let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let rec_off = ui.recording_hotkey.take().is_some();
            if ui.is_over_panel(lx, ly, lw, lh) {
                drop(ui);
                if rec_off {
                    self.shared.emit(WorldMapAction::SetRecordingHotkey(false));
                    if self.is_open() {
                        self.request_repaint(perf_slot);
                    }
                }
                return false;
            }
            let cam = ui.canvas_camera(lw, lh, dpi);
            let picked = if let Some(pid) = hit_test_pin_or_target(&snap, &cam, lx * dpi, ly * dpi) {
                ui.context_menu = None;
                Some((snap.viewed_map_id, pid))
            } else {
                let (wx, wy) = cam.px_to_world(lx * dpi, ly * dpi);
                ui.context_menu = Some(ContextMenuState {
                    lx,
                    ly,
                    world_wx: wx,
                    world_wy: wy,
                });
                None
            };
            (picked, rec_off)
        };
        if rec_off {
            self.shared.emit(WorldMapAction::SetRecordingHotkey(false));
        }
        if let Some((map_id, pin_id)) = picked {
            self.shared
                .emit(WorldMapAction::TogglePinMark { map_id, pin_id });
        }
        if self.is_open() {
            self.request_repaint(perf_slot);
        }
        true
    }

    pub fn virtual_double_click(
        &self,
        lx: f32,
        ly: f32,
        perf_slot: &Arc<Mutex<WorldMapPerf>>,
    ) -> bool {
        let (lw, lh) = *self.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner());
        let dpi = *self.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner());
        let (picked, rec_off) = {
            let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let rec_off = ui.recording_hotkey.take().is_some();
            if ui.is_over_panel(lx, ly, lw, lh) {
                drop(ui);
                if rec_off {
                    self.shared.emit(WorldMapAction::SetRecordingHotkey(false));
                    if self.is_open() {
                        self.request_repaint(perf_slot);
                    }
                }
                return false;
            }
            let cam = ui.canvas_camera(lw, lh, dpi);
            let picked = hit_test_pin_or_target(&snap, &cam, lx * dpi, ly * dpi)
                .map(|pid| (snap.viewed_map_id, pid));
            (picked, rec_off)
        };
        if rec_off {
            self.shared.emit(WorldMapAction::SetRecordingHotkey(false));
        }
        if let Some((map_id, pin_id)) = picked {
            self.shared
                .emit(WorldMapAction::TogglePinLock { map_id, pin_id });
        } else {
            self.shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .zoom_at(lw, lh, dpi, lx, ly, WM_ZOOM_STEP);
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
        let hit = {
            let hits = self.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
            hit_test_world_map(&hits, lx, ly)
        };
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let rail_x = if ui.sidebar_collapsed {
                super::layout::SIDEBAR_MARGIN
            } else {
                super::layout::SIDEBAR_MARGIN + super::layout::SIDEBAR_W + 6.0
            };
            let over_rail = ui.active_rail_max_scroll_y > 0.0
                && lx >= rail_x
                && lx <= rail_x + 46.0
                && ly >= super::layout::SIDEBAR_MARGIN + 52.0;
            if over_rail {
                ui.scroll_active_rail_by(delta_y);
            } else if ui.sidebar_rect(lh).is_some_and(|r| r.contains(lx, ly)) {
                ui.scroll_sidebar_by(delta_y);
            } else if ui.drawer_rect(lw, lh).is_some_and(|r| r.contains(lx, ly)) {
                ui.scroll_drawer_by(delta_y);
            } else if matches!(
                hit,
                None | Some(WorldMapHitTarget::CanvasEmpty) | Some(WorldMapHitTarget::PinHit(_))
            ) {
                ui.region_picker_open = false;
                ui.route_reset_menu_open = false;
                ui.lang_menu_open = false;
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
            let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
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
                        Some(WorldMapAction::SetRecordingHotkey(false))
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

    fn teardown_handles(&self) {
        self.shared.closed_flag.store(true, Ordering::Release);
        self.shared.open.store(false, Ordering::Release);
        self.shared.virtual_fg.store(false, Ordering::Release);
        // Drop the sole sender so all idle decoder workers wake with Err(RecvError) and exit cleanly,
        // even when `close()` is called directly from the UI thread inside `wm_wnd_proc`.
        let _ = self
            .shared
            .decode_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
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
        let workers = std::mem::take(&mut *self.decode_threads.lock().unwrap_or_else(|e| e.into_inner()));
        let cur_tid = std::thread::current().id();
        for dec in workers {
            if dec.thread().id() != cur_tid {
                let _ = dec.join();
            }
        }
        self.shared.bank.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.shared.last_frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    }

    pub fn close(&self, perf_slot: &Arc<Mutex<WorldMapPerf>>) {
        self.shared.save_ui_prefs(None);
        self.teardown_handles();
        let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
        p.window_open = false;
        p.surface_bytes = 0;
        p.cache_bytes = 0;
    }
}

impl Drop for RunningWindow {
    fn drop(&mut self) {
        self.teardown_handles();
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
                .insert_tile((snap.viewed_map_id, tz, tx, ty), pm);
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
                .insert_icon(key, pm);
        }
    };
    let mut on_ui = |kind: MarkerUiKind| {
        if let Some(bytes) = shared.assets.get_marker_ui_asset_or_request(kind.key())
            && let Some(pm) = decode_image_bytes_to_pixmap(&bytes)
        {
            let mut b = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
            b.ui_sprites.insert(kind, pm);
            b.icon_rev = b.icon_rev.wrapping_add(1);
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
                .insert_ug((mid, gid, fid), pm);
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
            out.group_rail_max_scroll_y,
            out.active_rail_max_scroll_y,
            out.drawer_max_scroll_y,
            out.slider_track_logical,
            out.ime_anchor_logical,
            false,
        );
        if !out.hits_preserved {
            *shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;
            if out.vis_pins_skipped {
                shared
                    .visible_pins_screen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            } else {
                *shared
                    .visible_pins_screen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = out.visible_pins_screen;
            }
        }
        let out_w = out.pixmap.width();
        let out_h = out.pixmap.height();
        let bgra = rgba_to_bgra_premul(out.pixmap.data());
        vctx.wm_cache.main_pixmap = Some(out.pixmap);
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
        *shared.last_frame.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((out_w, out_h, bgra.clone()));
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
                (out_w as i32, out_h as i32),
                255,
                true,
                bgra,
            );
        }
    }
}

fn run_decoder_loop(shared: Arc<SharedWmState>, rx: Arc<Mutex<mpsc::Receiver<WmDecodeReq>>>) {
    loop {
        let req = {
            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
            match guard.recv() {
                Ok(r) => r,
                Err(_) => break,
            }
        };
        if shared.closed_flag.load(Ordering::Acquire) {
            break;
        }
        let mut ready = false;
        match req {
            WmDecodeReq::Tile(mid, z, tx, ty) => {
                let decoded = shared
                    .assets
                    .get_color_tile_bytes(mid, z, tx, ty)
                    .and_then(|b| decode_image_bytes_to_pixmap(&b));
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                bank.pending_tiles.remove(&(mid, z, tx, ty));
                if let Some(pm) = decoded {
                    bank.insert_tile((mid, z, tx, ty), pm);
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
                    bank.insert_icon(key, pm);
                    ready = true;
                } else {
                    bank.record_icon_miss(key, icon_gen);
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
                    bank.icon_rev = bank.icon_rev.wrapping_add(1);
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
                    bank.insert_ug((mid, gid, fid), pm);
                    ready = true;
                }
            }
            WmDecodeReq::GuideImg(pin_id, byte_len, bytes) => {
                let decoded = decode_image_bytes_to_pixmap(&bytes);
                let mut bank = shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                if bank.pending_guide_key.as_ref().is_some_and(|(p, l)| p == &pin_id && *l == byte_len) {
                    bank.pending_guide_key = None;
                }
                if let Some(pm) = decoded {
                    bank.guide_image = Some((pin_id, byte_len, pm));
                    bank.icon_rev = bank.icon_rev.wrapping_add(1);
                    ready = true;
                }
            }
        }
        if ready {
            let hwnd = shared.hwnd.load(Ordering::Acquire) as isize;
            if hwnd != 0
                && shared
                    .asset_wake_pending
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                let posted = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut _)),
                        WM_APP_WM_ASSET_READY,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
                if posted.is_err() {
                    shared.asset_wake_pending.store(false, Ordering::Release);
                }
            }
        }
    }
}

/// Persistent top-down 32-bit GDI `CreateDIBSection` backing buffer (0 heap copy on repaint,
/// `BitBlt` on `WM_PAINT`, deterministic GDI cleanup on resize and window destroy).
struct DibSurface {
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    w: u32,
    h: u32,
}

impl DibSurface {
    fn new(w: u32, h: u32) -> Option<Self> {
        let w = w.max(1);
        let h = h.max(1);
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let neg_h = h_i32.checked_neg()?;
        let _byte_len = usize::try_from(w)
            .ok()?
            .checked_mul(usize::try_from(h).ok()?)?
            .checked_mul(4)?;
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w_i32,
                biHeight: neg_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return None;
            }
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(h) if !h.is_invalid() && !bits.is_null() => h,
                Ok(h) => {
                    if !h.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(h.0));
                    }
                    let _ = DeleteDC(mem_dc);
                    return None;
                }
                Err(_) => {
                    let _ = DeleteDC(mem_dc);
                    return None;
                }
            };
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
            if old_bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            Some(Self {
                mem_dc,
                hbmp,
                old_bmp,
                bits: bits as *mut u8,
                w,
                h,
            })
        }
    }

    fn byte_len(&self) -> usize {
        (self.w as usize).saturating_mul(self.h as usize).saturating_mul(4)
    }

    fn write_from_rgba_premul(&mut self, rgba: &[u8]) {
        let len = self.byte_len();
        if rgba.len() != len {
            return;
        }
        // SAFETY: `bits` points to valid `w * h * 4` bytes owned by `self.hbmp` for `self`'s lifetime.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        // Auto-vectorizable 32-bit R<->B channel swizzle (LLVM emits AVX2 `vpshufb`).
        for (src_px, dst_px) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let v = u32::from_ne_bytes(*src_px);
            let swizzled = (v & 0xFF00_FF00) | ((v & 0x00FF_0000) >> 16) | ((v & 0x0000_00FF) << 16);
            *dst_px = swizzled.to_ne_bytes();
        }
    }

    fn write_rect_from_rgba_premul(&mut self, rgba: &[u8], rx: u32, ry: u32, rw: u32, rh: u32) {
        let len = self.byte_len();
        if rgba.len() != len {
            return;
        }
        let x0 = rx.min(self.w);
        let y0 = ry.min(self.h);
        let x1 = rx.saturating_add(rw).min(self.w);
        let y1 = ry.saturating_add(rh).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        let stride = self.w as usize * 4;
        for row in y0 as usize..y1 as usize {
            let off = row * stride + x0 as usize * 4;
            let row_len = (x1 - x0) as usize * 4;
            for (src_px, dst_px) in rgba[off..off + row_len]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst[off..off + row_len].as_chunks_mut::<4>().0.iter_mut())
            {
                let v = u32::from_ne_bytes(*src_px);
                let swizzled = (v & 0xFF00_FF00) | ((v & 0x00FF_0000) >> 16) | ((v & 0x0000_00FF) << 16);
                *dst_px = swizzled.to_ne_bytes();
            }
        }
    }

    fn blit_to(&self, hdc: HDC) {
        unsafe {
            let _ = BitBlt(hdc, 0, 0, self.w as i32, self.h as i32, Some(self.mem_dc), 0, 0, SRCCOPY);
        }
    }

    fn blit_rect_to(&self, hdc: HDC, rx: u32, ry: u32, rw: u32, rh: u32) {
        let x0 = rx.min(self.w);
        let y0 = ry.min(self.h);
        let x1 = rx.saturating_add(rw).min(self.w);
        let y1 = ry.saturating_add(rh).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        unsafe {
            let _ = BitBlt(
                hdc,
                x0 as i32,
                y0 as i32,
                (x1 - x0) as i32,
                (y1 - y0) as i32,
                Some(self.mem_dc),
                x0 as i32,
                y0 as i32,
                SRCCOPY,
            );
        }
    }

    fn encode_png(&self) -> Option<Vec<u8>> {
        let len = self.byte_len();
        if self.w == 0 || self.h == 0 || len == 0 {
            return None;
        }
        // SAFETY: `bits` points to `len` valid bytes while `self` is alive on the UI thread.
        let src = unsafe { std::slice::from_raw_parts(self.bits, len) };
        let mut rgba = src.to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let size = IntSize::from_wh(self.w, self.h)?;
        Pixmap::from_vec(rgba, size)?.encode_png().ok()
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.old_bmp);
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// Raises the Native World Map above Borderless Fullscreen Genshin Impact and immediately clears
/// topmost so Alt-Tab and other windows behave normally afterwards.
fn focus_world_map_above_game(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
    }
    let _ = gh_win32::capture::WindowFinder::focus_window(hwnd.0 as isize);
}

/// C¹ critically-damped position spring + snappy heading EMA (mirrors `radar_map.rs`) so
/// the player arrow, camera FOV cone, and Follow-Player camera glide at 60/120/144+ FPS.
#[derive(Default)]
struct PlayerMotionSmoother {
    last_map_id: Option<i32>,
    wx: Option<f64>,
    wy: Option<f64>,
    vx: f64,
    vy: f64,
    body_deg: Option<f64>,
    cam_deg: Option<f64>,
    last_tick: Option<Instant>,
}

impl PlayerMotionSmoother {
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        map_id: i32,
        target_wx: f64,
        target_wy: f64,
        target_body: Option<f64>,
        target_cam: Option<f64>,
        scale_px_per_world: f64,
        dt: f64,
    ) -> (f64, f64, f64, f64, bool) {
        let jumped = self.last_map_id != Some(map_id)
            || self
                .wx
                .zip(self.wy)
                .is_none_or(|(px, py)| (target_wx - px).hypot(target_wy - py) > WM_TELEPORT_SNAP_M);

        if jumped {
            self.wx = Some(target_wx);
            self.wy = Some(target_wy);
            self.vx = 0.0;
            self.vy = 0.0;
            self.body_deg = target_body.or(target_cam);
            self.cam_deg = target_cam.or(target_body);
            self.last_map_id = Some(map_id);
        } else {
            let alpha_rot = 1.0 - (-dt * WM_ROT_SMOOTH_RATE).exp();
            if let (Some(px), Some(py)) = (self.wx, self.wy) {
                let err_px = (target_wx - px).hypot(target_wy - py) * scale_px_per_world;
                let speed_px = self.vx.hypot(self.vy) * scale_px_per_world;
                if err_px < 0.20 && speed_px < 1.2 {
                    self.wx = Some(target_wx);
                    self.wy = Some(target_wy);
                    self.vx = 0.0;
                    self.vy = 0.0;
                } else {
                    let (nx, nvx) = crate::radar_map::step_critically_damped_axis(
                        px,
                        self.vx,
                        target_wx,
                        WM_POS_SPRING_OMEGA,
                        dt,
                    );
                    let (ny, nvy) = crate::radar_map::step_critically_damped_axis(
                        py,
                        self.vy,
                        target_wy,
                        WM_POS_SPRING_OMEGA,
                        dt,
                    );
                    self.wx = Some(nx);
                    self.wy = Some(ny);
                    self.vx = nvx;
                    self.vy = nvy;
                }
            }
            if let Some(tb) = target_body.or(target_cam) {
                let cur = self.body_deg.unwrap_or(tb);
                let delta = crate::nav_hud::wrap_deg_signed(tb - cur);
                if delta.abs() < 0.12 {
                    self.body_deg = Some(crate::nav_hud::wrap_deg_signed(tb));
                } else {
                    self.body_deg = Some(crate::nav_hud::wrap_deg_signed(cur + delta * alpha_rot));
                }
            }
            if let Some(tc) = target_cam.or(target_body) {
                let cur = self.cam_deg.unwrap_or(tc);
                let delta = crate::nav_hud::wrap_deg_signed(tc - cur);
                if delta.abs() < 0.12 {
                    self.cam_deg = Some(crate::nav_hud::wrap_deg_signed(tc));
                } else {
                    self.cam_deg = Some(crate::nav_hud::wrap_deg_signed(cur + delta * alpha_rot));
                }
            }
        }

        let rx = self.wx.unwrap_or(target_wx);
        let ry = self.wy.unwrap_or(target_wy);
        let body = self.body_deg.unwrap_or(0.0);
        let cam = self.cam_deg.unwrap_or(body);
        let err_px = (target_wx - rx).hypot(target_wy - ry) * scale_px_per_world;
        let speed_px = self.vx.hypot(self.vy) * scale_px_per_world;
        let body_err = target_body
            .or(target_cam)
            .map_or(0.0, |t| crate::nav_hud::wrap_deg_signed(t - body).abs());
        let cam_err = target_cam
            .or(target_body)
            .map_or(0.0, |t| crate::nav_hud::wrap_deg_signed(t - cam).abs());
        let animating = err_px > 0.20 || speed_px > 1.2 || body_err > 0.15 || cam_err > 0.15;
        (rx, ry, body, cam, animating)
    }
}

struct Win32WmCtx {
    shared: Arc<SharedWmState>,
    perf_slot: Arc<Mutex<WorldMapPerf>>,
    fonts: HudFonts,
    theme: ThemeAssets,
    wm_cache: WorldMapAssetsCache,
    dib: Option<DibSurface>,
    logical_w: f32,
    logical_h: f32,
    dpi_scale: f32,
    window_ready: bool,
    last_tile_gen: u64,
    last_icon_gen: u64,
    had_missing_assets: bool,
    asset_watch_active: bool,
    asset_watch_last_progress: Instant,
    frame_dirty: bool,
    hq_settle_armed: bool,
    interactive_until: Option<Instant>,
    last_present: Option<Instant>,
    zoom_anim_active: bool,
    zoom_anim_target: f64,
    zoom_anim_anchor: (f32, f32),
    zoom_anim_last_tick: Instant,
    motion: PlayerMotionSmoother,
    motion_animating: bool,
    toast_timer_armed: bool,
    last_prewarmed_key: (i32, usize),
    is_resizing: bool,
    ewma_paint_ms: f64,
    last_dirty_rect_px: Option<(u32, u32, u32, u32)>,
    pending_hover_pos: Option<(f32, f32)>,
    tracking_mouse_leave: bool,
    pending_high_surrogate: Option<u16>,
    active_window_prio: bool,
    destroy_requested: bool,
    urgent_frame: bool,
    last_slider_vol: Option<u8>,
    was_recording: bool,
    pending_record_release_vk: Option<u32>,
}

impl Win32WmCtx {
    fn take_recording_change(&mut self) -> Option<bool> {
        let now = self.pending_record_release_vk.is_some()
            || self
                .shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recording_hotkey
                .is_some();
        if now != self.was_recording {
            self.was_recording = now;
            self.shared
                .recording_bypass_active
                .store(now, Ordering::Release);
            Some(now)
        } else {
            None
        }
    }
    /// Marks the window dirty for the DWM-VSync interactive loop (`PeekMessageW` + `DwmFlush`).
    /// Eliminates Windows `SetTimer(14 ms)` 15.625 ms tick quantization (~30 FPS cap) so pan &
    /// zoom run at native monitor refresh (locked 60 Hz / 120 Hz / 144 Hz) and 0% CPU when idle.
    fn request_frame(&mut self, hwnd: HWND, interactive: bool) {
        if !self.window_ready || !self.shared.open.load(Ordering::Acquire) {
            return;
        }
        self.frame_dirty = true;
        if interactive {
            self.interactive_until = Some(Instant::now() + Duration::from_millis(HQ_SETTLE_MS as u64));
            self.hq_settle_armed = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_ID_HQ_SETTLE, HQ_SETTLE_MS, None);
            }
        }
    }

    fn is_dragging(&self) -> bool {
        self.shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dragging
    }

    fn start_zoom_anim(&mut self, hwnd: HWND, step: f64, anchor: (f32, f32)) {
        let cur_base = if self.zoom_anim_active {
            self.zoom_anim_target
        } else {
            self.shared
                .ui
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .camera
                .zoom
        };
        self.zoom_anim_target = (cur_base + step)
            .clamp(super::layout::WM_MIN_ZOOM, super::layout::WM_MAX_ZOOM);
        self.zoom_anim_anchor = anchor;
        if !self.zoom_anim_active {
            self.zoom_anim_active = true;
            self.zoom_anim_last_tick = Instant::now();
        }
        self.request_frame(hwnd, true);
    }

    /// Wall-clock-driven exponential zoom step (frame-rate independent across 60/120/144/240 Hz).
    fn step_zoom_anim(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.zoom_anim_last_tick)
            .as_secs_f64()
            .clamp(0.002, 0.05);
        self.zoom_anim_last_tick = now;
        let alpha = 1.0 - (-20.0 * dt).exp();
        let done = {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let diff = self.zoom_anim_target - ui.camera.zoom;
            if diff.abs() < 0.0025 {
                ui.zoom_at(
                    self.logical_w,
                    self.logical_h,
                    self.dpi_scale,
                    self.zoom_anim_anchor.0,
                    self.zoom_anim_anchor.1,
                    diff,
                );
                true
            } else {
                ui.zoom_at(
                    self.logical_w,
                    self.logical_h,
                    self.dpi_scale,
                    self.zoom_anim_anchor.0,
                    self.zoom_anim_anchor.1,
                    diff * alpha,
                );
                false
            }
        };
        if done {
            self.zoom_anim_active = false;
            self.interactive_until = None;
            self.frame_dirty = true;
        } else {
            self.request_frame(hwnd, true);
        }
    }

    fn step_player_motion(&mut self) {
        let now = Instant::now();
        let dt = self
            .motion
            .last_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f64().clamp(0.002, 0.05))
            .unwrap_or(1.0 / 60.0);
        self.motion.last_tick = Some(now);

        let pose = self
            .shared
            .live_pose
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((tx, ty)) = pose.pos else {
            self.motion_animating = false;
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.player_gliding = false;
            ui.live_pose_override = Some(pose);
            return;
        };
        let scale = {
            let ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            (2f64.powf(ui.camera.zoom) * f64::from(self.dpi_scale.max(0.5))).max(0.1)
        };
        let (rx, ry, body, cam_d, animating) = self.motion.step(
            pose.map_id,
            tx,
            ty,
            pose.body_deg,
            pose.cam_deg,
            scale,
            dt,
        );
        let viewed_map_id = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .viewed_map_id;
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.smooth_player = Some((pose.map_id, rx, ry, body, cam_d));
            ui.live_pose_override = Some(pose.clone());
            ui.player_gliding = animating;
            if ui.follow_player && !ui.dragging && viewed_map_id == pose.map_id {
                ui.camera.center_wx = rx;
                ui.camera.center_wy = ry;
            }
        }
        self.motion_animating = animating;
        if !animating {
            self.motion.last_tick = None;
        }
        self.frame_dirty = true;
    }

    /// Presents `DibSurface` directly onto the window client DC and validates the client rect
    /// (avoids an extra `InvalidateRect` + `WM_PAINT` roundtrip per frame).
    fn present_immediate(&self, hwnd: HWND) {
        if let Some(ref dib) = self.dib {
            unsafe {
                let hdc = GetDC(Some(hwnd));
                if !hdc.is_invalid() {
                    if let Some((rx, ry, rw, rh)) = self.last_dirty_rect_px {
                        dib.blit_rect_to(hdc, rx, ry, rw, rh);
                    } else {
                        dib.blit_to(hdc);
                    }
                    let _ = ReleaseDC(Some(hwnd), hdc);
                    let _ = ValidateRect(Some(hwnd), None);
                }
            }
        }
    }

    fn flush_pending_hover(&mut self, hwnd: HWND) {
        let Some((lx, ly)) = self.pending_hover_pos.take() else {
            return;
        };
        let drag_dirty = {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.dragging.then(|| ui.apply_drag(lx, ly, self.dpi_scale))
        };
        if let Some(dirty) = drag_dirty {
            if dirty {
                self.request_frame(hwnd, true);
            }
            return;
        }
        // Acquire each mutex independently (never nest `ui`, `hits`, `snapshot`, `visible_pins_screen`).
        let hov = {
            let hits = self.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
            hit_test_world_map(&hits, lx, ly)
        };
        let cam_opt = {
            let ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            if !ui.is_over_panel(lx, ly, self.logical_w, self.logical_h)
                && matches!(
                    hov,
                    None | Some(WorldMapHitTarget::CanvasEmpty) | Some(WorldMapHitTarget::PinHit(_))
                )
            {
                Some(ui.canvas_camera(self.logical_w, self.logical_h, self.dpi_scale))
            } else {
                None
            }
        };
        let hov_pin = if let Some(cam) = cam_opt {
            let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
            let vis = self
                .shared
                .visible_pins_screen
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            hit_test_screen_pin_or_target(&vis, &snap, &cam, lx, ly)
        } else {
            None
        };
        fn clean_hover(x: &Option<WorldMapHitTarget>) -> Option<&WorldMapHitTarget> {
            match x {
                Some(WorldMapHitTarget::CanvasEmpty) | None => None,
                Some(other) => Some(other),
            }
        }
        let dirty = {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            if ui.dragging {
                false
            } else {
                let t_changed = clean_hover(&hov) != clean_hover(&ui.hovered_target);
                let p_changed = hov_pin != ui.hovered_pin_id;
                ui.hovered_target = hov;
                ui.hovered_pin_id = hov_pin;
                t_changed || p_changed
            }
        };
        if dirty {
            self.request_frame(hwnd, false);
        }
    }

    /// Synchronously decodes disk-cached icons for the first 24 sidebar categories (strict 14 ms
    /// budget, zero network wait) and queues the next 64 onto background decoders so opening the
    /// World Map or switching maps displays real HoYoLAB icons on Frame 1 instead of `T S V A`.
    fn prewarm_sidebar_icons(&mut self, snap: &WorldMapSnapshot) {
        let total_items: usize = snap.groups.iter().map(|g| g.items.len()).sum();
        if total_items == 0 {
            return;
        }
        let key = (snap.viewed_map_id, total_items);
        if self.last_prewarmed_key == key {
            return;
        }
        self.last_prewarmed_key = key;

        let map_id = snap.viewed_map_id;
        let icon_gen = self.shared.assets.icon_generation();
        let tx_opt = self
            .shared
            .decode_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let t0 = Instant::now();
        let mut sync_decoded = 0usize;
        let mut queued = 0usize;
        for grp in &snap.groups {
            for it in &grp.items {
                if it.label_id == 0 {
                    continue;
                }
                let ik = IconKey::Label(map_id, it.label_id as i32);
                let already = self
                    .shared
                    .bank
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .icons
                    .contains(&ik);
                if already {
                    continue;
                }
                if sync_decoded < 24 && t0.elapsed() < Duration::from_millis(14) {
                    if let Some(bytes) = self
                        .shared
                        .assets
                        .get_icon_bytes_or_request(map_id, it.label_id as i32)
                    {
                        if let Some(pm) = decode_circular_category_icon(&bytes) {
                            self.shared
                                .bank
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert_icon(ik, pm);
                            sync_decoded += 1;
                        }
                    } else {
                        // Async CDN fetch was just enqueued by `get_icon_bytes_or_request`.
                        self.had_missing_assets = true;
                    }
                } else if queued < 64 {
                    if let Some(ref tx) = tx_opt {
                        let mut b = self.shared.bank.lock().unwrap_or_else(|e| e.into_inner());
                        if b.pending_icons.insert(ik.clone()) {
                            if tx.try_send(WmDecodeReq::Icon(ik.clone(), icon_gen)).is_ok() {
                                queued += 1;
                            } else {
                                b.pending_icons.remove(&ik);
                            }
                        }
                    }
                } else {
                    return;
                }
            }
        }
    }

    fn sync_toast_timer(&mut self, hwnd: HWND) {
        let has_toast = self
            .shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_toast()
            .is_some();
        if has_toast && !self.toast_timer_armed {
            self.toast_timer_armed = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_ID_TOAST_CLEAR, TOAST_CHECK_MS, None);
            }
        } else if !has_toast && self.toast_timer_armed {
            self.toast_timer_armed = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID_TOAST_CLEAR);
            }
        }
    }

    fn sync_asset_watch_timer(&mut self, hwnd: HWND) {
        if self.had_missing_assets {
            if !self.asset_watch_active {
                self.asset_watch_active = true;
                self.asset_watch_last_progress = Instant::now();
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_ID_ASSET_WATCH, ASSET_WATCH_INTERVAL_MS, None);
                }
            }
        } else if self.asset_watch_active {
            self.asset_watch_active = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID_ASSET_WATCH);
            }
        }
    }

    fn stop_timers(&mut self, hwnd: HWND) {
        if self.asset_watch_active {
            self.asset_watch_active = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID_ASSET_WATCH);
            }
        }
        if self.hq_settle_armed {
            self.hq_settle_armed = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID_HQ_SETTLE);
            }
        }
        self.zoom_anim_active = false;
        if self.toast_timer_armed {
            self.toast_timer_armed = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID_TOAST_CLEAR);
            }
        }
    }

    fn repaint(&mut self) {
        if !self.shared.open.load(Ordering::Acquire) {
            return;
        }
        let snap = Arc::clone(&self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
        self.prewarm_sidebar_icons(&snap);
        let tgen_before = self.shared.assets.tile_generation();
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
        ui.assets_loading = self.had_missing_assets;
        ui.skip_pin_hits = true;
        ui.fast_interactive = self.is_resizing
            || self
                .interactive_until
                .is_some_and(|until| Instant::now() < until);
        let icon_gen = self.shared.assets.icon_generation();
        let tx_opt = self
            .shared
            .decode_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Queue PinDetail guide image decode onto background worker (never block UI thread).
        if let Some(ref det) = snap.selected_pin_detail
            && let Some(ref bytes) = det.guide_image_bytes
        {
            let mut b = self.shared.bank.lock().unwrap_or_else(|e| e.into_inner());
            let cached_ok = b
                .guide_image
                .as_ref()
                .is_some_and(|(p, l, _)| p == &det.pin_id && *l == bytes.len());
            let pending_ok = b
                .pending_guide_key
                .as_ref()
                .is_some_and(|(p, l)| p == &det.pin_id && *l == bytes.len());
            if !cached_ok
                && !pending_ok
                && let Some(ref tx) = tx_opt
            {
                b.pending_guide_key = Some((det.pin_id.clone(), bytes.len()));
                if tx
                    .try_send(WmDecodeReq::GuideImg(
                        det.pin_id.clone(),
                        bytes.len(),
                        Arc::clone(bytes),
                    ))
                    .is_err()
                {
                    b.pending_guide_key = None;
                }
            }
        }
        let bank_ref = &self.shared.bank;
        let any_missing = std::cell::Cell::new(false);
        let mut on_tile = |tz: i32, tx_i: i32, ty_i: i32| {
            any_missing.set(true);
            let Some(ref tx) = tx_opt else { return };
            let k = (snap.viewed_map_id, tz, tx_i, ty_i);
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            if !b.contains_tile(&k)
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
            if !recent_miss && !b.icons.contains(&key) {
                any_missing.set(true);
                let Some(ref tx) = tx_opt else { return };
                if b.pending_icons.insert(key.clone())
                    && tx.try_send(WmDecodeReq::Icon(key.clone(), icon_gen)).is_err()
                {
                    b.pending_icons.remove(&key);
                }
            }
        };
        let mut on_ui = |kind: MarkerUiKind| {
            let mut b = bank_ref.lock().unwrap_or_else(|e| e.into_inner());
            if !b.ui_sprites.contains_key(&kind)
                && b.ui_miss_gen.get(&kind).copied() != Some(icon_gen)
            {
                any_missing.set(true);
                let Some(ref tx) = tx_opt else { return };
                if b.pending_ui.insert(kind)
                    && tx.try_send(WmDecodeReq::UiSprite(kind, icon_gen)).is_err()
                {
                    b.pending_ui.remove(&kind);
                }
            }
        };
        let mut on_ug = |mid: i32, gid: i32, fid: i32| {
            any_missing.set(true);
            let Some(ref tx) = tx_opt else { return };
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
            let missing_now = any_missing.get() || out.has_missing_tiles;
            self.had_missing_assets = missing_now;
            self.last_tile_gen = tgen_before;
            self.shared.apply_computed_layout(
                out.paint_ms,
                out.sidebar_max_scroll_y,
                out.group_rail_max_scroll_y,
                out.active_rail_max_scroll_y,
                out.drawer_max_scroll_y,
                out.slider_track_logical,
                out.ime_anchor_logical,
                missing_now,
            );
            if !out.hits_preserved {
                *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;
                if out.vis_pins_skipped {
                    self.shared
                        .visible_pins_screen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear();
                } else {
                    *self
                        .shared
                        .visible_pins_screen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = out.visible_pins_screen;
                }
            }
            let pw = out.pixmap.width();
            let ph = out.pixmap.height();
            let size_changed = self.dib.as_ref().is_none_or(|d| d.w != pw || d.h != ph);
            if size_changed {
                self.dib = DibSurface::new(pw, ph);
            }
            if let Some(ref mut dib) = self.dib {
                if !size_changed && let Some((rx, ry, rw, rh)) = out.dirty_rect_px {
                    dib.write_rect_from_rgba_premul(out.pixmap.data(), rx, ry, rw, rh);
                    self.last_dirty_rect_px = Some((rx, ry, rw, rh));
                } else {
                    dib.write_from_rgba_premul(out.pixmap.data());
                    self.last_dirty_rect_px = None;
                }
            }
            self.ewma_paint_ms = self.ewma_paint_ms * 0.75 + f64::from(out.paint_ms).min(25.0) * 0.25;
            let dib_bytes = self.dib.as_ref().map_or(0, DibSurface::byte_len);
            // Return main_pixmap to cache for zero-alloc reuse on next frame.
            self.wm_cache.main_pixmap = Some(out.pixmap);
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
            p.surface_bytes = dib_bytes.saturating_add(self.theme.approx_bytes());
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
            let cap_u16 = (byte_len as usize).div_ceil(2);
            let mut buf = vec![0u16; cap_u16];
            let got = ImmGetCompositionStringW(
                himc,
                IME_COMPOSITION_STRING(which),
                Some(buf.as_mut_ptr() as *mut _),
                (buf.len() * 2) as u32,
            );
            if got > 0 {
                let got_u16 = ((got as usize) / 2).min(buf.len());
                buf.truncate(got_u16);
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

fn write_clipboard_unicode_text(hwnd: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(u_format: u32, hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut std::ffi::c_void;
        fn GlobalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut u16;
        fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len().saturating_mul(2);
    unsafe {
        if OpenClipboard(hwnd.0) == 0 {
            return false;
        }
        let mut ok = false;
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                if !SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                    ok = true;
                } else {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

fn read_clipboard_unicode_text(hwnd: HWND) -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsClipboardFormatAvailable(u_format: u32) -> i32;
        fn OpenClipboard(hwnd_new_owner: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(u_format: u32) -> *mut std::ffi::c_void;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalSize(hmem: *mut std::ffi::c_void) -> usize;
        fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut u16;
        fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
    }
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(hwnd.0) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if handle.is_null() {
            None
        } else {
            let max_u16 = (GlobalSize(handle) / 2).min(4_096);
            let ptr = GlobalLock(handle);
            if ptr.is_null() || max_u16 == 0 {
                if !ptr.is_null() {
                    let _ = GlobalUnlock(handle);
                }
                None
            } else {
                let mut len = 0usize;
                while len < max_u16 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(handle);
                Some(text)
            }
        };
        let _ = CloseClipboard();
        result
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
        0x60..=0x69 => format!("numpad{}", vk - 0x60),
        0xC0 => "`".to_owned(),
        0xBD => "-".to_owned(),
        0xBB => "=".to_owned(),
        0xDB => "[".to_owned(),
        0xDD => "]".to_owned(),
        0xDC => "\\".to_owned(),
        0xBA => ";".to_owned(),
        0xDE => "'".to_owned(),
        0xBC => ",".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0x20 => "space".to_owned(),
        0x2D => "insert".to_owned(),
        0x2E => "delete".to_owned(),
        0x24 => "home".to_owned(),
        0x23 => "end".to_owned(),
        0x21 => "pageup".to_owned(),
        0x22 => "pagedown".to_owned(),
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

fn wm_wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        if lparam.0 != 0 {
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Win32WmCtx>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `RefCell<Win32WmCtx>` outlives every message up through `WM_NCDESTROY`, where
    // `GWLP_USERDATA` is zeroed before `run_win32_loop` drops the `Box`.
    let cell = unsafe { &*ptr };

    match msg {
        WM_APP_WM_REFRESH => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.urgent_frame = true;
                ctx.request_frame(hwnd, false);
            }
            LRESULT(0)
        }
        WM_APP_WM_PLAYER_POSE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.shared.pose_wake_pending.store(false, Ordering::Release);
                if ctx.shared.pose_urgent.swap(false, Ordering::AcqRel) {
                    ctx.urgent_frame = true;
                }
                if !unsafe { IsIconic(hwnd).as_bool() } {
                    ctx.motion_animating = true;
                    ctx.frame_dirty = true;
                }
            }
            LRESULT(0)
        }
        WM_APP_WM_ASSET_READY => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.shared.asset_wake_pending.store(false, Ordering::Release);
                ctx.urgent_frame = true;
                ctx.request_frame(hwnd, false);
            }
            LRESULT(0)
        }
        WM_APP_WM_BRING_TO_FRONT => {
            focus_world_map_above_game(hwnd);
            LRESULT(0)
        }
        WM_APP_WM_CAPTURE_PNG => {
            if let Ok(ctx) = cell.try_borrow() {
                let png = ctx.dib.as_ref().and_then(DibSurface::encode_png);
                if let Some(reply) = ctx
                    .shared
                    .capture_png_req
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = reply.send(png);
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            let rec_off = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                if ctx.active_window_prio != active {
                    ctx.active_window_prio = active;
                    gh_core::apply_worker_priority(if active {
                        gh_core::WorkerPriority::Normal
                    } else {
                        gh_core::WorkerPriority::BelowNormal
                    });
                }
                if active {
                    ctx.urgent_frame = true;
                    ctx.request_frame(hwnd, false);
                    None
                } else {
                    ctx.pending_record_release_vk = None;
                    let had_rec = ctx
                        .shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey
                        .take()
                        .is_some();
                    let rec_change = ctx
                        .take_recording_change()
                        .map(|on| (Arc::clone(&ctx.shared), on));
                    if had_rec {
                        ctx.request_frame(hwnd, false);
                    }
                    rec_change
                }
            });
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ENTERSIZEMOVE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.is_resizing = true;
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.is_resizing = false;
                ctx.interactive_until = None;
                ctx.request_frame(hwnd, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let id = wparam.0;
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                if id == TIMER_ID_HQ_SETTLE {
                    ctx.hq_settle_armed = false;
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ID_HQ_SETTLE);
                    }
                    ctx.interactive_until = None;
                    ctx.frame_dirty = true;
                } else if id == TIMER_ID_TOAST_CLEAR {
                    let changed = ctx
                        .shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear_expired_toast();
                    ctx.sync_toast_timer(hwnd);
                    if changed {
                        ctx.request_frame(hwnd, false);
                    }
                } else if id == TIMER_ID_ASSET_WATCH {
                    let tgen = ctx.shared.assets.tile_generation();
                    let igen = ctx.shared.assets.icon_generation();
                    if tgen != ctx.last_tile_gen || igen != ctx.last_icon_gen {
                        ctx.last_tile_gen = tgen;
                        ctx.last_icon_gen = igen;
                        ctx.asset_watch_last_progress = Instant::now();
                        ctx.urgent_frame = true;
                        ctx.request_frame(hwnd, false);
                    } else if !ctx.had_missing_assets
                        || ctx.asset_watch_last_progress.elapsed() >= ASSET_WATCH_IDLE_TIMEOUT
                    {
                        ctx.asset_watch_active = false;
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ID_ASSET_WATCH);
                        }
                        if ctx.had_missing_assets {
                            ctx.had_missing_assets = false;
                            ctx.request_frame(hwnd, false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_WM_CLOSE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.stop_timers(hwnd);
                save_window_rect(hwnd, &ctx.shared);
                ctx.shared.open.store(false, Ordering::Release);
                ctx.destroy_requested = true;
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let shared_opt = cell.try_borrow_mut().ok().map(|mut ctx| {
                ctx.stop_timers(hwnd);
                save_window_rect(hwnd, &ctx.shared);
                ctx.shared.open.store(false, Ordering::Release);
                ctx.destroy_requested = true;
                Arc::clone(&ctx.shared)
            });
            // Destroy HWND BEFORE emitting `Closed` so a rapid reopen never has its new HWND cleared.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            if let Some(shared) = shared_opt {
                shared.emit(WorldMapAction::Closed);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let rec_off = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                ctx.destroy_requested = true;
                ctx.stop_timers(hwnd);
                save_window_rect(hwnd, &ctx.shared);
                ctx.shared.open.store(false, Ordering::Release);
                ctx.shared.hwnd.store(0, Ordering::Release);
                ctx.shared.notify_hwnd(None);
                ctx.pending_record_release_vk = None;
                ctx.shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recording_hotkey = None;
                let rec_change = ctx
                    .take_recording_change()
                    .map(|on| (Arc::clone(&ctx.shared), on));
                if let Some(reply) = ctx
                    .shared
                    .capture_png_req
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = reply.send(None);
                }
                ctx.dib = None;
                ctx.wm_cache.clear();
                rec_change
            });
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_KILLFOCUS => {
            let (commit_vol, rec_off) = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    let was_slider = {
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        let s = ui.active_slider_drag;
                        ui.active_slider_drag = false;
                        ui.dragging = false;
                        ui.drag_moved = false;
                        if msg == WM_KILLFOCUS {
                            ui.recording_hotkey = None;
                            ui.ime_composition.clear();
                        }
                        s
                    };
                    let rec_change = if msg == WM_KILLFOCUS {
                        ctx.pending_record_release_vk = None;
                        ctx.take_recording_change()
                            .map(|on| (Arc::clone(&ctx.shared), on))
                    } else {
                        None
                    };
                    let last_vol = ctx.last_slider_vol.take();
                    ctx.pending_high_surrogate = None;
                    if msg == WM_KILLFOCUS {
                        ctx.request_frame(hwnd, false);
                    }
                    let vol_act = if was_slider {
                        last_vol.map(|v| {
                            (
                                Arc::clone(&ctx.shared),
                                WorldMapAction::SetAudioVolume(i32::from(v)),
                            )
                        })
                    } else {
                        None
                    };
                    (vol_act, rec_change)
                })
                .unwrap_or((None, None));
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            if let Some((shared, action)) = commit_vol {
                shared.emit(action);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.tracking_mouse_leave = false;
                ctx.pending_hover_pos = None;
                let changed = {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    let c = ui.hovered_target.is_some() || ui.hovered_pin_id.is_some();
                    ui.hovered_target = None;
                    ui.hovered_pin_id = None;
                    c
                };
                if changed {
                    ctx.request_frame(hwnd, false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT
                && let Ok(ctx) = cell.try_borrow()
            {
                let cursor_id = {
                    let ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    let over_canvas = matches!(
                        ui.hovered_target,
                        None | Some(WorldMapHitTarget::CanvasEmpty) | Some(WorldMapHitTarget::PinHit(_))
                    );
                    if ui.manual_pick_mode && over_canvas {
                        IDC_CROSS
                    } else if ui.dragging {
                        IDC_SIZEALL
                    } else if matches!(
                        ui.hovered_target,
                        Some(
                            WorldMapHitTarget::FocusSearch
                                | WorldMapHitTarget::FocusRouteSearch
                                | WorldMapHitTarget::FocusRouteSectionSearch
                                | WorldMapHitTarget::FocusRouteShareUrl
                                | WorldMapHitTarget::FocusDiagNote
                        )
                    ) {
                        IDC_IBEAM
                    } else if ui.hovered_pin_id.is_some()
                        || matches!(
                            ui.hovered_target,
                            Some(ref t) if !matches!(t, WorldMapHitTarget::CanvasEmpty | WorldMapHitTarget::PanelBlocker)
                        )
                    {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    }
                };
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(cur));
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOVE => {
            if let Ok(ctx) = cell.try_borrow() {
                save_window_rect(hwnd, &ctx.shared);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            if lparam.0 != 0
                && let Ok(ctx) = cell.try_borrow()
            {
                let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let dpi = ctx.dpi_scale.max(1.0);
                mmi.ptMinTrackSize.x = (MIN_WM_W * dpi).round() as i32;
                mmi.ptMinTrackSize.y = (MIN_WM_H * dpi).round() as i32;
                mmi.ptMaxTrackSize.x = MAX_WM_PHYS_W as i32;
                mmi.ptMaxTrackSize.y = MAX_WM_PHYS_H as i32;
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize {
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.frame_dirty = false;
                }
                return LRESULT(0);
            }
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let mut rc = RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    let w = (rc.right - rc.left).max(1) as f32;
                    let h = (rc.bottom - rc.top).max(1) as f32;
                    ctx.logical_w = (w / ctx.dpi_scale).max(MIN_WM_W * 0.5);
                    ctx.logical_h = (h / ctx.dpi_scale).max(MIN_WM_H * 0.5);
                    *ctx.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner()) =
                        (ctx.logical_w, ctx.logical_h);
                    if ctx.window_ready {
                        let resizing = ctx.is_resizing;
                        ctx.request_frame(hwnd, resizing);
                        ctx.invalidate(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            let dpi_scale = (new_dpi / 96.0).clamp(0.75, 2.5);
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.dpi_scale = dpi_scale;
                *ctx.shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner()) = dpi_scale;
                ctx.shared
                    .dpi_scale_q
                    .store((dpi_scale * 100.0).round() as u32, Ordering::Release);
            }
            if lparam.0 != 0 {
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        (suggested.right - suggested.left).max(200),
                        (suggested.bottom - suggested.top).max(200),
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                    );
                }
            }
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let mut rc = RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    let w = (rc.right - rc.left).max(1) as f32;
                    let h = (rc.bottom - rc.top).max(1) as f32;
                    ctx.logical_w = (w / ctx.dpi_scale).max(MIN_WM_W * 0.5);
                    ctx.logical_h = (h / ctx.dpi_scale).max(MIN_WM_H * 0.5);
                    *ctx.shared.logical_size.lock().unwrap_or_else(|e| e.into_inner()) =
                        (ctx.logical_w, ctx.logical_h);
                }
                ctx.request_frame(hwnd, false);
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = lparam_xy(lparam);
            enum PressOutcome {
                None {
                    capture: bool,
                    rec: Option<(Arc<SharedWmState>, bool)>,
                },
                Close(Arc<SharedWmState>, Option<bool>),
                Emit(Arc<SharedWmState>, WorldMapAction, bool, Option<bool>),
            }
            let outcome = cell.try_borrow_mut().ok().map(|mut ctx| {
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
                    let closed_popup = ui.context_menu.take().is_some()
                        || std::mem::take(&mut ui.region_picker_open)
                        || std::mem::take(&mut ui.route_reset_menu_open)
                        || std::mem::take(&mut ui.lang_menu_open);
                    if closed_popup {
                        ui.recording_hotkey = None;
                        drop(ui);
                        ctx.pending_record_release_vk = None;
                        let rec = ctx
                            .take_recording_change()
                            .map(|on| (Arc::clone(&ctx.shared), on));
                        ctx.request_frame(hwnd, false);
                        return PressOutcome::None {
                            capture: false,
                            rec,
                        };
                    }
                    ui.dragging = true;
                    ui.drag_moved = false;
                    ui.drag_origin_px = (lx, ly);
                    ui.drag_origin_world = (ui.camera.center_wx, ui.camera.center_wy);
                    ui.blur_input();
                    ui.recording_hotkey = None;
                    ui.reset_confirms();
                    drop(ui);
                    ctx.pending_record_release_vk = None;
                    let rec = ctx
                        .take_recording_change()
                        .map(|on| (Arc::clone(&ctx.shared), on));
                    // Defer SetCapture until after `cell` borrow drops so re-entrant WM_CAPTURECHANGED cannot conflict.
                    PressOutcome::None { capture: true, rec }
                } else if let Some(target) = hit {
                    if matches!(target, WorldMapHitTarget::ZoomIn | WorldMapHitTarget::ZoomOut) {
                        let step = if matches!(target, WorldMapHitTarget::ZoomIn) {
                            WM_ZOOM_STEP
                        } else {
                            -WM_ZOOM_STEP
                        };
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        ui.context_menu = None;
                        ui.region_picker_open = false;
                        ui.route_reset_menu_open = false;
                        ui.lang_menu_open = false;
                        ui.recording_hotkey = None;
                        drop(ui);
                        ctx.pending_record_release_vk = None;
                        let rec = ctx
                            .take_recording_change()
                            .map(|on| (Arc::clone(&ctx.shared), on));
                        let center = (ctx.logical_w * 0.5, ctx.logical_h * 0.5);
                        ctx.start_zoom_anim(hwnd, step, center);
                        return PressOutcome::None {
                            capture: false,
                            rec,
                        };
                    }
                    let is_slider = matches!(target, WorldMapHitTarget::VolumeSlider);
                    let (action, slider_vol) = {
                        let snap = Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        let act = ui.apply_hit(target, &snap);
                        if is_slider
                            && let Some((sx, sw)) = ui.slider_track_logical
                            && sw > 1.0
                        {
                            let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                            let vol = (pct * 100.0).round().clamp(0.0, 100.0) as u8;
                            (
                                Some(WorldMapAction::PreviewAudioVolume(i32::from(vol))),
                                Some(vol),
                            )
                        } else {
                            (act, None)
                        }
                    };
                    if let Some(vol) = slider_vol {
                        ctx.last_slider_vol = Some(vol);
                    }
                    ctx.pending_record_release_vk = None;
                    let rec = ctx.take_recording_change();
                    if let Some(a) = action {
                        if matches!(a, WorldMapAction::Closed) {
                            ctx.shared.open.store(false, Ordering::Release);
                            ctx.destroy_requested = true;
                            return PressOutcome::Close(Arc::clone(&ctx.shared), rec);
                        }
                        return PressOutcome::Emit(Arc::clone(&ctx.shared), a, is_slider, rec);
                    }
                    ctx.sync_toast_timer(hwnd);
                    ctx.request_frame(hwnd, false);
                    PressOutcome::None {
                        capture: is_slider,
                        rec: rec.map(|on| (Arc::clone(&ctx.shared), on)),
                    }
                } else {
                    PressOutcome::None {
                        capture: false,
                        rec: None,
                    }
                }
            });
            match outcome {
                Some(PressOutcome::None { capture, rec }) => {
                    if capture {
                        unsafe {
                            let _ = SetCapture(hwnd);
                        }
                    }
                    if let Some((shared, on)) = rec {
                        shared.emit(WorldMapAction::SetRecordingHotkey(on));
                    }
                }
                Some(PressOutcome::Close(shared, rec)) => {
                    if let Some(on) = rec {
                        shared.emit(WorldMapAction::SetRecordingHotkey(on));
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    shared.emit(WorldMapAction::Closed);
                }
                Some(PressOutcome::Emit(shared, action, capture, rec)) => {
                    if capture {
                        unsafe {
                            let _ = SetCapture(hwnd);
                        }
                    }
                    if let Some(on) = rec {
                        shared.emit(WorldMapAction::SetRecordingHotkey(on));
                    }
                    shared.emit(action);
                    if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.sync_toast_timer(hwnd);
                        ctx.request_frame(hwnd, false);
                    }
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (px, py) = lparam_xy(lparam);
            let emit_preview = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                if !ctx.tracking_mouse_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    ctx.tracking_mouse_leave = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
                }
                let lx = px as f32 / ctx.dpi_scale;
                let ly = py as f32 / ctx.dpi_scale;
                let (dragging_slider, dragging_map, track) = {
                    let ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    (ui.active_slider_drag, ui.dragging, ui.slider_track_logical)
                };
                if dragging_slider {
                    if let Some((sx, sw)) = track
                        && sw > 1.0
                    {
                        let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                        let vol = (pct * 100.0).round().clamp(0.0, 100.0) as u8;
                        if ctx.last_slider_vol == Some(vol) {
                            return None;
                        }
                        ctx.last_slider_vol = Some(vol);
                        return Some((
                            Arc::clone(&ctx.shared),
                            WorldMapAction::PreviewAudioVolume(i32::from(vol)),
                        ));
                    }
                    return None;
                }
                ctx.last_slider_vol = None;
                if dragging_map {
                    let dirty = ctx
                        .shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .apply_drag(lx, ly, ctx.dpi_scale);
                    if dirty {
                        ctx.request_frame(hwnd, true);
                    }
                } else {
                    // Coalesce 1000 Hz pointer hover checks: run once per frame after message drain.
                    ctx.pending_hover_pos = Some((lx, ly));
                }
                None
            });
            if let Some((shared, action)) = emit_preview {
                shared.emit(action);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = lparam_xy(lparam);
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            let mut need_release = false;
            let emit_opt = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                let lx = px as f32 / ctx.dpi_scale;
                let ly = py as f32 / ctx.dpi_scale;
                let (was_slider, slider_track, was_drag, moved, manual_pick, lock_floor) = {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    let s = ui.active_slider_drag;
                    ui.active_slider_drag = false;
                    let tr = ui.slider_track_logical;
                    let res = (s, tr, ui.dragging, ui.drag_moved, ui.manual_pick_mode, ui.manual_lock_floor);
                    ui.dragging = false;
                    ui.drag_moved = false;
                    res
                };
                need_release = was_slider || was_drag;
                if was_slider
                    && let Some((sx, sw)) = slider_track
                    && sw > 1.0
                {
                    let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                    let vol = (pct * 100.0).round() as i32;
                    ctx.last_slider_vol = None;
                    return Some((
                        Arc::clone(&ctx.shared),
                        WorldMapAction::SetAudioVolume(vol),
                    ));
                }
                if was_slider {
                    if let Some(vol) = ctx.last_slider_vol.take() {
                        return Some((
                            Arc::clone(&ctx.shared),
                            WorldMapAction::SetAudioVolume(i32::from(vol)),
                        ));
                    }
                    return None;
                }
                if was_drag && !moved {
                    let snap = Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                    let action = if manual_pick || shift_down {
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        let cam = ui.canvas_camera(ctx.logical_w, ctx.logical_h, ctx.dpi_scale);
                        let (wx, wy) = cam.px_to_world(lx * ctx.dpi_scale, ly * ctx.dpi_scale);
                        ui.manual_pick_mode = false;
                        Some(WorldMapAction::SetManualLocation {
                            map_id: snap.viewed_map_id,
                            lat: wy,
                            lng: wx,
                            is_underground: ui.view_underground || ui.selected_floor_id.is_some(),
                            floor_id: ui.selected_floor_id,
                            lock_floor: lock_floor || ui.selected_floor_id.is_some(),
                        })
                    } else {
                        let cam = {
                            let ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                            ui.canvas_camera(ctx.logical_w, ctx.logical_h, ctx.dpi_scale)
                        };
                        let picked = {
                            let vis = ctx
                                .shared
                                .visible_pins_screen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            hit_test_screen_pin_or_target(&vis, &snap, &cam, lx, ly)
                        };
                        let tgt = picked
                            .map(WorldMapHitTarget::PinHit)
                            .unwrap_or(WorldMapHitTarget::CanvasEmpty);
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .apply_hit(tgt, &snap)
                    };
                    ctx.request_frame(hwnd, false);
                    return action.map(|a| (Arc::clone(&ctx.shared), a));
                }
                None
            });
            // ReleaseCapture AFTER reading/clearing state and dropping `cell` borrow so synchronous
            // WM_CAPTURECHANGED cannot wipe drag/slider state before we handle the release.
            if need_release {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if let Some((shared, action)) = emit_opt {
                shared.emit(action);
                if let Ok(mut ctx) = cell.try_borrow_mut() {
                    ctx.request_frame(hwnd, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (px, py) = lparam_xy(lparam);
            let (emit_opt, rec_off) = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    let lx = px as f32 / ctx.dpi_scale;
                    let ly = py as f32 / ctx.dpi_scale;
                    let hit = {
                        let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                        hit_test_world_map(&hits, lx, ly)
                    };
                    let rec_off = if !matches!(hit, Some(WorldMapHitTarget::RecordHotkey(_))) {
                        ctx.pending_record_release_vk = None;
                        let had_rec = ctx
                            .shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .recording_hotkey
                            .take()
                            .is_some();
                        let rc = ctx
                            .take_recording_change()
                            .map(|on| (Arc::clone(&ctx.shared), on));
                        if had_rec {
                            ctx.request_frame(hwnd, false);
                        }
                        rc
                    } else {
                        None
                    };
                    if !matches!(
                        hit,
                        None | Some(WorldMapHitTarget::CanvasEmpty)
                            | Some(WorldMapHitTarget::PinHit(_))
                    ) {
                        return (None, rec_off);
                    }
                    let snap =
                        Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                    let cam = {
                        let ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        ui.canvas_camera(ctx.logical_w, ctx.logical_h, ctx.dpi_scale)
                    };
                    let picked = {
                        let vis = ctx
                            .shared
                            .visible_pins_screen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        hit_test_screen_pin_or_target(&vis, &snap, &cam, lx, ly)
                            .map(|pid| (snap.viewed_map_id, pid))
                    };
                    let emit = if let Some((map_id, pin_id)) = picked {
                        ctx.request_frame(hwnd, false);
                        Some((
                            Arc::clone(&ctx.shared),
                            WorldMapAction::TogglePinLock { map_id, pin_id },
                        ))
                    } else {
                        ctx.start_zoom_anim(hwnd, WM_ZOOM_STEP, (lx, ly));
                        None
                    };
                    (emit, rec_off)
                })
                .unwrap_or((None, None));
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            if let Some((shared, action)) = emit_opt {
                shared.emit(action);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (px, py) = lparam_xy(lparam);
            let (emit_opt, rec_off) = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    ctx.pending_record_release_vk = None;
                    let had_rec = ctx
                        .shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey
                        .take()
                        .is_some();
                    let rec_off = ctx
                        .take_recording_change()
                        .map(|on| (Arc::clone(&ctx.shared), on));
                    if had_rec {
                        ctx.request_frame(hwnd, false);
                    }
                    let lx = px as f32 / ctx.dpi_scale;
                    let ly = py as f32 / ctx.dpi_scale;
                    let hit = {
                        let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                        hit_test_world_map(&hits, lx, ly)
                    };
                    if !matches!(
                        hit,
                        None | Some(WorldMapHitTarget::CanvasEmpty)
                            | Some(WorldMapHitTarget::PinHit(_))
                    ) {
                        return (None, rec_off);
                    }
                    let snap =
                        Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                    let cam = {
                        let ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        ui.canvas_camera(ctx.logical_w, ctx.logical_h, ctx.dpi_scale)
                    };
                    let hit_pin = {
                        let vis = ctx
                            .shared
                            .visible_pins_screen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        hit_test_screen_pin_or_target(&vis, &snap, &cam, lx, ly)
                    };
                    let picked = {
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(pid) = hit_pin {
                            ui.context_menu = None;
                            Some((snap.viewed_map_id, pid))
                        } else {
                            let (wx, wy) = cam.px_to_world(lx * ctx.dpi_scale, ly * ctx.dpi_scale);
                            ui.context_menu = Some(ContextMenuState {
                                lx,
                                ly,
                                world_wx: wx,
                                world_wy: wy,
                            });
                            None
                        }
                    };
                    ctx.request_frame(hwnd, false);
                    let emit = picked.map(|(map_id, pin_id)| {
                        (
                            Arc::clone(&ctx.shared),
                            WorldMapAction::TogglePinMark { map_id, pin_id },
                        )
                    });
                    (emit, rec_off)
                })
                .unwrap_or((None, None));
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            if let Some((shared, action)) = emit_opt {
                shared.emit(action);
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            let emit_opt = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                let rec = ctx
                    .shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recording_hotkey
                    .take();
                let action_key = rec?;
                let button = if msg == WM_MBUTTONDOWN {
                    "mbutton"
                } else {
                    let xbtn = ((wparam.0 >> 16) & 0xFFFF) as u16;
                    if xbtn == 1 { "mouse4" } else { "mouse5" }
                };
                let (ctrl, alt, shift) = unsafe {
                    (
                        GetKeyState(VK_CONTROL.0 as i32) < 0,
                        GetKeyState(VK_MENU.0 as i32) < 0,
                        GetKeyState(VK_SHIFT.0 as i32) < 0,
                    )
                };
                let mut parts: Vec<&str> = Vec::new();
                if ctrl { parts.push("ctrl"); }
                if alt { parts.push("alt"); }
                if shift { parts.push("shift"); }
                parts.push(button);
                ctx.pending_record_release_vk = None;
                let rec_off = ctx.take_recording_change();
                ctx.request_frame(hwnd, false);
                Some((
                    Arc::clone(&ctx.shared),
                    WorldMapAction::SetHotkey {
                        action: action_key,
                        binding: parts.join("+"),
                    },
                    rec_off,
                ))
            });
            if let Some((shared, action, rec_off)) = emit_opt {
                shared.emit(action);
                if let Some(on) = rec_off {
                    shared.emit(WorldMapAction::SetRecordingHotkey(on));
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (sx, sy) = lparam_xy(lparam);
            let mut pt = POINT { x: sx, y: sy };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let lx = pt.x as f32 / ctx.dpi_scale;
                let ly = pt.y as f32 / ctx.dpi_scale;
                let hit = {
                    let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                    hit_test_world_map(&hits, lx, ly)
                };
                let mut allow_map_zoom = false;
                let scrolled_panel = {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    ui.context_menu = None;
                    ui.region_picker_open = false;
                    ui.route_reset_menu_open = false;
                    ui.lang_menu_open = false;
                    let rail_x = if ui.sidebar_collapsed {
                        super::layout::SIDEBAR_MARGIN
                    } else {
                        super::layout::SIDEBAR_MARGIN + super::layout::SIDEBAR_W + 6.0
                    };
                    let over_rail = lx >= rail_x
                        && lx <= rail_x + 46.0
                        && ly >= super::layout::SIDEBAR_MARGIN + 52.0
                        && (ui.active_rail_max_scroll_y > 0.0
                            || matches!(hit, Some(WorldMapHitTarget::PanelBlocker) | Some(WorldMapHitTarget::ToggleFocusLabel(_))));
                    let over_group_rail = !ui.sidebar_collapsed
                        && (super::layout::SIDEBAR_MARGIN..=super::layout::SIDEBAR_MARGIN + 92.0)
                            .contains(&lx)
                        && ui.group_rail_max_scroll_y > 0.0;
                    if over_rail && ui.active_rail_max_scroll_y > 0.0 {
                        ui.scroll_active_rail_by(-delta * 0.45);
                        true
                    } else if over_group_rail {
                        ui.scroll_group_rail_by(-delta * 0.45);
                        true
                    } else if ui.sidebar_rect(ctx.logical_h).is_some_and(|r| r.contains(lx, ly)) {
                        ui.scroll_sidebar_by(-delta * 0.45);
                        true
                    } else if ui.drawer_rect(ctx.logical_w, ctx.logical_h).is_some_and(|r| r.contains(lx, ly)) {
                        ui.scroll_drawer_by(-delta * 0.45);
                        true
                    } else if matches!(
                        hit,
                        None | Some(WorldMapHitTarget::CanvasEmpty) | Some(WorldMapHitTarget::PinHit(_))
                    ) {
                        allow_map_zoom = true;
                        false
                    } else {
                        false
                    }
                };
                if scrolled_panel {
                    ctx.request_frame(hwnd, false);
                } else if allow_map_zoom && delta.abs() > 0.5 {
                    let step = WM_ZOOM_STEP * (f64::from(delta) / 120.0).clamp(-3.0, 3.0);
                    ctx.start_zoom_anim(hwnd, step, (lx, ly));
                }
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Ok(ctx) = cell.try_borrow() {
                ctx.update_ime_pos(hwnd);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_IME_COMPOSITION => {
            let flags = lparam.0 as u32;
            if let Ok(mut ctx) = cell.try_borrow_mut() {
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
                    ctx.request_frame(hwnd, false);
                }
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ime_composition
                    .clear();
                ctx.request_frame(hwnd, false);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SYSCHAR => {
            let swallow = cell.try_borrow().ok().is_some_and(|ctx| {
                ctx.pending_record_release_vk.is_some()
                    || ctx
                        .shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey
                        .is_some()
            });
            if swallow {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam.0 as u32;
            let (matched, rec_off) = cell
                .try_borrow_mut()
                .ok()
                .map(|mut ctx| {
                    if ctx.pending_record_release_vk == Some(vk) {
                        ctx.pending_record_release_vk = None;
                        let rec = ctx
                            .take_recording_change()
                            .map(|on| (Arc::clone(&ctx.shared), on));
                        (true, rec)
                    } else {
                        (false, None)
                    }
                })
                .unwrap_or((false, None));
            if let Some((shared, on)) = rec_off {
                shared.emit(WorldMapAction::SetRecordingHotkey(on));
            }
            if matched {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            let rec_emit = cell.try_borrow_mut().ok().and_then(|mut ctx| {
                let rec = ctx
                    .shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recording_hotkey
                    .clone();
                let Some(action_key) = rec else {
                    if ctx.pending_record_release_vk == Some(vk) {
                        return Some((None, None));
                    }
                    return None;
                };
                if vk == VK_ESCAPE.0 as u32 {
                    ctx.pending_record_release_vk = None;
                    ctx.shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey = None;
                    let rec_off = ctx
                        .take_recording_change()
                        .map(|on| (Arc::clone(&ctx.shared), on));
                    ctx.request_frame(hwnd, false);
                    return Some((None, rec_off));
                }
                if let Some(binding) = format_recorded_hotkey(vk) {
                    ctx.shared
                        .ui
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .recording_hotkey = None;
                    // Defer disabling global hotkey bypass until the recorded key is released
                    // so OS key auto-repeat cannot immediately fire the newly bound hotkey.
                    ctx.pending_record_release_vk = Some(vk);
                    ctx.request_frame(hwnd, false);
                    return Some((
                        Some((
                            Arc::clone(&ctx.shared),
                            WorldMapAction::SetHotkey {
                                action: action_key,
                                binding,
                            },
                        )),
                        None,
                    ));
                }
                Some((None, None))
            });
            if let Some((maybe_action, rec_off)) = rec_emit {
                if let Some((shared, action)) = maybe_action {
                    shared.emit(action);
                }
                if let Some((shared, on)) = rec_off {
                    shared.emit(WorldMapAction::SetRecordingHotkey(on));
                }
                return LRESULT(0);
            }
            if msg == WM_SYSKEYDOWN {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
            let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) < 0 };
            enum KeyOutcome {
                Handled,
                DefProc,
                Close(Arc<SharedWmState>),
                Emit(Arc<SharedWmState>, WorldMapAction),
            }
            let outcome = cell.try_borrow_mut().ok().map(|mut ctx| {
                if ctrl_down && !alt_down && vk == b'F' as u32 {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    ui.sidebar_collapsed = false;
                    ui.focus_field(InputField::SearchPins);
                    drop(ui);
                    ctx.request_frame(hwnd, false);
                    return KeyOutcome::Handled;
                }
                let focused_input = ctx
                    .shared
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .focused_input;
                if let Some(field) = focused_input {
                    if ctrl_down && !alt_down && vk == b'A' as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .select_all_focused();
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if ctrl_down && !alt_down && vk == b'C' as u32 {
                        let txt = ctx
                            .shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .focused_text()
                            .map(str::to_owned);
                        if let Some(t) = txt
                            && !t.is_empty()
                        {
                            let _ = write_clipboard_unicode_text(hwnd, &t);
                        }
                        return KeyOutcome::Handled;
                    }
                    if ctrl_down && !alt_down && vk == b'X' as u32 {
                        let txt = {
                            let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                            let t = ui.focused_text().map(str::to_owned);
                            ui.clear_focused_text();
                            t
                        };
                        if let Some(t) = txt
                            && !t.is_empty()
                        {
                            let _ = write_clipboard_unicode_text(hwnd, &t);
                        }
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if ctrl_down && !alt_down && vk == b'V' as u32 {
                        if let Some(clip) = read_clipboard_unicode_text(hwnd) {
                            ctx.shared
                                .ui
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .append_text(&clip);
                            ctx.request_frame(hwnd, false);
                        }
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_BACK.0 as u32 {
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        if ctrl_down {
                            ui.delete_word_back();
                        } else {
                            ui.backspace();
                        }
                        drop(ui);
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_DELETE.0 as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .delete_forward();
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_LEFT.0 as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .move_caret(-1);
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_RIGHT.0 as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .move_caret(1);
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_HOME.0 as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .move_caret_home();
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_END.0 as u32 {
                        ctx.shared
                            .ui
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .move_caret_end();
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    if vk == VK_RETURN.0 as u32 {
                        if field == InputField::DiagNote {
                            ctx.shared
                                .ui
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .append_text("\n");
                            ctx.request_frame(hwnd, false);
                            return KeyOutcome::Handled;
                        }
                        if matches!(field, InputField::RouteSearch | InputField::RouteShareUrl) {
                            let hit_tgt = if field == InputField::RouteShareUrl {
                                WorldMapHitTarget::ImportRouteShareUrl
                            } else {
                                WorldMapHitTarget::SubmitRouteSearch
                            };
                            let act = {
                                let snap = Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                                ui.apply_hit(hit_tgt, &snap)
                            };
                            ctx.request_frame(hwnd, false);
                            if let Some(a) = act {
                                return KeyOutcome::Emit(Arc::clone(&ctx.shared), a);
                            }
                            return KeyOutcome::Handled;
                        }
                    }
                    if vk == VK_ESCAPE.0 as u32 {
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        ui.blur_input();
                        ui.reset_confirms();
                        drop(ui);
                        ctx.request_frame(hwnd, false);
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::DefProc;
                }
                let vk16 = vk as u16;
                if vk16 == VK_OEM_PLUS.0 || vk16 == VK_ADD.0 {
                    let center = (ctx.logical_w * 0.5, ctx.logical_h * 0.5);
                    ctx.start_zoom_anim(hwnd, WM_ZOOM_STEP, center);
                    return KeyOutcome::Handled;
                }
                if vk16 == VK_OEM_MINUS.0 || vk16 == VK_SUBTRACT.0 {
                    let center = (ctx.logical_w * 0.5, ctx.logical_h * 0.5);
                    ctx.start_zoom_anim(hwnd, -WM_ZOOM_STEP, center);
                    return KeyOutcome::Handled;
                }
                if vk16 == VK_ESCAPE.0 {
                    let act = {
                        let snap = Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                        let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                        if ui.context_menu.take().is_some()
                            || std::mem::take(&mut ui.lang_menu_open)
                            || std::mem::take(&mut ui.region_picker_open)
                            || std::mem::take(&mut ui.route_reset_menu_open)
                            || std::mem::take(&mut ui.manual_pick_mode)
                        {
                            None
                        } else if ui.comm_preview_pack_key.is_some()
                            && matches!(ui.right_drawer, RightDrawerMode::Routes(RoutesDrawerTab::Community))
                        {
                            ui.comm_preview_pack_key = None;
                            ui.comm_preview_overrides.clear();
                            Some(WorldMapAction::CloseCommunityPreview)
                        } else if ui.quit_confirm_armed
                            || ui.reset_hk_confirm_armed
                            || ui.clear_route_confirm_armed
                            || ui.clear_pending_confirm_armed
                            || ui.delete_route_confirm.is_some()
                        {
                            ui.reset_confirms();
                            None
                        } else if !matches!(ui.right_drawer, RightDrawerMode::None) {
                            ui.apply_hit(WorldMapHitTarget::DrawerClose, &snap)
                        } else {
                            Some(WorldMapAction::Closed)
                        }
                    };
                    if let Some(a) = act {
                        if matches!(a, WorldMapAction::Closed) {
                            ctx.shared.open.store(false, Ordering::Release);
                            ctx.destroy_requested = true;
                            return KeyOutcome::Close(Arc::clone(&ctx.shared));
                        }
                        return KeyOutcome::Emit(Arc::clone(&ctx.shared), a);
                    }
                    ctx.request_frame(hwnd, false);
                    return KeyOutcome::Handled;
                }
                if ctrl_down || alt_down {
                    return KeyOutcome::DefProc;
                }
                let (handled, action) = {
                    let snap = Arc::clone(&ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()));
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    if vk16 == VK_TAB.0 {
                        (true, ui.apply_hit(WorldMapHitTarget::ToggleSidebar, &snap))
                    } else if vk16 == VK_LEFT.0
                        || vk16 == VK_RIGHT.0
                        || vk16 == VK_UP.0
                        || vk16 == VK_DOWN.0
                    {
                        let scale = (2f64.powf(ui.camera.zoom) * f64::from(ctx.dpi_scale.max(0.5)))
                            .max(1e-6);
                        let pan_px = 96.0 * f64::from(ctx.dpi_scale);
                        ui.follow_player = false;
                        if vk16 == VK_LEFT.0 {
                            ui.camera.center_wx -= pan_px / scale;
                        } else if vk16 == VK_RIGHT.0 {
                            ui.camera.center_wx += pan_px / scale;
                        } else if vk16 == VK_UP.0 {
                            ui.camera.center_wy -= pan_px / scale;
                        } else {
                            ui.camera.center_wy += pan_px / scale;
                        }
                        (true, None)
                    } else if vk16 == VK_SPACE.0 || vk16 == b'C' as u16 {
                        (true, ui.apply_hit(WorldMapHitTarget::CenterPlayer, &snap))
                    } else if vk16 == b'F' as u16 {
                        (true, ui.apply_hit(WorldMapHitTarget::ToggleFollow, &snap))
                    } else if vk16 == b'M' as u16 {
                        (
                            true,
                            ui.selected_pin_id
                                .clone()
                                .map(|pid| WorldMapAction::TogglePinMark {
                                    map_id: snap.viewed_map_id,
                                    pin_id: pid,
                                }),
                        )
                    } else if vk16 == b'L' as u16 {
                        (
                            true,
                            ui.selected_pin_id
                                .clone()
                                .map(|pid| WorldMapAction::TogglePinLock {
                                    map_id: snap.viewed_map_id,
                                    pin_id: pid,
                                }),
                        )
                    } else {
                        (false, None)
                    }
                };
                if !handled {
                    return KeyOutcome::DefProc;
                }
                if let Some(a) = action {
                    return KeyOutcome::Emit(Arc::clone(&ctx.shared), a);
                }
                ctx.sync_toast_timer(hwnd);
                ctx.request_frame(hwnd, false);
                KeyOutcome::Handled
            });
            match outcome {
                Some(KeyOutcome::DefProc) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
                Some(KeyOutcome::Close(shared)) => {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    shared.emit(WorldMapAction::Closed);
                    LRESULT(0)
                }
                Some(KeyOutcome::Emit(shared, action)) => {
                    shared.emit(action);
                    if let Ok(mut ctx) = cell.try_borrow_mut() {
                        ctx.sync_toast_timer(hwnd);
                        ctx.request_frame(hwnd, false);
                    }
                    LRESULT(0)
                }
                _ => LRESULT(0),
            }
        }
        WM_CHAR => {
            let code = wparam.0 as u16;
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                let ch_opt = if (0xD800..=0xDBFF).contains(&code) {
                    ctx.pending_high_surrogate = Some(code);
                    None
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    if let Some(hi) = ctx.pending_high_surrogate.take() {
                        let cp = 0x10000
                            + ((u32::from(hi - 0xD800) << 10) | u32::from(code - 0xDC00));
                        char::from_u32(cp)
                    } else {
                        None
                    }
                } else {
                    ctx.pending_high_surrogate = None;
                    char::from_u32(u32::from(code))
                };
                if let Some(ch) = ch_opt
                    && !ch.is_control()
                {
                    let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                    if ui.focused_input.is_some() {
                        let mut s = [0u8; 4];
                        ui.append_text(ch.encode_utf8(&mut s));
                        drop(ui);
                        ctx.request_frame(hwnd, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                if ctx.frame_dirty && !unsafe { IsIconic(hwnd).as_bool() } {
                    ctx.frame_dirty = false;
                    ctx.repaint();
                    ctx.last_present = Some(Instant::now());
                    ctx.sync_asset_watch_timer(hwnd);
                    ctx.sync_toast_timer(hwnd);
                }
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if !hdc.is_invalid()
                    && let Some(ref dib) = ctx.dib
                {
                    dib.blit_to(hdc);
                }
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            } else {
                // Validate the window via DefWindowProcW so busy RefCell never triggers a 100% CPU paint spin.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn wm_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_unwind(AssertUnwindSafe(|| wm_wnd_proc_inner(hwnd, msg, wparam, lparam)))
        .unwrap_or(LRESULT(0))
}

fn save_window_rect(hwnd: HWND, shared: &SharedWmState) {
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return;
        }
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w >= 200 && h >= 200 {
            shared.save_ui_prefs(Some((rc.left, rc.top, w, h)));
        }
    }
}

fn validate_saved_window_rect(saved: WorldMapSavedUi) -> Option<(i32, i32, i32, i32)> {
    if saved.x < -10_000 || saved.y < -10_000 || saved.w < 400 || saved.h < 300 {
        return None;
    }
    let rc = RECT {
        left: saved.x,
        top: saved.y,
        right: saved.x.saturating_add(saved.w),
        bottom: saved.y.saturating_add(saved.h),
    };
    let hmon = unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        let wa = mi.rcWork;
        let inter_x = rc.right.min(wa.right) - rc.left.max(wa.left);
        let inter_y = rc.bottom.min(wa.bottom) - rc.top.max(wa.top);
        if inter_x >= 120 && inter_y >= 80 {
            let w = saved.w.min((wa.right - wa.left).max(400));
            let h = saved.h.min((wa.bottom - wa.top).max(300));
            return Some((saved.x, saved.y, w, h));
        }
    }
    None
}

fn load_app_icon() -> Option<HICON> {
    let hinst = unsafe { GetModuleHandleW(None).ok() }.map(HINSTANCE::from);
    let cx = unsafe { GetSystemMetrics(SM_CXICON) }.max(32);
    let cy = unsafe { GetSystemMetrics(SM_CYICON) }.max(32);
    let handle = unsafe {
        LoadImageW(
            hinst,
            // MAKEINTRESOURCEW(1): winresource compiles the app icon as integer resource ID 1.
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        )
        .ok()?
    };
    if handle.is_invalid() {
        None
    } else {
        Some(HICON(handle.0))
    }
}

/// LIFO scope guard declared strictly after `ctx_box` inside `run_win32_loop` so unwind/early-return
/// paths zero `GWLP_USERDATA`, destroy any live `HWND`, stop decoders, unregister the class, and
/// destroy `HICON` strictly AFTER `UnregisterClassW` — all before `ctx_box` is dropped.
struct Win32WindowGuard {
    shared: Arc<SharedWmState>,
    hwnd: isize,
    class_name: Vec<u16>,
    hinst: HINSTANCE,
    class_registered: bool,
    icon: Option<HICON>,
}

impl Drop for Win32WindowGuard {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut _);
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
            }
            self.hwnd = 0;
        }
        self.shared.open.store(false, Ordering::Release);
        self.shared.hwnd.store(0, Ordering::Release);
        *self
            .shared
            .ui_thread_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.shared.notify_hwnd(None);
        let had_ui_rec = self
            .shared
            .ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recording_hotkey
            .take()
            .is_some();
        let had_bypass = self
            .shared
            .recording_bypass_active
            .swap(false, Ordering::AcqRel);
        if had_ui_rec || had_bypass {
            self.shared.emit(WorldMapAction::SetRecordingHotkey(false));
        }
        if let Some(reply) = self
            .shared
            .capture_png_req
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = reply.send(None);
        }
        let _ = self
            .shared
            .decode_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if self.class_registered {
            unsafe {
                let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(self.hinst));
            }
            self.class_registered = false;
        }
        if let Some(icon) = self.icon.take() {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn run_win32_loop(
    shared: Arc<SharedWmState>,
    perf_slot: Arc<Mutex<WorldMapPerf>>,
) {
    gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal);
    *shared
        .ui_thread_id
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(std::thread::current().id());
    let seq = WM_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name: Vec<u16> = format!("GenshinHelperWorldMap_{seq}\0")
        .encode_utf16()
        .collect();
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let icon = load_app_icon();
    let wc = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wm_wnd_proc),
        hInstance: hinst,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hIcon: icon.unwrap_or_default(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let class_registered = unsafe { RegisterClassW(&wc) } != 0;

    let init_tgen = shared.assets.tile_generation();
    let init_igen = shared.assets.icon_generation();
    let ctx_box = Box::new(RefCell::new(Win32WmCtx {
        shared: Arc::clone(&shared),
        perf_slot: Arc::clone(&perf_slot),
        fonts: HudFonts::new(),
        theme: ThemeAssets::new(),
        wm_cache: WorldMapAssetsCache::new(),
        dib: None,
        logical_w: DEFAULT_WM_W,
        logical_h: DEFAULT_WM_H,
        dpi_scale: 1.0,
        window_ready: false,
        last_tile_gen: init_tgen,
        last_icon_gen: init_igen,
        had_missing_assets: false,
        asset_watch_active: false,
        asset_watch_last_progress: Instant::now(),
        frame_dirty: false,
        hq_settle_armed: false,
        interactive_until: None,
        last_present: None,
        zoom_anim_active: false,
        zoom_anim_target: super::layout::WM_DEFAULT_ZOOM,
        zoom_anim_anchor: (DEFAULT_WM_W * 0.5, DEFAULT_WM_H * 0.5),
        zoom_anim_last_tick: Instant::now(),
        motion: PlayerMotionSmoother::default(),
        motion_animating: false,
        toast_timer_armed: false,
        last_prewarmed_key: (0, 0),
        is_resizing: false,
        ewma_paint_ms: 6.0,
        last_dirty_rect_px: None,
        pending_hover_pos: None,
        tracking_mouse_leave: false,
        pending_high_surrogate: None,
        active_window_prio: false,
        destroy_requested: false,
        urgent_frame: false,
        last_slider_vol: None,
        was_recording: false,
        pending_record_release_vk: None,
    }));
    // Declared strictly AFTER `ctx_box` so LIFO drop cleans up `hwnd` before `ctx_box` is freed.
    let mut win_guard = Win32WindowGuard {
        shared: Arc::clone(&shared),
        hwnd: 0,
        class_name,
        hinst,
        class_registered,
        icon,
    };
    if !class_registered || !shared.open.load(Ordering::Acquire) {
        return;
    }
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
    let default_ww = rect.right - rect.left;
    let default_wh = rect.bottom - rect.top;
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let default_x = ((sw - default_ww) / 2).max(0);
    let default_y = ((sh - default_wh) / 2).max(0);
    let saved_rect = shared
        .saved_ui
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .and_then(validate_saved_window_rect);
    let had_saved_rect = saved_rect.is_some();
    let (x, y, ww, wh) = saved_rect.unwrap_or((
        if sw > 0 { default_x } else { CW_USEDEFAULT },
        if sh > 0 { default_y } else { CW_USEDEFAULT },
        default_ww,
        default_wh,
    ));
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(win_guard.class_name.as_ptr()),
            w!("Genshin Helper — World Map"),
            style,
            x,
            y,
            ww,
            wh,
            None,
            None,
            Some(hinst),
            Some((&*ctx_box as *const RefCell<Win32WmCtx>).cast_mut().cast()),
        )
    };
    let Ok(hwnd) = hwnd else {
        return;
    };
    win_guard.hwnd = hwnd.0 as isize;
    shared.hwnd.store(hwnd.0 as u64, Ordering::Release);
    shared.notify_hwnd(Some(hwnd.0 as isize));
    let dark = 1i32;
    let dpi_scale = unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let dpi = GetDpiForWindow(hwnd);
        if dpi > 0 { (dpi as f32 / 96.0).clamp(0.75, 2.5) } else { 1.0 }
    };
    *shared.dpi_scale.lock().unwrap_or_else(|e| e.into_inner()) = dpi_scale;
    shared
        .dpi_scale_q
        .store((dpi_scale * 100.0).round() as u32, Ordering::Release);
    // Scale default initial window on High-DPI displays (125%/150%/200%) so nothing clips off-screen.
    if !had_saved_rect && (dpi_scale - 1.0).abs() > 0.01 {
        let mut srect = RECT {
            left: 0,
            top: 0,
            right: (DEFAULT_WM_W * dpi_scale).round() as i32,
            bottom: (DEFAULT_WM_H * dpi_scale).round() as i32,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut srect, style, false, WINDOW_EX_STYLE(0));
            let sww = (srect.right - srect.left).min(sw.max(600));
            let swh = (srect.bottom - srect.top).min(sh.max(480));
            let sx = ((sw - sww) / 2).max(0);
            let sy = ((sh - swh) / 2).max(0);
            let _ = SetWindowPos(
                hwnd,
                None,
                sx,
                sy,
                sww,
                swh,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
        }
    }
    if let Ok(mut ctx) = ctx_box.try_borrow_mut() {
        ctx.dpi_scale = dpi_scale;
        let mut rc = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
            let w = (rc.right - rc.left).max(1) as f32;
            let h = (rc.bottom - rc.top).max(1) as f32;
            ctx.logical_w = (w / dpi_scale).max(MIN_WM_W * 0.5);
            ctx.logical_h = (h / dpi_scale).max(MIN_WM_H * 0.5);
            *shared.logical_size.lock().unwrap_or_else(|e| e.into_inner()) =
                (ctx.logical_w, ctx.logical_h);
        }
        ctx.window_ready = true;
        ctx.repaint();
        ctx.last_present = Some(Instant::now());
        ctx.sync_asset_watch_timer(hwnd);
        ctx.invalidate(hwnd);
    }
    let _ = COLORREF(0);
    if !shared.open.load(Ordering::Acquire) {
        return;
    }
    #[cfg(test)]
    let skip_show = shared.suppress_show_for_test.load(Ordering::Acquire);
    #[cfg(not(test))]
    let skip_show = false;
    if !skip_show {
        focus_world_map_above_game(hwnd);
    }
    unsafe {
        let _ = UpdateWindow(hwnd);
    }

    // DWM-VSync interactive message loop:
    // - Idle or minimized: blocks in GetMessageW (0.0% CPU).
    // - Active foreground: drains all messages, coalesces hover/poses, renders ONE frame, blits, DwmFlush().
    // - Active unfocused (playing Genshin on primary monitor): adaptive pacing <=60 Hz & <=20% of 1 core.
    let mut msg = MSG::default();
    loop {
        let (need_poll, destroy_req) = ctx_box
            .try_borrow()
            .ok()
            .map_or((false, false), |c| {
                let iconic = unsafe { IsIconic(hwnd).as_bool() };
                (
                    !iconic && (c.frame_dirty || c.zoom_anim_active || c.motion_animating || c.pending_hover_pos.is_some()),
                    c.destroy_requested,
                )
            });
        if !need_poll {
            if !shared.open.load(Ordering::Acquire) && !destroy_req {
                if let Ok(mut c) = ctx_box.try_borrow_mut() {
                    c.destroy_requested = true;
                }
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            // `BOOL(-1)` indicates a Win32 error; checking `.0 <= 0` prevents an infinite error loop.
            if got.0 <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut quit = false;
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                quit = true;
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if quit {
            break;
        }
        if !shared.open.load(Ordering::Acquire) {
            let need_destroy = ctx_box
                .try_borrow_mut()
                .ok()
                .is_some_and(|mut c| {
                    if c.destroy_requested {
                        false
                    } else {
                        c.destroy_requested = true;
                        true
                    }
                });
            if need_destroy {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            continue;
        }
        if unsafe { IsIconic(hwnd).as_bool() } {
            continue;
        }
        let mut render_started = None;
        let mut should_dwm_flush = false;
        let mut bg_wait_ms: Option<u32> = None;
        if let Ok(mut ctx) = ctx_box.try_borrow_mut() {
            ctx.flush_pending_hover(hwnd);
            if ctx.zoom_anim_active {
                ctx.step_zoom_anim(hwnd);
            }
            let is_fg = unsafe { GetForegroundWindow().0 as isize == hwnd.0 as isize };
            let bg_glide_only = !is_fg && !ctx.zoom_anim_active && !ctx.is_dragging();
            let remaining = if ctx.urgent_frame || !bg_glide_only {
                Duration::ZERO
            } else {
                let min_gap = Duration::from_secs_f64(
                    (ctx.ewma_paint_ms * 5.0).clamp(WM_ADAPTIVE_BG_MIN_INTERVAL_MS, 50.0) / 1000.0,
                );
                ctx.last_present
                    .map_or(Duration::ZERO, |t| min_gap.saturating_sub(t.elapsed()))
            };
            if !remaining.is_zero() {
                if ctx.frame_dirty || ctx.motion_animating {
                    bg_wait_ms = Some(u32::try_from(remaining.as_millis()).unwrap_or(50).clamp(1, 50));
                }
            } else {
                if ctx.motion_animating {
                    ctx.step_player_motion();
                }
                if ctx.frame_dirty && ctx.window_ready && shared.open.load(Ordering::Acquire) {
                    let t0 = Instant::now();
                    render_started = Some(t0);
                    ctx.frame_dirty = false;
                    ctx.urgent_frame = false;
                    ctx.repaint();
                    ctx.last_present = Some(Instant::now());
                    ctx.present_immediate(hwnd);
                    ctx.sync_asset_watch_timer(hwnd);
                    ctx.sync_toast_timer(hwnd);
                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    // Skip post-present DwmFlush if frame already exceeded ~14ms (avoids 30 FPS cliff).
                    should_dwm_flush = !bg_glide_only
                        && elapsed_ms < 14.0
                        && (ctx.zoom_anim_active || ctx.motion_animating || ctx.is_dragging());
                }
            }
        }
        if let Some(wait_ms) = bg_wait_ms {
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        } else if let Some(_t0) = render_started
            && should_dwm_flush
        {
            let f0 = Instant::now();
            if unsafe { DwmFlush() }.is_err() || f0.elapsed() < Duration::from_millis(1) {
                std::thread::sleep(Duration::from_millis(6));
            }
        }
    }
    drop(win_guard);
    drop(ctx_box);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EmptyAssets;
    impl RadarAssetSource for EmptyAssets {
        fn maps_db(&self) -> Arc<gh_core::multimap::MultimapDb> {
            Arc::new(gh_core::multimap::MultimapDb::default())
        }
        fn tile_generation(&self) -> u64 {
            0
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

    #[test]
    fn dropping_sole_decode_tx_exits_all_decoder_workers_cleanly() {
        let shared = Arc::new(SharedWmState::new(
            WorldMapSnapshot::default(),
            Arc::new(EmptyAssets),
            None,
            None,
            Arc::new(Mutex::new(None)),
        ));
        let (tx, rx) = mpsc::sync_channel::<WmDecodeReq>(WM_DECODER_QUEUE_CAP);
        *shared.decode_tx.lock().unwrap() = Some(tx);
        let shared_rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::new();
        for _ in 0..WM_DECODER_WORKERS {
            let s = Arc::clone(&shared);
            let r = Arc::clone(&shared_rx);
            workers.push(std::thread::spawn(move || run_decoder_loop(s, r)));
        }
        let _ = shared.decode_tx.lock().unwrap().take();
        for w in workers {
            w.join().expect("decoder worker should exit when sole sender drops");
        }
    }

    #[test]
    fn player_motion_smoother_glides_at_120hz_wraps_heading_and_snaps_teleports() {
        let mut sm = PlayerMotionSmoother::default();
        // Initial pose snaps immediately.
        let (x0, y0, b0, c0, anim0) = sm.step(2, 100.0, 200.0, Some(355.0), Some(350.0), 1.0, 1.0 / 120.0);
        assert!((x0 - 100.0).abs() < 1e-6 && (y0 - 200.0).abs() < 1e-6);
        assert!((b0 - 355.0).abs() < 1e-6 && (c0 - 350.0).abs() < 1e-6);
        assert!(!anim0);

        // Move 25 units and rotate across 355 -> 5 deg: must glide smoothly at 120 Hz without jumping!
        let (x1, y1, b1, _c1, anim1) = sm.step(2, 125.0, 210.0, Some(5.0), Some(10.0), 1.0, 1.0 / 120.0);
        assert!(anim1, "expected smooth glide to stay active on step 1");
        assert!(x1 > 100.0 && x1 < 110.0, "expected partial 120Hz glide, got x1={x1}");
        assert!(y1 > 200.0 && y1 < 206.0, "expected partial 120Hz glide, got y1={y1}");
        // Shortest arc 355 -> 5 wraps forward through 0 (not backwards through 180).
        let dist_to_5 = crate::nav_hud::wrap_deg_signed(5.0 - b1).abs();
        assert!(dist_to_5 < 10.0, "heading must glide across 0 deg boundary, got b1={b1}");

        // Converges cleanly to idle within ~0.7 s at 120 Hz (zero endless CPU spin).
        let mut final_anim = true;
        let mut fx = x1;
        for _ in 0..90 {
            let (nx, _ny, _nb, _nc, a) = sm.step(2, 125.0, 210.0, Some(5.0), Some(10.0), 1.0, 1.0 / 120.0);
            fx = nx;
            final_anim = a;
            if !a {
                break;
            }
        }
        assert!(!final_anim, "smoother must settle cleanly to idle");
        assert!((fx - 125.0).abs() < 0.25);

        // Teleport jump > 120m snaps immediately in 1 frame.
        let (tx, ty, _tb, _tc, anim_tp) = sm.step(2, 900.0, -500.0, Some(90.0), Some(90.0), 1.0, 1.0 / 120.0);
        assert!((tx - 900.0).abs() < 1e-6 && (ty - -500.0).abs() < 1e-6);
        assert!(!anim_tp, "teleport must snap immediately without slow glide");
    }

    #[test]
    fn dib_2560x1440_upload_and_bitblt_perf() {
        // Reject integer overflow / unreasonable dimensions cleanly.
        assert!(DibSurface::new(u32::MAX, 2).is_none());
        assert!(DibSurface::new(2, i32::MAX as u32 + 1).is_none());

        let (w, h) = (2560u32, 1440u32);
        let mut dib = DibSurface::new(w, h).expect("create 2560x1440 DibSurface");
        let dst_dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dst_dc.is_invalid());
        let dst_dib = DibSurface::new(w, h).expect("create target 2560x1440 DibSurface");
        let src_rgba = vec![0x7Fu8; (w as usize) * (h as usize) * 4];

        // Warmup
        dib.write_from_rgba_premul(&src_rgba);
        dib.blit_to(dst_dib.mem_dc);

        let mut samples_ms = Vec::with_capacity(15);
        for _ in 0..15 {
            let t0 = Instant::now();
            dib.write_from_rgba_premul(&src_rgba);
            dib.blit_to(dst_dib.mem_dc);
            samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let med_ms = samples_ms[samples_ms.len() / 2];
        let p90_ms = samples_ms[(samples_ms.len() * 9) / 10];
        println!("[dib-2560x1440] upload+BitBlt med={med_ms:.2}ms p90={p90_ms:.2}ms");
        unsafe {
            let _ = DeleteDC(dst_dc);
        }
        if !cfg!(debug_assertions) {
            assert!(
                med_ms < 8.0,
                "2560x1440 DibSurface upload+BitBlt exceeded 8.0ms budget: med={med_ms:.2}ms"
            );
        }
    }

    #[test]
    fn concurrent_update_snapshot_and_ui_locks_never_deadlock() {
        let shared = Arc::new(SharedWmState::new(
            WorldMapSnapshot::default(),
            Arc::new(EmptyAssets),
            None,
            None,
            Arc::new(Mutex::new(None)),
        ));
        shared.open.store(true, Ordering::Release);
        let perf = Arc::new(Mutex::new(WorldMapPerf::default()));
        let win = Arc::new(RunningWindow {
            shared: Arc::clone(&shared),
            ui_thread: Mutex::new(None),
            decode_threads: Mutex::new(Vec::new()),
            virtual_only: true,
            virtual_ctx: Mutex::new(None),
        });
        let done = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for t in 0..2 {
            let w = Arc::clone(&win);
            let p = Arc::clone(&perf);
            let d = Arc::clone(&done);
            threads.push(std::thread::spawn(move || {
                for i in 0..200 {
                    let mut snap = WorldMapSnapshot::default();
                    snap.viewed_map_id = if (i + t) % 2 == 0 { 2 } else { 7 };
                    snap.player_map_id = snap.viewed_map_id;
                    snap.player_pos = Some((i as f64 * 10.0, i as f64 * 5.0));
                    w.update_snapshot(snap, &p);
                }
                d.store(true, Ordering::Release);
            }));
        }
        for _ in 0..2 {
            let w = Arc::clone(&win);
            let p = Arc::clone(&perf);
            threads.push(std::thread::spawn(move || {
                for i in 0..200 {
                    let _ = w.ui_state_json(&p);
                    let _ = w.virtual_click(200.0 + (i % 5) as f32, 200.0, &p);
                    w.virtual_key("f", &p);
                }
            }));
        }
        let w_teardown = Arc::clone(&win);
        let p_teardown = Arc::clone(&perf);
        let waiter = std::thread::spawn(move || {
            for jh in threads {
                jh.join().expect("worker should finish without deadlock");
            }
            w_teardown.close(&p_teardown);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !waiter.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(waiter.is_finished(), "deadlock detected across update_snapshot/ui_state_json/virtual_*/close");
        waiter.join().unwrap();
    }

    #[test]
    fn real_win32_hwnd_lifecycle_input_render_snapshot_and_handle_cleanup() {
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
        };

        let make_lparam = |x: i32, y: i32| -> LPARAM {
            LPARAM((((y as u16) as u32) << 16 | ((x as u16) as u32)) as isize)
        };
        fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if pred() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            pred()
        }
        fn find_hit_center(
            hits: &[WorldMapHitRegion],
            pred: impl Fn(&WorldMapHitTarget) -> bool,
        ) -> Option<(f32, f32)> {
            hits.iter().find(|h| pred(&h.target)).map(|h| {
                (h.rect.x + h.rect.w * 0.5, h.rect.y + h.rect.h * 0.5)
            })
        }

        let snap1 = super::super::sample_snapshot("vi", false);
        let perf = Arc::new(Mutex::new(WorldMapPerf::default()));
        let saved_ui = Arc::new(Mutex::new(None));
        let hwnd_log: Arc<Mutex<Vec<Option<isize>>>> = Arc::new(Mutex::new(Vec::new()));
        let action_log: Arc<Mutex<Vec<WorldMapAction>>> = Arc::new(Mutex::new(Vec::new()));

        let hwnd_cb = {
            let log = Arc::clone(&hwnd_log);
            Arc::new(move |h: Option<isize>| {
                log.lock().unwrap().push(h);
            })
        };
        let action_cb: WorldMapActionCallback = {
            let log = Arc::clone(&action_log);
            Arc::new(move |a: WorldMapAction| {
                log.lock().unwrap().push(a);
            })
        };

        // Cycle 1: Real Win32 HWND (hidden via suppress_show_for_test; zero virtual_only bypass).
        let win1 = RunningWindow::open_hidden_real_win32_for_test(
            snap1.clone(),
            Arc::new(EmptyAssets),
            Some(Arc::clone(&action_cb)),
            Some(Arc::clone(&hwnd_cb) as Arc<dyn Fn(Option<isize>) + Send + Sync>),
            &perf,
            Arc::clone(&saved_ui),
        );
        assert!(!win1.virtual_only, "test must exercise the real Win32 HWND path");
        assert!(
            wait_until(Duration::from_secs(5), || {
                win1.hwnd_raw().is_some() && !win1.hits_snapshot().is_empty()
            }),
            "real Win32 world map window did not initialize and render hits within 5s"
        );
        let raw_h1 = win1.hwnd_raw().expect("hwnd_raw must be Some");
        let h1 = HWND(raw_h1 as *mut _);
        assert!(win1.is_open());
        assert!(unsafe { IsWindow(Some(h1)).as_bool() });

        let dpi = *win1.shared.dpi_scale.lock().unwrap();
        let (lw, lh) = *win1.shared.logical_size.lock().unwrap();
        let hits = win1.hits_snapshot();

        // Hit-test FocusSearch + WM_LBUTTONDOWN/UP + WM_CHAR (ASCII + Vietnamese + UTF-16 surrogate pair).
        let (sx, sy) = find_hit_center(&hits, |t| matches!(t, WorldMapHitTarget::FocusSearch))
            .expect("FocusSearch hit region must be rendered");
        let search_lp = make_lparam((sx * dpi).round() as i32, (sy * dpi).round() as i32);
        unsafe {
            let _ = SendMessageW(h1, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(search_lp));
            let _ = SendMessageW(h1, WM_LBUTTONUP, Some(WPARAM(0)), Some(search_lp));
            for code in [0x0061u16, 0x01B0u16, 0xD83Du16, 0xDE00u16] {
                let _ = SendMessageW(h1, WM_CHAR, Some(WPARAM(code as usize)), Some(LPARAM(0)));
            }
        }
        assert_eq!(
            win1.ui_state_json(&perf)["search_query"].as_str(),
            Some("aư\u{1F600}"),
            "WM_CHAR must decode ASCII, Vietnamese, and UTF-16 surrogate pairs"
        );

        // Toggle sidebar via real wm_wnd_proc hit-testing.
        let (tx, ty) = find_hit_center(&hits, |t| matches!(t, WorldMapHitTarget::ToggleSidebar))
            .expect("ToggleSidebar hit region must be rendered");
        let toggle_lp = make_lparam((tx * dpi).round() as i32, (ty * dpi).round() as i32);
        unsafe {
            let _ = SendMessageW(h1, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(toggle_lp));
            let _ = SendMessageW(h1, WM_LBUTTONUP, Some(WPARAM(0)), Some(toggle_lp));
        }
        assert_eq!(win1.ui_state_json(&perf)["sidebar_collapsed"].as_bool(), Some(true));

        // Canvas drag + SetCapture/ReleaseCapture outside RefCell borrow.
        let cam_before = (
            win1.ui_state_json(&perf)["center_wx"].as_f64().unwrap(),
            win1.ui_state_json(&perf)["center_wy"].as_f64().unwrap(),
        );
        let c0x = (lw * 0.60 * dpi).round() as i32;
        let c0y = (lh * 0.50 * dpi).round() as i32;
        unsafe {
            let _ = SendMessageW(h1, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(make_lparam(c0x, c0y)));
            let _ = SendMessageW(
                h1,
                WM_MOUSEMOVE,
                Some(WPARAM(1)),
                Some(make_lparam(c0x + 40, c0y + 25)),
            );
            let _ = SendMessageW(
                h1,
                WM_LBUTTONUP,
                Some(WPARAM(0)),
                Some(make_lparam(c0x + 40, c0y + 25)),
            );
        }
        let cam_after = (
            win1.ui_state_json(&perf)["center_wx"].as_f64().unwrap(),
            win1.ui_state_json(&perf)["center_wy"].as_f64().unwrap(),
        );
        assert!(
            (cam_after.0 - cam_before.0).hypot(cam_after.1 - cam_before.1) > 1.0,
            "canvas drag must pan camera: before={cam_before:?} after={cam_after:?}"
        );
        assert!(!win1.shared.ui.lock().unwrap().dragging, "WM_LBUTTONUP must clear dragging");

        // Mouse wheel zoom + WM_APP_WM_PLAYER_POSE + WM_PAINT.
        let mut wrect = RECT::default();
        unsafe { GetWindowRect(h1, &mut wrect).expect("GetWindowRect") };
        let wheel_wp = WPARAM(((120i16 as u16 as usize) << 16) & 0xFFFF_0000);
        let wheel_lp = make_lparam(wrect.left + c0x, wrect.top + c0y);
        unsafe {
            let _ = SendMessageW(h1, WM_MOUSEWHEEL, Some(wheel_wp), Some(wheel_lp));
        }
        win1.update_player(
            snap1.player_map_id,
            140.0,
            220.0,
            Some(45.0),
            Some(50.0),
            false,
            None,
            String::new(),
            false,
            &perf,
        );
        unsafe {
            let _ = SendMessageW(h1, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }

        // Off-UI-thread DibSurface PNG capture.
        let png1 = win1
            .snapshot_png_bytes()
            .expect("real Win32 snapshot_png_bytes must return PNG bytes");
        assert!(png1.starts_with(b"\x89PNG\r\n\x1a\n"), "snapshot must be valid PNG");
        assert!(png1.len() > 2000, "unexpectedly small PNG snapshot: {} bytes", png1.len());

        // Real WM_CLOSE teardown destroys HWND before emitting WorldMapAction::Closed.
        unsafe {
            PostMessageW(Some(h1), WM_CLOSE, WPARAM(0), LPARAM(0)).expect("PostMessageW WM_CLOSE");
        }
        assert!(
            wait_until(Duration::from_secs(5), || !win1.is_open()),
            "WM_CLOSE did not close real Win32 world map within 5s"
        );
        assert!(
            wait_until(Duration::from_secs(2), || {
                !unsafe { IsWindow(Some(h1)).as_bool() }
                    && action_log
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|a| matches!(a, WorldMapAction::Closed))
            }),
            "WM_CLOSE must destroy HWND and emit WorldMapAction::Closed"
        );
        win1.close(&perf);

        let proc_h = unsafe { GetCurrentProcess() };
        let gdi_after_1 = unsafe { GetGuiResources(proc_h, GR_GDIOBJECTS) };
        let user_after_1 = unsafe { GetGuiResources(proc_h, GR_USEROBJECTS) };

        // Cycle 2: Reopen real Win32 HWND #2 after close and verify zero GDI/USER handle leak.
        let win2 = RunningWindow::open_hidden_real_win32_for_test(
            snap1,
            Arc::new(EmptyAssets),
            Some(action_cb),
            Some(hwnd_cb as Arc<dyn Fn(Option<isize>) + Send + Sync>),
            &perf,
            saved_ui,
        );
        assert!(!win2.virtual_only);
        assert!(
            wait_until(Duration::from_secs(5), || {
                win2.hwnd_raw().is_some() && !win2.hits_snapshot().is_empty()
            }),
            "second real Win32 world map window did not initialize within 5s"
        );
        let raw_h2 = win2.hwnd_raw().expect("second hwnd_raw must be Some");
        let h2 = HWND(raw_h2 as *mut _);
        let png2 = win2
            .snapshot_png_bytes()
            .expect("second real Win32 snapshot_png_bytes must succeed");
        assert!(png2.starts_with(b"\x89PNG\r\n\x1a\n") && png2.len() > 2000);
        win2.close(&perf);

        assert!(!win2.is_open());
        assert!(!unsafe { IsWindow(Some(h2)).as_bool() });
        // `WM_DESTROY` and `Win32WindowGuard::drop` both emit idempotent `None` on teardown.
        let mut hlog = hwnd_log.lock().unwrap().clone();
        assert_eq!(hlog.last(), Some(&None), "hwnd log must end with None: {hlog:?}");
        hlog.dedup();
        assert_eq!(
            hlog,
            vec![Some(raw_h1), None, Some(raw_h2), None],
            "unexpected hwnd lifecycle callbacks: {hlog:?}"
        );

        let gdi_after_2 = unsafe { GetGuiResources(proc_h, GR_GDIOBJECTS) };
        let user_after_2 = unsafe { GetGuiResources(proc_h, GR_USEROBJECTS) };
        println!(
            "[real-win32-wm] png1={}B png2={}B gdi={}->{} user={}->{}",
            png1.len(),
            png2.len(),
            gdi_after_1,
            gdi_after_2,
            user_after_1,
            user_after_2
        );
        assert!(
            gdi_after_2 <= gdi_after_1 + 2,
            "GDI handle leak across real Win32 cycles: {gdi_after_1} -> {gdi_after_2}"
        );
        assert!(
            user_after_2 <= user_after_1 + 2,
            "USER handle leak across real Win32 cycles: {user_after_1} -> {user_after_2}"
        );
    }

    #[test]
    fn real_win32_recording_hotkey_cancels_and_defers_release_until_keyup() {
        use super::super::layout::SettingsTab;

        let make_lparam = |x: i32, y: i32| -> LPARAM {
            LPARAM((((y as u16) as u32) << 16 | ((x as u16) as u32)) as isize)
        };
        fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if pred() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            pred()
        }
        fn find_hit_center(
            hits: &[WorldMapHitRegion],
            pred: impl Fn(&WorldMapHitTarget) -> bool,
        ) -> Option<(f32, f32)> {
            hits.iter().find(|h| pred(&h.target)).map(|h| {
                (h.rect.x + h.rect.w * 0.5, h.rect.y + h.rect.h * 0.5)
            })
        }

        let snap = super::super::sample_snapshot("en", false);
        let perf = Arc::new(Mutex::new(WorldMapPerf::default()));
        let saved_ui = Arc::new(Mutex::new(None));
        let action_log: Arc<Mutex<Vec<WorldMapAction>>> = Arc::new(Mutex::new(Vec::new()));
        let action_cb: WorldMapActionCallback = {
            let log = Arc::clone(&action_log);
            Arc::new(move |a: WorldMapAction| {
                log.lock().unwrap().push(a);
            })
        };

        let win = RunningWindow::open_hidden_real_win32_for_test(
            snap,
            Arc::new(EmptyAssets),
            Some(action_cb),
            None,
            &perf,
            saved_ui,
        );
        assert!(
            wait_until(Duration::from_secs(5), || {
                win.hwnd_raw().is_some() && !win.hits_snapshot().is_empty()
            }),
            "real Win32 window failed to initialize"
        );
        let h = HWND(win.hwnd_raw().unwrap() as *mut _);
        let dpi = *win.shared.dpi_scale.lock().unwrap();
        let (lw, lh) = *win.shared.logical_size.lock().unwrap();

        let click_and_paint = |lx: f32, ly: f32| {
            let lp = make_lparam((lx * dpi).round() as i32, (ly * dpi).round() as i32);
            unsafe {
                let _ = SendMessageW(h, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp));
                let _ = SendMessageW(h, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
                let _ = SendMessageW(h, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        };

        // Open Settings -> Hotkeys tab to expose `RecordHotkey("nav_mark")`.
        let (sx, sy) = find_hit_center(&win.hits_snapshot(), |t| {
            matches!(t, WorldMapHitTarget::ToggleSettingsDrawer)
        })
        .expect("ToggleSettingsDrawer hit");
        click_and_paint(sx, sy);

        let (hx, hy) = find_hit_center(&win.hits_snapshot(), |t| {
            matches!(t, WorldMapHitTarget::SettingsTab(SettingsTab::Hotkeys))
        })
        .expect("Hotkeys tab hit");
        click_and_paint(hx, hy);

        let (rx, ry) = find_hit_center(&win.hits_snapshot(), |t| {
            matches!(t, WorldMapHitTarget::RecordHotkey(act) if act == "nav_mark")
        })
        .expect("RecordHotkey(nav_mark) hit");

        let arm_recording = || {
            action_log.lock().unwrap().clear();
            click_and_paint(rx, ry);
            let log = action_log.lock().unwrap().clone();
            assert!(
                log.contains(&WorldMapAction::SetRecordingHotkey(true)),
                "clicking RecordHotkey must emit SetRecordingHotkey(true), got: {log:?}"
            );
            assert_eq!(
                win.shared.ui.lock().unwrap().recording_hotkey.as_deref(),
                Some("nav_mark")
            );
            action_log.lock().unwrap().clear();
        };

        let canvas_lp = make_lparam(
            (lw * 0.45 * dpi).round() as i32,
            (lh * 0.50 * dpi).round() as i32,
        );

        // F15: recording a hotkey via WM_KEYDOWN must defer SetRecordingHotkey(false) across
        // OS key auto-repeat until the matching WM_KEYUP arrives.
        arm_recording();
        const VK_F8: usize = 0x77;
        unsafe {
            let _ = SendMessageW(h, WM_KEYDOWN, Some(WPARAM(VK_F8)), Some(LPARAM(0)));
            let _ = SendMessageW(h, WM_KEYDOWN, Some(WPARAM(VK_F8)), Some(LPARAM(0x4000_0001)));
        }
        {
            let log = action_log.lock().unwrap();
            let set_hk_count = log
                .iter()
                .filter(|a| matches!(a, WorldMapAction::SetHotkey { action, .. } if action == "nav_mark"))
                .count();
            assert_eq!(set_hk_count, 1, "auto-repeat must not re-emit SetHotkey: {log:?}");
            assert!(
                !log.contains(&WorldMapAction::SetRecordingHotkey(false)),
                "SetRecordingHotkey(false) must be deferred until WM_KEYUP: {log:?}"
            );
        }
        unsafe {
            let _ = SendMessageW(h, WM_KEYUP, Some(WPARAM(VK_F8)), Some(LPARAM(0)));
        }
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "matching WM_KEYUP must release recording bypass"
        );

        // F9 #1: WM_RBUTTONUP cancels recording and emits SetRecordingHotkey(false).
        arm_recording();
        unsafe {
            let _ = SendMessageW(h, WM_RBUTTONUP, Some(WPARAM(0)), Some(canvas_lp));
        }
        assert!(win.shared.ui.lock().unwrap().recording_hotkey.is_none());
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "WM_RBUTTONUP must emit SetRecordingHotkey(false)"
        );

        // F9 #2: WM_LBUTTONDBLCLK cancels recording and emits SetRecordingHotkey(false).
        arm_recording();
        unsafe {
            let _ = SendMessageW(h, WM_LBUTTONDBLCLK, Some(WPARAM(1)), Some(canvas_lp));
        }
        assert!(win.shared.ui.lock().unwrap().recording_hotkey.is_none());
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "WM_LBUTTONDBLCLK must emit SetRecordingHotkey(false)"
        );

        // F9 #3: closed_popup branch of WM_LBUTTONDOWN cancels recording and emits SetRecordingHotkey(false).
        arm_recording();
        win.shared.ui.lock().unwrap().region_picker_open = true;
        unsafe {
            let _ = SendMessageW(h, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(canvas_lp));
            let _ = SendMessageW(h, WM_LBUTTONUP, Some(WPARAM(0)), Some(canvas_lp));
        }
        assert!(!win.shared.ui.lock().unwrap().region_picker_open);
        assert!(win.shared.ui.lock().unwrap().recording_hotkey.is_none());
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "WM_LBUTTONDOWN closed_popup branch must emit SetRecordingHotkey(false)"
        );

        // F9 #4: WM_ACTIVATE(WA_INACTIVE) cancels recording and emits SetRecordingHotkey(false).
        arm_recording();
        unsafe {
            let _ = SendMessageW(
                h,
                WM_ACTIVATE,
                Some(WPARAM(WA_INACTIVE as usize)),
                Some(LPARAM(0)),
            );
        }
        assert!(win.shared.ui.lock().unwrap().recording_hotkey.is_none());
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "WM_ACTIVATE(WA_INACTIVE) must emit SetRecordingHotkey(false)"
        );

        // F15 safety net: WM_KILLFOCUS clears deferred pending_record_release_vk if keyup is lost.
        arm_recording();
        unsafe {
            let _ = SendMessageW(h, WM_KEYDOWN, Some(WPARAM(VK_F8)), Some(LPARAM(0)));
        }
        assert!(
            !action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false))
        );
        unsafe {
            let _ = SendMessageW(h, WM_KILLFOCUS, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert!(
            action_log
                .lock()
                .unwrap()
                .contains(&WorldMapAction::SetRecordingHotkey(false)),
            "WM_KILLFOCUS must release deferred recording bypass when keyup is lost"
        );

        win.close(&perf);
    }
}
