//! Win32 event-driven host for the pure-Rust Control Center (`GetMessageW`, zero GPU,
//! `DWMWA_USE_IMMERSIVE_DARK_MODE`, Per-Monitor DPI, native IME composition for VI/JA/ZH/RU,
//! and virtual-desktop bypass so tests never pop visible windows onto the developer's screen).

use super::layout::{
    ControlCenterAction, ControlCenterSnapshot, ControlCenterUiState, HitRegion, HitTarget,
    InputField, LOGICAL_H, LOGICAL_W, hit_test,
};
use super::render::{render_control_center, rgba_to_bgra_premul};
use super::theme::ThemeAssets;
use super::{ActionCallback, ControlCenterPerf};
use crate::fonts::HudFonts;
use gh_win32::virtual_desktop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, InvalidateRect,
    PAINTSTRUCT, SetDIBitsToDevice,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CW_USEDEFAULT, CreateIconFromResourceEx, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HICON, IDC_ARROW, LR_DEFAULTCOLOR, LoadCursorW,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    UnregisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT,
    WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{PCWSTR, w};

const WM_APP_REFRESH: u32 = WM_APP + 41;
const WM_APP_CLOSE_CC: u32 = WM_APP + 42;
const VIRTUAL_CC_HWND: isize = 0x7FFF_FFE1;
const VIRTUAL_CC_NAME: &str = "GenshinHelperControlCenter_1";
const APP_ICON_BYTES: &[u8] = include_bytes!("../../../../../assets/icons/app.ico");

static CC_SEQ: AtomicU64 = AtomicU64::new(1);

struct SharedCcState {
    snapshot: Mutex<ControlCenterSnapshot>,
    ui: Mutex<ControlCenterUiState>,
    hits: Mutex<Vec<HitRegion>>,
    last_png: Mutex<Option<Vec<u8>>>,
    perf: Mutex<ControlCenterPerf>,
    on_action: Mutex<Option<ActionCallback>>,
    open: AtomicBool,
    hwnd: AtomicU64,
    closed_flag: AtomicBool,
}

impl SharedCcState {
    fn new(snapshot: ControlCenterSnapshot, on_action: Option<ActionCallback>) -> Self {
        Self {
            snapshot: Mutex::new(snapshot),
            ui: Mutex::new(ControlCenterUiState::default()),
            hits: Mutex::new(Vec::new()),
            last_png: Mutex::new(None),
            perf: Mutex::new(ControlCenterPerf::default()),
            on_action: Mutex::new(on_action),
            open: AtomicBool::new(false),
            hwnd: AtomicU64::new(0),
            closed_flag: AtomicBool::new(false),
        }
    }

    fn emit(&self, action: ControlCenterAction) {
        let cb = self
            .on_action
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(f) = cb {
            f(action);
        }
    }
}

pub(super) struct RunningWindow {
    shared: Arc<SharedCcState>,
    thread: Mutex<Option<JoinHandle<()>>>,
    virtual_only: bool,
    virtual_ctx: Mutex<Option<VirtualRenderCtx>>,
}

struct VirtualRenderCtx {
    tr: HudFonts,
    assets: ThemeAssets,
}

