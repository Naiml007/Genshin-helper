//! Linux counterpart of `layered.rs`: same public API, same UI-thread model (posted app
//! messages, timers, handler callbacks, clean close), selected via `#[path]` in `lib.rs`.
//!
//! Frames are shown as Wayland layer-shell overlays (`wayland_presenter`); without a Wayland
//! session they are only kept in memory. Drag/resize edit mode has no pointer input yet.

use crate::wayland_presenter::{FrameRef, Presenter};
use crate::{HudError, HudResult};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub use gh_core::{WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_APP_CAPTURE_AFFINITY};

pub const WDA_REFRESH_INTERVAL_MS: u64 = 2000;
pub const WDA_REFRESH_MS: u32 = 2000;
pub const CAPTURE_AFFINITY_MSG: u32 = gh_core::WM_APP_CAPTURE_AFFINITY;
pub const TIMER_ID_WDA_REFRESH: usize = 102;
pub const TIMER_ID_HOVER_FADE: usize = 105;
pub const TIMER_ID_COALESCE_FLUSH: usize = 106;
pub const TIMER_ID_ALT_INTERACT: usize = 107;
pub const ALT_INTERACT_POLL_MS: u32 = 12;
pub const WM_APP_HOST_COMBAT_FADE: u32 = WM_APP + 0x7D;
pub const WM_APP_HOST_HOVER_CFG: u32 = WM_APP + 0x7E;
pub(crate) const WM_APP_HOST_CLOSE: u32 = WM_APP + 0x7F;
pub const HOVER_FADE_IDLE_TICK_MS: u32 = 80;
pub const HOVER_FADE_ANIM_TICK_MS: u32 = 16;
pub const HOVER_FADE_TICK_MS: u32 = HOVER_FADE_IDLE_TICK_MS;
pub const HOVER_FADE_STEP_ALPHA: u8 = 32;
pub const HOVER_FADE_OUT_TAU_S: f32 = 0.045;
pub const HOVER_FADE_IN_TAU_S: f32 = 0.055;
pub const OFFSCREEN_TEST_OFFSET: (i32, i32) = (-20_000, -20_000);

/// Result of [`UiCoalescer::begin_paint`]: paint now or arm [`TIMER_ID_COALESCE_FLUSH`] so a
/// trailing-edge paint flushes any updates that arrived within `min_interval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoalesceAction {
    Paint,
    DeferMs(u32),
}

/// Lock-free single-flight UI repaint coalescer with optional minimum frame interval.
pub struct UiCoalescer {
    pending: AtomicBool,
    min_interval_us: u64,
    origin: Instant,
    last_paint_us_plus1: AtomicU64,
}