impl RunningWindow {
    pub fn open(
        snapshot: ControlCenterSnapshot,
        on_action: Option<ActionCallback>,
        perf_slot: &Arc<Mutex<ControlCenterPerf>>,
    ) -> Self {
        let shared = Arc::new(SharedCcState::new(snapshot, on_action));
        {
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.open_count = p.open_count.saturating_add(1);
            *shared.perf.lock().unwrap_or_else(|e| e.into_inner()) = p.clone();
        }
        shared.open.store(true, Ordering::Release);

        if virtual_desktop::active().is_some() {
            let mut vctx = VirtualRenderCtx {
                tr: HudFonts::new(),
                assets: ThemeAssets::new(),
            };
            render_to_virtual_surface(&shared, &mut vctx, perf_slot);
            return Self {
                shared,
                thread: Mutex::new(None),
                virtual_only: true,
                virtual_ctx: Mutex::new(Some(vctx)),
            };
        }

        let shared_bg = Arc::clone(&shared);
        let perf_bg = Arc::clone(perf_slot);
        let handle = std::thread::Builder::new()
            .name("gh-control-center".to_owned())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| run_win32_loop(shared_bg, perf_bg)));
            })
            .ok();
        Self {
            shared,
            thread: Mutex::new(handle),
            virtual_only: false,
            virtual_ctx: Mutex::new(None),
        }
    }

    pub fn update_snapshot(
        &self,
        snapshot: ControlCenterSnapshot,
        perf_slot: &Arc<Mutex<ControlCenterPerf>>,
    ) {
        *self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
        if self.virtual_only {
            let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut vctx) = *guard {
                render_to_virtual_surface(&self.shared, vctx, perf_slot);
            }
            return;
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd != 0 {
            // SAFETY: Posting WM_APP_REFRESH to our live window handle wakes GetMessageW cleanly.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw_hwnd as *mut _)), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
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

    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }

    pub fn hits_snapshot(&self) -> Vec<HitRegion> {
        self.shared
            .hits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn ui_click(
        &self,
        lx: f32,
        ly: f32,
        perf_slot: &Arc<Mutex<ControlCenterPerf>>,
    ) -> bool {
        let hit = {
            let hits = self.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
            hit_test(&hits, lx, ly)
        };
        let Some(target) = hit else {
            return false;
        };
        let action = {
            let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            let is_slider = matches!(target, HitTarget::VolumeSlider);
            let act = ui.apply_hit(target, &snap);
            if is_slider
                && let Some((sx, sw)) = ui.slider_track_logical
                && sw > 1.0
            {
                let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                ui.active_slider_drag = false;
                return {
                    drop(ui);
                    drop(snap);
                    self.shared.emit(ControlCenterAction::SetAudioVolume((pct * 100.0).round() as i32));
                    if self.virtual_only {
                        let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ref mut vctx) = *guard {
                            render_to_virtual_surface(&self.shared, vctx, perf_slot);
                        }
                    }
                    true
                };
            }
            act
        };
        if let Some(a) = action {
            self.shared.emit(a);
        }
        if self.virtual_only && self.shared.open.load(Ordering::Acquire) {
            let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut vctx) = *guard {
                render_to_virtual_surface(&self.shared, vctx, perf_slot);
            }
        }
        true
    }

    pub fn ui_type(&self, text: &str, perf_slot: &Arc<Mutex<ControlCenterPerf>>) {
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.append_text(text);
        }
        if self.virtual_only {
            let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut vctx) = *guard {
                render_to_virtual_surface(&self.shared, vctx, perf_slot);
            }
        }
    }

    pub fn ui_scroll(&self, delta_y: f32, perf_slot: &Arc<Mutex<ControlCenterPerf>>) {
        {
            let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
            ui.scroll_by(delta_y);
        }
        if self.virtual_only {
            let mut guard = self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut vctx) = *guard {
                render_to_virtual_surface(&self.shared, vctx, perf_slot);
            }
        }
    }

    pub fn close(&self, perf_slot: &Arc<Mutex<ControlCenterPerf>>) {
        self.shared.closed_flag.store(true, Ordering::Release);
        self.shared.open.store(false, Ordering::Release);
        if self.virtual_only {
            if let Some(desk) = virtual_desktop::active() {
                desk.on_destroy(VIRTUAL_CC_HWND);
            }
            *self.virtual_ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = false;
            p.surface_bytes = 0;
            return;
        }
        let raw_hwnd = self.shared.hwnd.load(Ordering::Acquire) as isize;
        if raw_hwnd != 0 {
            // SAFETY: Request graceful WM_CLOSE teardown on our own window thread.
            unsafe {
                let _ = PostMessageW(Some(HWND(raw_hwnd as *mut _)), WM_APP_CLOSE_CC, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(join) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take()
            && join.thread().id() != std::thread::current().id()
        {
            let _ = join.join();
        }
        *self.shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
        let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
        p.window_open = false;
        p.surface_bytes = 0;
    }
}

fn render_to_virtual_surface(
    shared: &SharedCcState,
    vctx: &mut VirtualRenderCtx,
    perf_slot: &Arc<Mutex<ControlCenterPerf>>,
) {
    let snap = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut ui = shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Ok(out) = render_control_center(&snap, &ui, 1.0, &mut vctx.tr, &mut vctx.assets) {
        ui.max_scroll_y = out.max_scroll_y;
        ui.scroll_y = ui.scroll_y.clamp(0.0, out.max_scroll_y.max(0.0));
        ui.slider_track_logical = out.slider_track_logical;
        ui.ime_anchor_logical = out.ime_anchor_logical;
        ui.last_paint_ms = out.paint_ms;
        *shared.ui.lock().unwrap_or_else(|e| e.into_inner()) = ui;
        *shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;

        let png = out.pixmap.encode_png().ok();
        let bgra = rgba_to_bgra_premul(out.pixmap.data());
        let bytes = bgra.len() + vctx.assets.approx_bytes();
        *shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = png;

        {
            let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.last_paint_ms = out.paint_ms;
            p.record_paint_sample(out.paint_ms);
            p.surface_bytes = bytes;
        }
        if let Some(desk) = virtual_desktop::active() {
            desk.on_present(
                VIRTUAL_CC_HWND,
                VIRTUAL_CC_NAME,
                Some((40, 40)),
                (out.pixmap.width() as i32, out.pixmap.height() as i32),
                255,
                true,
                bgra,
            );
        }
    }
}

struct Win32WindowCtx {
    shared: Arc<SharedCcState>,
    perf_slot: Arc<Mutex<ControlCenterPerf>>,
    tr: HudFonts,
    assets: ThemeAssets,
    bgra: Vec<u8>,
    buf_w: u32,
    buf_h: u32,
    dpi_scale: f32,
    icon: Option<HICON>,
}

impl Win32WindowCtx {
    fn repaint_buffer(&mut self) {
        let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut ui = self.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Ok(out) = render_control_center(&snap, &ui, self.dpi_scale, &mut self.tr, &mut self.assets) {
            ui.max_scroll_y = out.max_scroll_y;
            ui.scroll_y = ui.scroll_y.clamp(0.0, out.max_scroll_y.max(0.0));
            ui.slider_track_logical = out.slider_track_logical;
            ui.ime_anchor_logical = out.ime_anchor_logical;
            ui.last_paint_ms = out.paint_ms;
            *self.shared.ui.lock().unwrap_or_else(|e| e.into_inner()) = ui;
            *self.shared.hits.lock().unwrap_or_else(|e| e.into_inner()) = out.hits;
            *self.shared.last_png.lock().unwrap_or_else(|e| e.into_inner()) = out.pixmap.encode_png().ok();
            self.buf_w = out.pixmap.width();
            self.buf_h = out.pixmap.height();
            self.bgra = rgba_to_bgra_premul(out.pixmap.data());

            let mut p = self.perf_slot.lock().unwrap_or_else(|e| e.into_inner());
            p.window_open = true;
            p.last_paint_ms = out.paint_ms;
            p.record_paint_sample(out.paint_ms);
            p.surface_bytes = self.bgra.len() + self.assets.approx_bytes();
        }
    }

    fn invalidate(&self, hwnd: HWND) {
        // SAFETY: Invalidating client rect on our own window handle.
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
        // SAFETY: Standard ImmGetContext / ImmSetCompositionWindow / ImmReleaseContext sequence.
        unsafe {
            let himc = ImmGetContext(hwnd);
            if !himc.is_invalid() {
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: windows::Win32::Foundation::POINT {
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

fn load_app_icon() -> Option<HICON> {
    if APP_ICON_BYTES.len() < 22 {
        return None;
    }
    let count = u16::from_le_bytes([APP_ICON_BYTES[4], APP_ICON_BYTES[5]]) as usize;
    if count == 0 || APP_ICON_BYTES.len() < 6 + count * 16 {
        return None;
    }
    let base = 6;
    let size = u32::from_le_bytes([
        APP_ICON_BYTES[base + 8],
        APP_ICON_BYTES[base + 9],
        APP_ICON_BYTES[base + 10],
        APP_ICON_BYTES[base + 11],
    ]) as usize;
    let offset = u32::from_le_bytes([
        APP_ICON_BYTES[base + 12],
        APP_ICON_BYTES[base + 13],
        APP_ICON_BYTES[base + 14],
        APP_ICON_BYTES[base + 15],
    ]) as usize;
    let frame = APP_ICON_BYTES.get(offset..offset.checked_add(size)?)?;
    // SAFETY: Creating icon from static embedded ICO frame bytes.
    unsafe { CreateIconFromResourceEx(frame, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR).ok() }
}

fn read_ime_string(hwnd: HWND, which: u32) -> Option<String> {
    // SAFETY: Two-call ImmGetCompositionStringW sizing + read with guaranteed ImmReleaseContext.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return None;
        }
        let byte_len = ImmGetCompositionStringW(himc, windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING(which), None, 0);
        let res = if byte_len > 0 && byte_len <= 512 {
            let mut buf = vec![0u16; (byte_len as usize) / 2];
            let got = ImmGetCompositionStringW(
                himc,
                windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING(which),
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
    // Ignore bare modifier presses.
    if matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
        return None;
    }
    // SAFETY: Read live modifier key states on the UI thread.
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

#[inline]
fn lo_word_i32(lp: LPARAM) -> i32 {
    (lp.0 as i16) as i32
}

#[inline]
fn hi_word_i32(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) as i16) as i32
}

unsafe extern "system" fn cc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: lparam points to CREATESTRUCTW containing boxed Win32WindowCtx pointer.
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    // SAFETY: Retrieve pointer installed during WM_NCCREATE; live until WM_DESTROY clears it.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win32WindowCtx;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx = unsafe { &mut *ptr };

    match msg {
        WM_PAINT => {
            // SAFETY: Standard BeginPaint / SetDIBitsToDevice / EndPaint frame presentation.
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if ctx.buf_w > 0 && ctx.buf_h > 0 && !ctx.bgra.is_empty() {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: ctx.buf_w as i32,
                            biHeight: -(ctx.buf_h as i32), // top-down DIB
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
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
                        &bmi,
                        DIB_RGB_COLORS,
                    );
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_APP_REFRESH => {
            ctx.repaint_buffer();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_APP_CLOSE_CC | WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            ctx.dpi_scale = (new_dpi as f32 / 96.0).clamp(1.0, 2.5);
            let rect_ptr = lparam.0 as *const RECT;
            if !rect_ptr.is_null() {
                let r = unsafe { *rect_ptr };
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        (r.right - r.left).max(320),
                        (r.bottom - r.top).max(320),
                        Default::default(),
                    )
                };
            }
            ctx.repaint_buffer();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let lx = lo_word_i32(lparam) as f32 / ctx.dpi_scale;
            let ly = hi_word_i32(lparam) as f32 / ctx.dpi_scale;
            let dragging = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).active_slider_drag;
            if dragging {
                let track = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).slider_track_logical;
                if let Some((sx, sw)) = track
                    && sw > 1.0
                {
                    let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                    ctx.shared.emit(ControlCenterAction::SetAudioVolume((pct * 100.0).round() as i32));
                }
                return LRESULT(0);
            }
            let hovered = {
                let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                hit_test(&hits, lx, ly)
            };
            let changed = {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                if ui.hovered_target != hovered {
                    ui.hovered_target = hovered;
                    true
                } else {
                    false
                }
            };
            if changed {
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let lx = lo_word_i32(lparam) as f32 / ctx.dpi_scale;
            let ly = hi_word_i32(lparam) as f32 / ctx.dpi_scale;
            let hit = {
                let hits = ctx.shared.hits.lock().unwrap_or_else(|e| e.into_inner());
                hit_test(&hits, lx, ly)
            };
            let mut action = None;
            if let Some(target) = hit {
                let snap = ctx.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                let is_slider = matches!(target, HitTarget::VolumeSlider);
                action = ui.apply_hit(target, &snap);
                if is_slider
                    && let Some((sx, sw)) = ui.slider_track_logical
                    && sw > 1.0
                {
                    let pct = ((lx - sx) / sw).clamp(0.0, 1.0);
                    action = Some(ControlCenterAction::SetAudioVolume((pct * 100.0).round() as i32));
                }
            } else {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.focused_input = None;
                ui.recording_hotkey = None;
                ui.reset_confirms();
            }
            if let Some(act) = action {
                if matches!(act, ControlCenterAction::CloseWindow) {
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return LRESULT(0);
                }
                ctx.shared.emit(act);
            }
            ctx.repaint_buffer();
            ctx.invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).active_slider_drag = false;
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).scroll_by(-delta * 0.45);
            ctx.repaint_buffer();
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
                ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).ime_composition = comp;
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
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).ime_composition.clear();
            ctx.repaint_buffer();
            ctx.invalidate(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let rec = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).recording_hotkey.clone();
            if let Some(action_key) = rec {
                if vk == VK_ESCAPE.0 as u32 {
                    ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).recording_hotkey = None;
                } else if let Some(binding) = format_recorded_hotkey(vk) {
                    ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).recording_hotkey = None;
                    ctx.shared.emit(ControlCenterAction::SetHotkey {
                        action: action_key,
                        binding,
                    });
                }
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 as u32 {
                let mut ui = ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.focused_input = None;
                ui.reset_confirms();
                drop(ui);
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            if vk == VK_BACK.0 as u32 {
                ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).backspace();
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            // Ctrl+F focuses search bar on Pins tab.
            let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
            if ctrl_down && vk == b'F' as u32 {
                ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).focused_input = Some(InputField::SearchPins);
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CHAR => {
            let code = wparam.0 as u16;
            if let Some(ch) = char::from_u32(code as u32)
                && !ch.is_control()
            {
                let mut s = [0u8; 4];
                ctx.shared.ui.lock().unwrap_or_else(|e| e.into_inner()).append_text(ch.encode_utf8(&mut s));
                ctx.repaint_buffer();
                ctx.invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ctx.shared.open.store(false, Ordering::Release);
            ctx.shared.hwnd.store(0, Ordering::Release);
            if let Some(ico) = ctx.icon.take() {
                unsafe {
                    let _ = DestroyIcon(ico);
                }
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_win32_loop(shared: Arc<SharedCcState>, perf_slot: Arc<Mutex<ControlCenterPerf>>) {
    let seq = CC_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_name = format!("GenshinHelperControlCenter_{seq}\0");
    let class_w: Vec<u16> = class_name.encode_utf16().collect();
    let title = {
        let snap = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let lang = if snap.lang.is_empty() { "en" } else { snap.lang.as_str() };
        gh_core::i18n::t_lang("ui.cc.window_title", Some(lang), &[])
    };
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let icon = load_app_icon();

    let wc = WNDCLASSW {
        lpfnWndProc: Some(cc_wnd_proc),
        hInstance: hinst,
        hIcon: icon.unwrap_or_default(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: PCWSTR(class_w.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    let style: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let ex_style = WINDOW_EX_STYLE(0);
    let mut adj = RECT {
        left: 0,
        top: 0,
        right: LOGICAL_W as i32,
        bottom: LOGICAL_H as i32,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut adj, style, false, ex_style);
    }
    let init_w = adj.right - adj.left;
    let init_h = adj.bottom - adj.top;
    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let px = ((sx - init_w) / 2).max(20);
    let py = ((sy - init_h) / 2).max(20);

    let ctx_box = Box::new(Win32WindowCtx {
        shared: Arc::clone(&shared),
        perf_slot: Arc::clone(&perf_slot),
        tr: HudFonts::new(),
        assets: ThemeAssets::new(),
        bgra: Vec::new(),
        buf_w: 0,
        buf_h: 0,
        dpi_scale: 1.0,
        icon,
    });
    let ctx_ptr = Box::into_raw(ctx_box);

    let hwnd_res = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
            if sx > 0 { px } else { CW_USEDEFAULT },
            if sy > 0 { py } else { CW_USEDEFAULT },
            init_w,
            init_h,
            None,
            None,
            Some(hinst),
            Some(ctx_ptr as *const _),
        )
    };
    let Ok(hwnd) = hwnd_res else {
        let _ = unsafe { Box::from_raw(ctx_ptr) };
        let _ = unsafe { UnregisterClassW(PCWSTR(class_w.as_ptr()), Some(hinst)) };
        shared.open.store(false, Ordering::Release);
        return;
    };

    shared.hwnd.store(hwnd.0 as usize as u64, Ordering::Release);
    unsafe {
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let win_dpi = GetDpiForWindow(hwnd);
        let ctx = &mut *ctx_ptr;
        ctx.dpi_scale = if win_dpi > 0 {
            (win_dpi as f32 / 96.0).clamp(1.0, 2.5)
        } else {
            1.0
        };
        let mut r = RECT {
            left: 0,
            top: 0,
            right: (LOGICAL_W * ctx.dpi_scale).round() as i32,
            bottom: (LOGICAL_H * ctx.dpi_scale).round() as i32,
        };
        let _ = AdjustWindowRectEx(&mut r, style, false, ex_style);
        let fw = r.right - r.left;
        let fh = r.bottom - r.top;
        let _ = SetWindowPos(
            hwnd,
            None,
            ((sx - fw) / 2).max(16),
            ((sy - fh) / 2).max(16),
            fw,
            fh,
            Default::default(),
        );
        ctx.repaint_buffer();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    if shared.closed_flag.load(Ordering::Acquire) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_CLOSE_CC, WPARAM(0), LPARAM(0));
        }
    }

    // Event-driven GetMessageW loop (0% idle CPU).
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Box::from_raw(ctx_ptr);
        let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), Some(hinst));
    }
    let _ = w!("unused_guard");
    let _ = COLORREF(0);
    shared.open.store(false, Ordering::Release);
    let mut p = perf_slot.lock().unwrap_or_else(|e| e.into_inner());
    p.window_open = false;
    p.surface_bytes = 0;
}