impl Default for UiCoalescer {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

impl UiCoalescer {
    pub fn new(min_interval: Duration) -> Self {
        let us = min_interval.as_micros().min(u64::MAX as u128) as u64;
        Self {
            pending: AtomicBool::new(false),
            min_interval_us: us,
            origin: Instant::now(),
            last_paint_us_plus1: AtomicU64::new(0),
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub fn min_interval(&self) -> Duration {
        Duration::from_micros(self.min_interval_us)
    }

    pub fn request(&self, post: impl FnOnce() -> bool) -> bool {
        if !self.pending.swap(true, Ordering::AcqRel) {
            if post() {
                true
            } else {
                self.pending.store(false, Ordering::Release);
                false
            }
        } else {
            true
        }
    }

    pub fn begin_paint(&self) -> CoalesceAction {
        self.begin_paint_at(Instant::now())
    }

    pub fn begin_paint_at(&self, now: Instant) -> CoalesceAction {
        let now_us = now
            .saturating_duration_since(self.origin)
            .as_micros()
            .min((u64::MAX - 1) as u128) as u64;
        if self.min_interval_us > 0 {
            let prev = self.last_paint_us_plus1.load(Ordering::Acquire);
            if prev != 0 {
                let elapsed_us = now_us.saturating_sub(prev - 1);
                if elapsed_us < self.min_interval_us {
                    let rem_us = self.min_interval_us - elapsed_us;
                    let rem_ms = rem_us.div_ceil(1000).clamp(1, u64::from(u32::MAX)) as u32;
                    return CoalesceAction::DeferMs(rem_ms);
                }
            }
        }
        self.last_paint_us_plus1
            .store(now_us.saturating_add(1), Ordering::Release);
        self.pending.swap(false, Ordering::AcqRel);
        CoalesceAction::Paint
    }

    pub fn consume_immediate(&self) {
        self.consume_immediate_at(Instant::now());
    }

    pub fn consume_immediate_at(&self, now: Instant) {
        let now_us = now
            .saturating_duration_since(self.origin)
            .as_micros()
            .min((u64::MAX - 1) as u128) as u64;
        self.last_paint_us_plus1
            .store(now_us.saturating_add(1), Ordering::Release);
        self.pending.swap(false, Ordering::AcqRel);
    }
}

#[inline]
pub const fn compose_hover_alpha(base_alpha: u8, hover_alpha: u8) -> u8 {
    ((base_alpha as u16 * hover_alpha as u16 + 127) / 255) as u8
}

#[inline]
pub fn step_hover_alpha(current: u8, hovered: bool, min_alpha: u8, step: u8) -> u8 {
    let target = if hovered { min_alpha } else { 255 };
    let step = step.max(1);
    if current > target {
        current.saturating_sub(step).max(target)
    } else if current < target {
        current.saturating_add(step).min(target)
    } else {
        current
    }
}
/// Upper bound of the Win32 `WM_APP` range; handlers only see messages inside it.
const WM_APP_LAST: u32 = 0xBFFF;
/// Synthetic window ids start high so they never look like a null handle.
const SYNTHETIC_ID_BASE: isize = 0x4748_0000;

static INSTANCE_SEQ: AtomicUsize = AtomicUsize::new(1);

fn env_flag_truthy(val: Option<&str>) -> bool {
    val.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Returns true when `GH_HUD_OFFSCREEN` asks overlays to shift offscreen during tests.
pub fn is_hud_offscreen_env() -> bool {
    env_flag_truthy(std::env::var("GH_HUD_OFFSCREEN").ok().as_deref())
}

/// Computes a clamped DPI scale relative to `base_h`.
#[inline]
pub fn compute_dpi_scale(screen_h: i32, base_h: f32, min_scale: f32, max_scale: f32) -> f32 {
    let h = screen_h.max(1) as f32;
    let base = base_h.max(1.0);
    (h / base).clamp(min_scale, max_scale)
}

/// Shared 1080p-baseline DPI scale (`[0.85, 2.5]`) for overlays.
#[inline]
pub fn compute_dpi_scale_1080(screen_h: i32) -> f32 {
    compute_dpi_scale(screen_h, 1080.0, 0.85, 2.5)
}

/// Shifts default `(0, 0)` overlays offscreen when `GH_HUD_OFFSCREEN` is set; explicit offsets win.
pub fn resolve_screen_offset(configured: (i32, i32), env_offscreen: bool) -> (i32, i32) {
    if configured != (0, 0) {
        configured
    } else if env_offscreen {
        OFFSCREEN_TEST_OFFSET
    } else {
        (0, 0)
    }
}

/// Work area `(left, top, right, bottom)` of the monitor nearest the point, in XWayland coordinates.
pub fn query_monitor_work_area(point_x: i32, point_y: i32) -> (i32, i32, i32, i32) {
    gh_win32::capture::monitor_at(point_x, point_y).map_or((0, 0, 1920, 1080), |m| m.work_area)
}

/// Full bounds `(left, top, right, bottom)` of the monitor nearest the point.
pub fn query_monitor_bounds(point_x: i32, point_y: i32) -> (i32, i32, i32, i32) {
    gh_win32::capture::monitor_at(point_x, point_y).map_or((0, 0, 1920, 1080), |m| m.bounds)
}

/// Configuration for `LayeredWindowHost` (same fields as the Windows host).
#[derive(Debug, Clone)]
pub struct LayeredWindowConfig {
    pub class_prefix: &'static str,
    pub window_title: &'static str,
    pub thread_name: &'static str,
    pub screen_offset: (i32, i32),
    pub enable_wda: bool,
    pub initial_capture_visible: bool,
    pub wda_refresh_ms: u32,
    pub resizable: bool,
    pub clamp_to_monitor: bool,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub resize_border_px: i32,
    pub hover_fade_enabled: bool,
    pub hover_fade_min_alpha: u8,
}

impl Default for LayeredWindowConfig {
    fn default() -> Self {
        Self {
            class_prefix: "GenshinHelperLayered",
            window_title: "GenshinHelperHUD",
            thread_name: "GH_LayeredHud",
            screen_offset: (0, 0),
            enable_wda: true,
            initial_capture_visible: false,
            wda_refresh_ms: WDA_REFRESH_MS,
            resizable: false,
            clamp_to_monitor: false,
            min_size: (220, 200),
            max_size: (720, 560),
            resize_border_px: 10,
            hover_fade_enabled: false,
            hover_fade_min_alpha: 64,
        }
    }
}

/// Trait implemented by overlay controllers (`toast`, `nav_hud`, `radar_map`, `mmap_overlay`).
/// Must stay identical to the Windows definition in `layered.rs`.
pub trait LayeredHandler: Send + 'static {
    fn on_app_message(
        &mut self,
        _ctx: &mut LayeredWindowCtx<'_>,
        _msg: u32,
        _wparam: usize,
        _lparam: isize,
    ) -> Option<isize> {
        None
    }

    fn on_timer(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _timer_id: usize) {}

    fn on_drag_start(&mut self, _ctx: &mut LayeredWindowCtx<'_>) {}

    fn on_moving(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _window_rect: gh_core::frame::RectI32) {}

    fn on_sizing(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _window_rect: gh_core::frame::RectI32) {}

    fn on_drag_end(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _window_rect: gh_core::frame::RectI32) {}

    fn on_wheel(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _delta: i16, _ctrl_held: bool) {}

    fn on_client_click(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _x: i32, _y: i32) -> bool {
        false
    }

    fn on_client_drag(&mut self, _ctx: &mut LayeredWindowCtx<'_>, _x: i32, _y: i32) {}

    fn on_client_drag_end(&mut self, _ctx: &mut LayeredWindowCtx<'_>) {}

    fn on_destroy(&mut self, _ctx: &mut LayeredWindowCtx<'_>) {}
}

pub(crate) fn join_with_timeout(handle: JoinHandle<()>, timeout: Duration) {
    if handle.thread().id() == thread::current().id() {
        return;
    }
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

type PostedMsg = (u32, usize, isize);

struct HostMutable {
    hwnd: isize,
    closed: bool,
    ready_done: bool,
    visible: bool,
    edit_mode: bool,
    screen_offset: (i32, i32),
    surface_size: (i32, i32),
    surface_realloc_count: usize,
    state_seq: u64,
}

struct HostShared {
    state: Mutex<HostMutable>,
    ready_cv: Condvar,
    state_cv: Condvar,
    hwnd_atomic: AtomicIsize,
    closed_atomic: AtomicBool,
    capture_visible: AtomicBool,
    hover_fade_enabled: AtomicBool,
    combat_faded: AtomicBool,
    wda_refresh_count: AtomicUsize,
    sender: Mutex<Option<Sender<PostedMsg>>>,
    config: LayeredWindowConfig,
}

impl HostShared {
    fn post(&self, msg: PostedMsg) -> bool {
        self.sender
            .lock()
            .expect("layered sender lock poisoned")
            .as_ref()
            .is_some_and(|tx| tx.send(msg).is_ok())
    }
}

/// Last presented frame: premultiplied RGBA, its screen position and global alpha.
#[derive(Default)]
struct Frame {
    width: i32,
    height: i32,
    pm_rgba: Vec<u8>,
    position: (i32, i32),
    alpha: u8,
    realloc_count: usize,
}

/// Wayland connection for one HUD window, opened on its first on-screen frame.
enum PresenterSlot {
    Untried,
    Unavailable,
    Ready(Box<Presenter>),
}

struct WindowInner {
    shared: Arc<HostShared>,
    frame: RefCell<Frame>,
    presenter: RefCell<PresenterSlot>,
    /// Frame, position, alpha or visibility changed since the presenter last showed it.
    dirty: Cell<bool>,
    timers: RefCell<BTreeMap<usize, (Duration, Instant)>>,
    visible: Cell<bool>,
    edit_mode: Cell<bool>,
    hover_fade_suppressed: Cell<bool>,
}

/// UI-thread context passed to `LayeredHandler` callbacks.
pub struct LayeredWindowCtx<'a> {
    hwnd: isize,
    inner: &'a WindowInner,
}

impl LayeredWindowCtx<'_> {
    pub const fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn raw_hwnd(&self) -> isize {
        self.hwnd
    }

    /// Queues an app message to this window's own UI thread (Windows: `PostMessageW`).
    pub fn post_message(&self, msg: u32, wparam: usize, lparam: isize) -> bool {
        self.inner.shared.post((msg, wparam, lparam))
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible.get()
    }

    pub fn is_dragging(&self) -> bool {
        false
    }

    pub fn is_edit_mode(&self) -> bool {
        self.inner.edit_mode.get()
    }

    pub fn is_click_through(&self) -> bool {
        !self.inner.edit_mode.get()
    }

    pub fn surface_size(&self) -> (i32, i32) {
        let f = self.inner.frame.borrow();
        (f.width, f.height)
    }

    pub fn surface_realloc_count(&self) -> usize {
        self.inner.frame.borrow().realloc_count
    }

    pub fn screen_offset(&self) -> (i32, i32) {
        self.inner.shared.state.lock().expect("layered host lock poisoned").screen_offset
    }

    fn sync_shared_flags(&self) {
        let (size, realloc) = {
            let f = self.inner.frame.borrow();
            ((f.width, f.height), f.realloc_count)
        };
        self.inner.dirty.set(true);
        let mut guard = self.inner.shared.state.lock().expect("layered host lock poisoned");
        guard.visible = self.inner.visible.get();
        guard.edit_mode = self.inner.edit_mode.get();
        guard.surface_size = size;
        guard.surface_realloc_count = realloc;
        guard.state_seq = guard.state_seq.wrapping_add(1);
        drop(guard);
        self.inner.shared.state_cv.notify_all();
    }

    pub fn set_edit_mode(&mut self, enabled: bool) {
        self.inner.edit_mode.set(enabled);
        self.sync_shared_flags();
    }

    pub fn set_interactive_rect(&mut self, _rect: Option<gh_core::frame::RectI32>) {}

    pub fn set_hover_fade_suppressed(&mut self, suppressed: bool) {
        self.inner.hover_fade_suppressed.set(suppressed);
    }

    pub fn is_hover_fade_suppressed(&self) -> bool {
        self.inner.hover_fade_suppressed.get()
    }

    pub fn effective_alpha(&self) -> u8 {
        self.inner.frame.borrow().alpha
    }

    pub fn set_capture_visible(&mut self, visible: bool) {
        self.inner.shared.capture_visible.store(visible, Ordering::Release);
    }

    fn store_frame(&mut self, w: i32, h: i32, pm_rgba: Vec<u8>) -> HudResult<()> {
        let expected = usize::try_from(w).ok().zip(usize::try_from(h).ok()).map(|(w, h)| w * h * 4);
        if w <= 0 || h <= 0 || expected != Some(pm_rgba.len()) {
            return Err(HudError::InvalidBuffer(format!(
                "{w}x{h} frame needs {expected:?} bytes, got {}",
                pm_rgba.len()
            )));
        }
        let mut f = self.inner.frame.borrow_mut();
        if (f.width, f.height) != (w, h) {
            f.realloc_count += 1;
        }
        f.width = w;
        f.height = h;
        f.pm_rgba = pm_rgba;
        Ok(())
    }

    fn present_stored(&mut self, x: i32, y: i32, global_alpha: u8, keep_position: bool) {
        {
            let mut f = self.inner.frame.borrow_mut();
            if !(keep_position && self.inner.visible.get()) {
                let (ox, oy) = self.screen_offset();
                f.position = (x + ox, y + oy);
            }
            f.alpha = global_alpha;
        }
        self.inner.visible.set(true);
        self.sync_shared_flags();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn present_premultiplied_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        pm_rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> HudResult<()> {
        self.store_frame(w, h, pm_rgba.to_vec())?;
        self.present_stored(x, y, global_alpha, keep_position);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn present_straight_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> HudResult<()> {
        // Same rounding as the Windows DIB upload: (c * a + 127) / 255.
        let pm: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = u16::from(p[3]);
                let mul = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
                [mul(p[0]), mul(p[1]), mul(p[2]), p[3]]
            })
            .collect();
        self.store_frame(w, h, pm)?;
        self.present_stored(x, y, global_alpha, keep_position);
        Ok(())
    }

    pub fn present_alpha(&mut self, global_alpha: u8) -> bool {
        let mut f = self.inner.frame.borrow_mut();
        if f.pm_rgba.is_empty() {
            return false;
        }
        f.alpha = global_alpha;
        self.inner.dirty.set(true);
        true
    }

    pub fn present_position(&mut self, x: i32, y: i32, global_alpha: u8) -> bool {
        let (ox, oy) = self.screen_offset();
        let mut f = self.inner.frame.borrow_mut();
        if f.pm_rgba.is_empty() {
            return false;
        }
        f.position = (x + ox, y + oy);
        f.alpha = global_alpha;
        self.inner.dirty.set(true);
        true
    }

    pub fn hide(&mut self) {
        self.inner.visible.set(false);
        self.sync_shared_flags();
    }

    pub fn hide_and_release_surface(&mut self) {
        let mut f = self.inner.frame.borrow_mut();
        *f = Frame { realloc_count: f.realloc_count, ..Frame::default() };
        drop(f);
        self.inner.visible.set(false);
        self.sync_shared_flags();
    }

    pub fn set_timer(&self, id: usize, interval_ms: u32) {
        let interval = Duration::from_millis(u64::from(interval_ms.max(1)));
        self.inner.timers.borrow_mut().insert(id, (interval, Instant::now() + interval));
    }

    pub fn kill_timer(&self, id: usize) {
        self.inner.timers.borrow_mut().remove(&id);
    }
}

/// Thread-safe overlay host with lazy UI-thread startup and clean shutdown.
pub struct LayeredWindowHost {
    shared: Arc<HostShared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl LayeredWindowHost {
    /// Creates the host without spawning its UI thread yet.
    pub fn new(config: LayeredWindowConfig) -> Self {
        let initial_offset = resolve_screen_offset(config.screen_offset, is_hud_offscreen_env());
        let initial_cap = config.initial_capture_visible;
        let initial_hover = config.hover_fade_enabled;
        Self {
            shared: Arc::new(HostShared {
                state: Mutex::new(HostMutable {
                    hwnd: 0,
                    closed: false,
                    ready_done: false,
                    visible: false,
                    edit_mode: false,
                    screen_offset: initial_offset,
                    surface_size: (0, 0),
                    surface_realloc_count: 0,
                    state_seq: 0,
                }),
                ready_cv: Condvar::new(),
                state_cv: Condvar::new(),
                hwnd_atomic: AtomicIsize::new(0),
                closed_atomic: AtomicBool::new(false),
                capture_visible: AtomicBool::new(initial_cap),
                hover_fade_enabled: AtomicBool::new(initial_hover),
                combat_faded: AtomicBool::new(false),
                wda_refresh_count: AtomicUsize::new(0),
                sender: Mutex::new(None),
                config,
            }),
            thread: Mutex::new(None),
        }
    }

    /// Lazily spawns the UI thread; returns its window id once ready.
    pub fn ensure_started<H, F>(&self, make_handler: F) -> Option<isize>
    where
        H: LayeredHandler,
        F: FnOnce() -> H + Send + 'static,
    {
        let mut thread_guard = self.thread.lock().expect("layered thread lock poisoned");
        {
            let guard = self.shared.state.lock().expect("layered host lock poisoned");
            if guard.closed {
                return None;
            }
            if guard.hwnd != 0 {
                return Some(guard.hwnd);
            }
        }
        if thread_guard.as_ref().is_none_or(JoinHandle::is_finished) {
            if let Some(old) = thread_guard.take() {
                let _ = old.join();
            }
            self.shared.state.lock().expect("layered host lock poisoned").ready_done = false;
            let shared = Arc::clone(&self.shared);
            let handle = thread::Builder::new()
                .name(self.shared.config.thread_name.to_owned())
                .spawn(move || ui_thread_main(shared, make_handler))
                .ok()?;
            *thread_guard = Some(handle);
        }
        drop(thread_guard);

        let guard = self.shared.state.lock().expect("layered host lock poisoned");
        let (guard, _) = self
            .shared
            .ready_cv
            .wait_timeout_while(guard, Duration::from_secs(8), |st| !st.ready_done)
            .expect("layered ready wait failed");
        (guard.hwnd != 0).then_some(guard.hwnd)
    }

    pub fn wait_until_state<F>(&self, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let seq = self.shared.state.lock().expect("layered host lock poisoned").state_seq;
            if pred() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let guard = self.shared.state.lock().expect("layered host lock poisoned");
            if guard.state_seq != seq {
                continue;
            }
            let _ = self
                .shared
                .state_cv
                .wait_timeout(guard, remaining)
                .expect("layered host condvar poisoned");
        }
    }

    pub fn post_message(&self, msg: u32, wparam: usize, lparam: isize) -> bool {
        {
            let guard = self.shared.state.lock().expect("layered host lock poisoned");
            if guard.closed || guard.hwnd == 0 {
                return false;
            }
        }
        self.shared.post((msg, wparam, lparam))
    }

    pub fn set_capture_visible(&self, visible: bool) -> bool {
        self.shared.capture_visible.store(visible, Ordering::Release);
        if self.raw_hwnd().is_some() {
            self.post_message(WM_APP_CAPTURE_AFFINITY, 0, 0)
        } else {
            true
        }
    }

    pub fn capture_visible(&self) -> bool {
        self.shared.capture_visible.load(Ordering::Acquire)
    }

    pub fn set_hover_fade_enabled(&self, enabled: bool) -> bool {
        self.shared
            .hover_fade_enabled
            .store(enabled, Ordering::Release);
        if self.raw_hwnd().is_some() {
            self.post_message(WM_APP_HOST_HOVER_CFG, 0, 0)
        } else {
            true
        }
    }

    pub fn hover_fade_enabled(&self) -> bool {
        self.shared.hover_fade_enabled.load(Ordering::Acquire)
    }

    pub fn set_combat_faded(&self, faded: bool) -> bool {
        self.shared.combat_faded.store(faded, Ordering::Release);
        true
    }

    pub fn combat_faded(&self) -> bool {
        self.shared.combat_faded.load(Ordering::Acquire)
    }

    pub fn is_hover_timer_armed(&self) -> bool {
        false
    }

    pub fn wda_refresh_count(&self) -> usize {
        self.shared.wda_refresh_count.load(Ordering::Acquire)
    }

    pub fn raw_hwnd(&self) -> Option<isize> {
        let hwnd = self.shared.hwnd_atomic.load(Ordering::Acquire);
        (hwnd != 0).then_some(hwnd)
    }

    pub fn is_visible(&self) -> bool {
        self.shared.state.lock().expect("layered host lock poisoned").visible
    }

    pub fn is_edit_mode(&self) -> bool {
        self.shared.state.lock().expect("layered host lock poisoned").edit_mode
    }

    pub fn is_thread_running(&self) -> bool {
        let guard = self.thread.lock().expect("layered thread lock poisoned");
        guard.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn set_screen_offset(&self, offset: (i32, i32)) {
        self.shared.state.lock().expect("layered host lock poisoned").screen_offset = offset;
    }

    pub fn screen_offset(&self) -> (i32, i32) {
        self.shared.state.lock().expect("layered host lock poisoned").screen_offset
    }

    pub fn surface_size(&self) -> (i32, i32) {
        self.shared.state.lock().expect("layered host lock poisoned").surface_size
    }

    pub fn surface_realloc_count(&self) -> usize {
        self.shared.state.lock().expect("layered host lock poisoned").surface_realloc_count
    }

    pub fn close(&self) {
        self.shared.closed_atomic.store(true, Ordering::Release);
        self.shared.state.lock().expect("layered host lock poisoned").closed = true;
        self.shared.post((WM_APP_HOST_CLOSE, 0, 0));
        let handle = self.thread.lock().expect("layered thread lock poisoned").take();
        if let Some(h) = handle {
            join_with_timeout(h, Duration::from_millis(1500));
        }
        self.shared.hwnd_atomic.store(0, Ordering::Release);
        let mut guard = self.shared.state.lock().expect("layered host lock poisoned");
        guard.hwnd = 0;
        guard.visible = false;
    }
}

impl Drop for LayeredWindowHost {
    fn drop(&mut self) {
        self.close();
    }
}

fn ui_thread_main<H, F>(shared: Arc<HostShared>, make_handler: F)
where
    H: LayeredHandler,
    F: FnOnce() -> H,
{
    let (tx, rx) = mpsc::channel::<PostedMsg>();
    *shared.sender.lock().expect("layered sender lock poisoned") = Some(tx);
    let hwnd = SYNTHETIC_ID_BASE + INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed) as isize;
    let inner = WindowInner {
        shared: Arc::clone(&shared),
        frame: RefCell::new(Frame::default()),
        presenter: RefCell::new(PresenterSlot::Untried),
        dirty: Cell::new(false),
        timers: RefCell::new(BTreeMap::new()),
        visible: Cell::new(false),
        edit_mode: Cell::new(false),
        hover_fade_suppressed: Cell::new(false),
    };
    let mut handler = make_handler();

    let closed_during_startup = {
        let mut guard = shared.state.lock().expect("layered host lock poisoned");
        let closed = guard.closed || shared.closed_atomic.load(Ordering::Acquire);
        if !closed {
            guard.hwnd = hwnd;
            shared.hwnd_atomic.store(hwnd, Ordering::Release);
        }
        guard.ready_done = true;
        shared.ready_cv.notify_all();
        closed
    };

    if !closed_during_startup {
        run_event_loop(&inner, &mut handler, hwnd, &rx);
        let mut ctx = LayeredWindowCtx { hwnd, inner: &inner };
        handler.on_destroy(&mut ctx);
    }

    *shared.sender.lock().expect("layered sender lock poisoned") = None;
    let mut guard = shared.state.lock().expect("layered host lock poisoned");
    guard.hwnd = 0;
    shared.hwnd_atomic.store(0, Ordering::Release);
    guard.visible = false;
    guard.surface_size = (0, 0);
    guard.state_seq = guard.state_seq.wrapping_add(1);
    drop(guard);
    shared.state_cv.notify_all();
}

fn run_event_loop<H: LayeredHandler>(
    inner: &WindowInner,
    handler: &mut H,
    hwnd: isize,
    rx: &mpsc::Receiver<PostedMsg>,
) {
    loop {
        sync_presenter(inner, &shared_namespace(inner));
        let next_due = inner.timers.borrow().values().map(|(_, due)| *due).min();
        // With a live surface, wake at least once a second to handle compositor events.
        let idle = if matches!(*inner.presenter.borrow(), PresenterSlot::Ready(_)) {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(3600)
        };
        let wait = next_due.map_or(idle, |d| d.saturating_duration_since(Instant::now()).min(idle));
        match rx.recv_timeout(wait) {
            Ok((WM_APP_HOST_CLOSE, _, _)) | Err(RecvTimeoutError::Disconnected) => return,
            Ok((WM_APP_CAPTURE_AFFINITY, _, _)) => {
                inner.shared.wda_refresh_count.fetch_add(1, Ordering::AcqRel);
                let mut guard = inner.shared.state.lock().expect("layered host lock poisoned");
                guard.state_seq = guard.state_seq.wrapping_add(1);
                drop(guard);
                inner.shared.state_cv.notify_all();
            }
            Ok((WM_APP_HOST_HOVER_CFG, _, _)) => {
                let mut guard = inner.shared.state.lock().expect("layered host lock poisoned");
                guard.state_seq = guard.state_seq.wrapping_add(1);
                drop(guard);
                inner.shared.state_cv.notify_all();
            }
            Ok((msg, wparam, lparam)) if (WM_APP..=WM_APP_LAST).contains(&msg) => {
                let mut ctx = LayeredWindowCtx { hwnd, inner };
                let _ = handler.on_app_message(&mut ctx, msg, wparam, lparam);
            }
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        let due: Vec<usize> = inner
            .timers
            .borrow()
            .iter()
            .filter(|(_, (_, at))| *at <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            // A handler may kill or re-arm timers; only reschedule ones still registered.
            if let Some((interval, at)) = inner.timers.borrow_mut().get_mut(&id) {
                *at = now + *interval;
            } else {
                continue;
            }
            let mut ctx = LayeredWindowCtx { hwnd, inner };
            handler.on_timer(&mut ctx, id);
        }
    }
}

fn shared_namespace(inner: &WindowInner) -> String {
    format!("genshin-helper-{}", inner.shared.config.thread_name.to_ascii_lowercase())
}

/// Pushes the current frame (or its absence) to the Wayland surface, or just handles events.
fn sync_presenter(inner: &WindowInner, namespace: &str) {
    if !inner.dirty.replace(false) {
        if let PresenterSlot::Ready(p) = &mut *inner.presenter.borrow_mut() {
            p.dispatch();
        }
        return;
    }
    let frame = inner.frame.borrow();
    let showing = inner.visible.get() && !frame.pm_rgba.is_empty();
    let mut slot = inner.presenter.borrow_mut();
    // Unit tests of this crate never open overlays on the developer's screen.
    if showing && matches!(*slot, PresenterSlot::Untried) && !cfg!(test) {
        *slot = match Presenter::connect(namespace) {
            Some(p) => PresenterSlot::Ready(Box::new(p)),
            None => PresenterSlot::Unavailable,
        };
    }
    let PresenterSlot::Ready(p) = &mut *slot else { return };
    if showing {
        p.show(&FrameRef {
            width: frame.width,
            height: frame.height,
            pm_rgba: &frame.pm_rgba,
            position: frame.position,
            alpha: frame.alpha,
        });
    } else {
        p.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[derive(Default)]
    struct Probe {
        msgs: Arc<AtomicU32>,
        ticks: Arc<AtomicU32>,
        destroyed: Arc<AtomicBool>,
    }

    impl LayeredHandler for Probe {
        fn on_app_message(&mut self, ctx: &mut LayeredWindowCtx<'_>, msg: u32, _w: usize, _l: isize) -> Option<isize> {
            if msg == WM_APP + 1 {
                self.msgs.fetch_add(1, Ordering::SeqCst);
                ctx.present_premultiplied_rgba(0, 0, 2, 1, &[0; 8], 255, false).unwrap();
                ctx.set_timer(7, 5);
            }
            Some(0)
        }
        fn on_timer(&mut self, ctx: &mut LayeredWindowCtx<'_>, id: usize) {
            if id == 7 && self.ticks.fetch_add(1, Ordering::SeqCst) >= 2 {
                ctx.kill_timer(7);
            }
        }
        fn on_destroy(&mut self, _ctx: &mut LayeredWindowCtx<'_>) {
            self.destroyed.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn host_dispatches_messages_timers_and_closes() {
        let probe = Probe::default();
        let (msgs, ticks, destroyed) = (probe.msgs.clone(), probe.ticks.clone(), probe.destroyed.clone());
        let host = LayeredWindowHost::new(LayeredWindowConfig::default());
        assert!(!host.post_message(WM_APP + 1, 0, 0), "not started yet");
        let id = host.ensure_started(move || probe).expect("window id");
        assert_eq!(host.raw_hwnd(), Some(id));
        assert!(host.post_message(WM_APP + 1, 0, 0));
        assert!(host.wait_until_state(Duration::from_secs(2), || host.is_visible()));
        assert_eq!(host.surface_size(), (2, 1));
        assert!(host.wait_until_state(Duration::from_secs(2), || ticks.load(Ordering::SeqCst) >= 3));
        thread::sleep(Duration::from_millis(30));
        assert_eq!(ticks.load(Ordering::SeqCst), 3, "killed timer must stop firing");
        assert_eq!(msgs.load(Ordering::SeqCst), 1);
        host.close();
        assert!(destroyed.load(Ordering::SeqCst));
        assert!(!host.is_thread_running() && host.raw_hwnd().is_none());
        assert!(host.ensure_started(Probe::default).is_none(), "closed host never restarts");
    }

    #[test]
    fn rejects_mismatched_frame_buffers() {
        let host = LayeredWindowHost::new(LayeredWindowConfig::default());
        struct Bad(Arc<AtomicBool>);
        impl LayeredHandler for Bad {
            fn on_app_message(&mut self, ctx: &mut LayeredWindowCtx<'_>, _m: u32, _w: usize, _l: isize) -> Option<isize> {
                let err = ctx.present_premultiplied_rgba(0, 0, 4, 4, &[0; 8], 255, false).is_err();
                self.0.store(err, Ordering::SeqCst);
                Some(0)
            }
        }
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        host.ensure_started(move || Bad(f2)).unwrap();
        assert!(host.post_message(WM_APP + 2, 0, 0));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !flag.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.load(Ordering::SeqCst), "short buffer must be rejected");
        assert!(!host.is_visible());
    }

    #[test]
    fn every_present_and_hide_call_runs_on_the_ui_thread() {
        // Drives each frame/visibility API once, so a RefCell double-borrow panics here
        // instead of aborting the app (hide_and_release_surface once did).
        let host = LayeredWindowHost::new(LayeredWindowConfig::default());
        struct All(Arc<AtomicBool>);
        impl LayeredHandler for All {
            fn on_app_message(&mut self, ctx: &mut LayeredWindowCtx<'_>, _m: u32, _w: usize, _l: isize) -> Option<isize> {
                ctx.present_premultiplied_rgba(0, 0, 2, 2, &[255; 16], 255, false).unwrap();
                ctx.present_straight_rgba(0, 0, 2, 1, &[255; 8], 200, true).unwrap();
                assert!(ctx.present_alpha(128));
                assert!(ctx.present_position(5, 5, 255));
                ctx.set_edit_mode(true);
                ctx.hide();
                ctx.hide_and_release_surface();
                assert_eq!(ctx.surface_size(), (0, 0));
                assert_eq!(ctx.surface_realloc_count(), 2);
                assert!(!ctx.present_alpha(255), "released surface has no frame");
                self.0.store(true, Ordering::SeqCst);
                Some(0)
            }
        }
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        host.ensure_started(move || All(f2)).unwrap();
        assert!(host.post_message(WM_APP + 3, 0, 0));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !flag.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.load(Ordering::SeqCst), "UI thread must survive every call");
        assert!(host.is_thread_running());
    }
}
