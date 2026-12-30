//! Pure `WH_KEYBOARD_LL` + `WH_MOUSE_LL` hotkey listener (`src/hotkey.py`).
//!
//! Invariant: Read-only against the game window — strictly zero synthetic input injection,
//! suppress trigger VK only (never modifiers), gated by foreground game/HUD window.

use crate::hotkey_conflicts::{MODIFIER_VKS, hotkey_to_vk_combo, lookup_mouse_alias};
use gh_core::protocol::format_hotkey_display_name;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_PACKET, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_ALTDOWN, LLKHF_INJECTED, MSLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

const WM_APP_REARM_HOOK: u32 = WM_APP + 0x20;
const WM_APP_VIRTUAL_KEY: u32 = WM_APP + 0x21;
const HOTKEY_DISPATCH_WORKERS: usize = 2;
const HOOK_JOIN_TIMEOUT_MS: u64 = 1000;
const WORKER_JOIN_TIMEOUT_MS: u64 = 1000;
const REARM_COOLDOWN_MS: u64 = 30_000;
/// Safety ceiling for held trigger suppression if OS/UIPI drops `WM_KEYUP` (`Issue #7`).
const SUPPRESSED_KEY_MAX_HOLD_MS: u64 = 2_000;
/// Brief grace window when modifiers/focus transition (e.g. `Alt+Q` switch or sloppy `Alt` lift).
const SUPPRESSED_KEY_GRACE_MS: u64 = 350;
/// Instant Layer-1 chat-open prime window (ms) after pressing `VK_RETURN`.
pub const CHAT_KEY_PRIME_WINDOW_MS: u64 = 280;

/// Returns `true` for utility, overlay-toggle, and cancel actions that remain active while
/// Genshin's in-game chat input is open. Gameplay / navigation / route hotkeys return `false`
/// so typing in chat never triggers them or swallows keystrokes.
pub fn action_exempt_from_chat_guard(action_id: &str) -> bool {
    matches!(
        action_id,
        "debug"
            | "switch"
            | "nav_toggle"
            | "radar_toggle"
            | "world_map_toggle"
            | "edit_mode_cancel"
            | "dev_record_toggle"
    )
}

/// Lock-free two-layer guard suspending gameplay hotkeys while Genshin's in-game chat is open:
/// - Layer 1: instant 280 ms prime on `VK_RETURN` (`prime_from_enter`).
/// - Layer 2: visual confirmation pushed by the tracking loop (`set_visual_open`).
///
/// Both layers clear immediately on `VK_ESCAPE` (`clear_on_escape`).
#[derive(Debug)]
pub struct ChatUiHotkeyGuard {
    enabled: AtomicBool,
    visual_open: AtomicBool,
    prime_until_ms: AtomicU64,
}

impl Default for ChatUiHotkeyGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatUiHotkeyGuard {
    pub const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            visual_open: AtomicBool::new(false),
            prime_until_ms: AtomicU64::new(0),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.prime_until_ms.store(0, Ordering::Release);
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_visual_open(&self, open: bool) {
        self.visual_open.store(open, Ordering::Release);
    }

    pub fn is_visual_open(&self) -> bool {
        self.visual_open.load(Ordering::Acquire)
    }

    pub fn prime_from_enter(&self, now_ms: u64) {
        if self.enabled.load(Ordering::Acquire) {
            self.prime_until_ms
                .store(now_ms.saturating_add(CHAT_KEY_PRIME_WINDOW_MS), Ordering::Release);
        }
    }

    pub fn clear_on_escape(&self) {
        self.prime_until_ms.store(0, Ordering::Release);
        self.visual_open.store(false, Ordering::Release);
    }

    pub fn observe_key_down(&self, vk: u32, now_ms: u64) {
        if vk == u32::from(VK_RETURN.0) {
            self.prime_from_enter(now_ms);
        } else if vk == u32::from(VK_ESCAPE.0) {
            self.clear_on_escape();
        }
    }

    pub fn is_active_at(&self, now_ms: u64) -> bool {
        if !self.enabled.load(Ordering::Acquire) {
            return false;
        }
        if self.visual_open.load(Ordering::Acquire) {
            return true;
        }
        let until = self.prime_until_ms.load(Ordering::Acquire);
        until != 0 && now_ms < until
    }

    pub fn reset(&self) {
        self.prime_until_ms.store(0, Ordering::Release);
        self.visual_open.store(false, Ordering::Release);
    }
}

pub type HotkeyCallback = Arc<dyn Fn() + Send + Sync>;
pub type ShouldSuppressFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Canonical 8 `AppConfig` core hotkey action names in registration order.
pub const HOTKEY_ACTION_NAMES: [&str; 8] = [
    "debug",
    "switch",
    "nav_mark",
    "nav_undo",
    "nav_guide",
    "nav_next",
    "nav_layout",
    "nav_toggle",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub is_mouse: bool,
    pub mouse_btn: Option<String>,
    pub modifiers: BTreeSet<&'static str>,
    pub main_key: String,
    /// Sorted modifier order (`alt`, `ctrl`, `shift`) matching `src/hotkey.py:146`.
    pub clean_str: String,
}

/// Parses a hotkey string using `UnifiedHotkeyManager._parse_hotkey` semantics (`src/hotkey.py:125-147`).
pub fn parse_hotkey(hotkey: &str) -> ParsedHotkey {
    let raw = hotkey.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return ParsedHotkey {
            is_mouse: false,
            mouse_btn: None,
            modifiers: BTreeSet::new(),
            main_key: String::new(),
            clean_str: String::new(),
        };
    }

    let mut modifiers = BTreeSet::new();
    let mut main_key = String::new();
    let mut is_mouse = false;
    let mut mouse_btn: Option<String> = None;

    for tok in raw
        .split(['+', '-'])
        .flat_map(|p| p.split_whitespace())
        .filter(|p| !p.is_empty())
    {
        match tok {
            "alt" | "menu" => {
                modifiers.insert("alt");
            }
            "ctrl" | "control" => {
                modifiers.insert("ctrl");
            }
            "shift" => {
                modifiers.insert("shift");
            }
            other => {
                if let Some(btn) = lookup_mouse_alias(other) {
                    is_mouse = true;
                    mouse_btn = Some(btn.to_owned());
                    main_key = btn.to_owned();
                } else {
                    main_key = other.to_owned();
                }
            }
        }
    }

    let mut parts: Vec<&str> = modifiers.iter().copied().collect();
    if !main_key.is_empty() {
        parts.push(&main_key);
    }
    let clean_str = parts.join("+");

    ParsedHotkey {
        is_mouse,
        mouse_btn,
        modifiers,
        main_key,
        clean_str,
    }
}

/// Human-friendly display formatter delegating to `gh_core::protocol::format_hotkey_display_name`.
pub fn format_display_name(hotkey_str: &str) -> String {
    format_hotkey_display_name(hotkey_str)
}

#[derive(Clone)]
struct BindingEntry {
    name: String,
    hotkey_str: String,
    callback: HotkeyCallback,
    parsed: ParsedHotkey,
    vk: Option<u32>,
    use_ll_kb: bool,
    suppress: bool,
    enabled: bool,
}

#[derive(Clone)]
pub struct BindingSnapshot {
    pub name: String,
    pub callback: HotkeyCallback,
    pub is_mouse: bool,
    pub mouse_btn: Option<String>,
    pub has_alt: bool,
    pub has_ctrl: bool,
    pub has_shift: bool,
    pub vk: Option<u32>,
    pub use_ll_kb: bool,
    pub suppress: bool,
    pub enabled: bool,
}

impl From<&BindingEntry> for BindingSnapshot {
    fn from(b: &BindingEntry) -> Self {
        Self {
            name: b.name.clone(),
            callback: Arc::clone(&b.callback),
            is_mouse: b.parsed.is_mouse,
            mouse_btn: b.parsed.mouse_btn.clone(),
            has_alt: b.parsed.modifiers.contains("alt"),
            has_ctrl: b.parsed.modifiers.contains("ctrl"),
            has_shift: b.parsed.modifiers.contains("shift"),
            vk: b.vk,
            use_ll_kb: b.use_ll_kb,
            suppress: b.suppress,
            enabled: b.enabled,
        }
    }
}

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

fn monotonic_ms() -> u64 {
    let origin = MONOTONIC_EPOCH.get_or_init(Instant::now);
    origin.elapsed().as_millis() as u64
}

fn mouse_btn_bit(btn: &str) -> u8 {
    match btn {
        "middle" => 1 << 0,
        "right" => 1 << 1,
        "mouse4" => 1 << 2,
        "mouse5" => 1 << 3,
        _ => 0,
    }
}

struct SharedHookState {
    bindings: RwLock<Arc<Vec<BindingSnapshot>>>,
    should_suppress: RwLock<Option<ShouldSuppressFn>>,
    callback_tx: Mutex<Option<Sender<HotkeyCallback>>>,
    kb_vk_mask: [AtomicU64; 4],
    kb_mod_mask: [AtomicU8; 256],
    mouse_mask: AtomicU8,
    chat_guard: ChatUiHotkeyGuard,
    recording_bypass: Arc<AtomicBool>,
    is_active_kb_owner: AtomicBool,
    is_active_mouse_owner: AtomicBool,
}

impl SharedHookState {
    fn dispatch_callback(&self, cb: HotkeyCallback) {
        if let Ok(guard) = self.callback_tx.lock()
            && let Some(tx) = guard.as_ref()
            && tx.send(Arc::clone(&cb)).is_ok()
        {
            DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed);
            return;
        }
        DISPATCH_FALLBACK_COUNT.fetch_add(1, Ordering::Relaxed);
        // Fallback if worker hasn't started / already stopped
        let _ = std::thread::Builder::new()
            .name("gh-hotkey-fallback".to_owned())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| cb()));
            });
    }
}

static ACTIVE_KB_STATE: OnceLock<RwLock<Option<Arc<SharedHookState>>>> = OnceLock::new();
static ACTIVE_MOUSE_STATE: OnceLock<RwLock<Option<Arc<SharedHookState>>>> = OnceLock::new();
// Raw `HHOOK` of the live LL hooks. Lock-free on purpose: `ll_*_proc` runs for EVERY
// system-wide key/mouse event (incl. mouse moves), and Windows stalls all input until the proc
// returns, so the hot path must never wait on a lock held by an install/uninstall/rebind.
static ACTIVE_KB_HHOOK: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_MOUSE_HHOOK: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_KB_VK_MASK: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
/// Bitmask of valid `(alt | ctrl<<1 | shift<<2)` modifier combinations per trigger VK (`0..256`).
static ACTIVE_KB_VK_MOD_MASK: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static ACTIVE_MOUSE_MASK: AtomicU8 = AtomicU8::new(0);
static VIRTUAL_KB_THREAD: AtomicU32 = AtomicU32::new(0);
static VIRTUAL_KEY_REPLY: Mutex<Option<Sender<bool>>> = Mutex::new(None);
/// Lock-free chat guard mirrored from the active OS-hooked `UnifiedHotkeyManager`.
static ACTIVE_CHAT_GUARD: ChatUiHotkeyGuard = ChatUiHotkeyGuard::new();
/// Lock-free hotkey-recording bypass flags mirrored from the active OS-hooked manager.
static ACTIVE_KB_RECORDING_BYPASS: AtomicBool = AtomicBool::new(false);
static ACTIVE_MOUSE_RECORDING_BYPASS: AtomicBool = AtomicBool::new(false);
static LAST_KB_EVENT_MS: AtomicU64 = AtomicU64::new(0);
static KB_EVENTS_SEEN: AtomicU64 = AtomicU64::new(0);
static KB_REARM_COUNT: AtomicU64 = AtomicU64::new(0);
static KB_TRY_READ_SKIPS: AtomicU64 = AtomicU64::new(0);
static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static DISPATCH_FALLBACK_COUNT: AtomicU64 = AtomicU64::new(0);

fn store_kb_mask(dst: &[AtomicU64; 4], words: [u64; 4]) {
    for (slot, word) in dst.iter().zip(words.iter()) {
        slot.store(*word, Ordering::Release);
    }
}

fn store_kb_mod_mask(dst: &[AtomicU8; 256], masks: &[u8; 256]) {
    for (slot, mask) in dst.iter().zip(masks.iter()) {
        slot.store(*mask, Ordering::Release);
    }
}

#[inline]
fn kb_mod_combo_index(alt_pressed: bool, ctrl_pressed: bool, shift_pressed: bool) -> u8 {
    u8::from(alt_pressed) | (u8::from(ctrl_pressed) << 1) | (u8::from(shift_pressed) << 2)
}

fn build_kb_masks(snaps: &[BindingSnapshot]) -> ([u64; 4], [u8; 256]) {
    let mut words = [0u64; 4];
    let mut mod_masks = [0u8; 256];
    for s in snaps {
        if s.enabled
            && s.use_ll_kb
            && let Some(vk) = s.vk
            && vk < 256
        {
            words[(vk >> 6) as usize] |= 1u64 << (vk & 63);
            let base = kb_mod_combo_index(s.has_alt, s.has_ctrl, s.has_shift);
            let idx = vk as usize;
            mod_masks[idx] |= 1u8 << base;
            // Preserve `Alt+Shift` sprint takeover for `Alt` bindings (`evaluate_kb_event`).
            if s.has_alt && !s.has_shift {
                mod_masks[idx] |= 1u8 << (base | 0b100);
            }
        }
    }
    (words, mod_masks)
}

fn vk_in_active_mask(vk: u32) -> bool {
    if vk >= 256 {
        return false;
    }
    let word = ACTIVE_KB_VK_MASK[(vk >> 6) as usize].load(Ordering::Acquire);
    ((word >> (vk & 63)) & 1) != 0
}

fn vk_mod_in_active_mask(vk: u32, mod_idx: u8) -> bool {
    if vk >= 256 {
        return false;
    }
    let bits = ACTIVE_KB_VK_MOD_MASK[vk as usize].load(Ordering::Acquire);
    (bits & (1u8 << mod_idx)) != 0
}

fn kb_state_slot() -> &'static RwLock<Option<Arc<SharedHookState>>> {
    ACTIVE_KB_STATE.get_or_init(|| RwLock::new(None))
}

fn mouse_state_slot() -> &'static RwLock<Option<Arc<SharedHookState>>> {
    ACTIVE_MOUSE_STATE.get_or_init(|| RwLock::new(None))
}

fn kb_hhook_slot() -> &'static AtomicIsize {
    &ACTIVE_KB_HHOOK
}

fn mouse_hhook_slot() -> &'static AtomicIsize {
    &ACTIVE_MOUSE_HHOOK
}

/// Pure decision outcome for `WH_KEYBOARD_LL` trigger-only suppression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbHookAction {
    PassToNextHook,
    SuppressTrigger,
}

#[derive(Clone)]
pub struct KbDecision {
    pub action: KbHookAction,
    pub callbacks: Vec<HotkeyCallback>,
}

fn is_modifier_vk(vk: u32) -> bool {
    MODIFIER_VKS.contains(&vk)
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_kb_event(
    bindings: &[BindingSnapshot],
    suppressed_vks: &mut HashSet<u32>,
    vk: u32,
    is_down: bool,
    is_up: bool,
    alt_pressed: bool,
    ctrl_pressed: bool,
    shift_pressed: bool,
    should_suppress_fn: Option<&ShouldSuppressFn>,
    chat_active: bool,
) -> KbDecision {
    if vk == u32::from(VK_PACKET.0) || is_modifier_vk(vk) {
        return KbDecision {
            action: KbHookAction::PassToNextHook,
            callbacks: Vec::new(),
        };
    }

    // Always clear & swallow paired/orphaned KEYUP for any already-suppressed VK, even if chat
    // opened while the key was held, so no key is ever left trapped suppressed.
    if is_up && suppressed_vks.remove(&vk) {
        return KbDecision {
            action: KbHookAction::SuppressTrigger,
            callbacks: Vec::new(),
        };
    }

    if is_down {
        if suppressed_vks.contains(&vk) {
            return KbDecision {
                action: KbHookAction::SuppressTrigger,
                callbacks: Vec::new(),
            };
        }

        let mut callbacks = Vec::new();
        let mut suppress_this = false;

        let matches = |b: &BindingSnapshot, shift: bool| {
            b.enabled
                && b.use_ll_kb
                && b.vk == Some(vk)
                && b.has_alt == alt_pressed
                && b.has_ctrl == ctrl_pressed
                && b.has_shift == shift
        };
        let mut matched: Vec<&BindingSnapshot> =
            bindings.iter().filter(|b| matches(b, shift_pressed)).collect();
        // Holding Shift to sprint must not let an Alt hotkey's key reach the game (Alt+Shift+E
        // would cast the Elemental Skill, Alt+Shift+F2 open Co-op): when no binding uses
        // Alt+Shift with this key, the Alt binding takes it.
        if matched.is_empty() && alt_pressed && shift_pressed {
            matched = bindings.iter().filter(|b| matches(b, false)).collect();
        }

        for b in matched {
            if chat_active && !action_exempt_from_chat_guard(&b.name) {
                continue;
            }
            callbacks.push(Arc::clone(&b.callback));
            if b.suppress {
                let allowed = match should_suppress_fn {
                    Some(f) => catch_unwind(AssertUnwindSafe(|| f(&b.name))).unwrap_or(false),
                    None => true,
                };
                if allowed {
                    suppress_this = true;
                }
            }
        }

        if suppress_this {
            suppressed_vks.insert(vk);
            return KbDecision {
                action: KbHookAction::SuppressTrigger,
                callbacks,
            };
        }

        return KbDecision {
            action: KbHookAction::PassToNextHook,
            callbacks,
        };
    }

    KbDecision {
        action: KbHookAction::PassToNextHook,
        callbacks: Vec::new(),
    }
}

fn foreground_hwnd() -> isize {
    if let Some(desk) = crate::virtual_desktop::active() {
        return desk.foreground();
    }
    // SAFETY: Querying current foreground window handle.
    unsafe { GetForegroundWindow().0 as isize }
}

fn is_vk_down(vk: i32) -> bool {
    if let Some(desk) = crate::virtual_desktop::active() {
        return desk.is_key_down(vk);
    }
    // SAFETY: Plain Win32 async/thread key-state queries.
    unsafe { GetAsyncKeyState(vk) < 0 || GetKeyState(vk) < 0 }
}

/// Metadata captured when a trigger VK is suppressed so lost `WM_KEYUP`s auto-recover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuppressedKeyMeta {
    pub fg_hwnd: isize,
    pub pressed_ms: u64,
    pub has_alt: bool,
    pub has_ctrl: bool,
    pub has_shift: bool,
}

/// Tracks actively suppressed trigger VKs and auto-evicts orphaned entries when
/// `WM_KEYUP` is lost across focus/UIPI boundaries or hold TTL expires.
#[derive(Debug, Default)]
pub struct SuppressedKeyTracker {
    vks: HashSet<u32>,
    meta: HashMap<u32, SuppressedKeyMeta>,
}

impl SuppressedKeyTracker {
    pub fn is_empty(&self) -> bool {
        self.vks.is_empty()
    }

    pub fn len(&self) -> usize {
        self.vks.len()
    }

    pub fn contains(&self, vk: u32) -> bool {
        self.vks.contains(&vk)
    }

    pub fn clear(&mut self) {
        self.vks.clear();
        self.meta.clear();
    }

    pub fn release(&mut self, vk: u32) -> bool {
        self.meta.remove(&vk);
        self.vks.remove(&vk)
    }

    pub fn prune_stale_on_down(
        &mut self,
        vk: u32,
        now_ms: u64,
        fg_hwnd: isize,
        alt_pressed: bool,
        ctrl_pressed: bool,
        shift_pressed: bool,
    ) -> bool {
        let Some(&m) = self.meta.get(&vk) else {
            return false;
        };
        let elapsed = now_ms.saturating_sub(m.pressed_ms);
        let mods_changed =
            (m.has_alt, m.has_ctrl, m.has_shift) != (alt_pressed, ctrl_pressed, shift_pressed);
        let fg_changed = m.fg_hwnd != fg_hwnd;
        let stale = elapsed >= SUPPRESSED_KEY_MAX_HOLD_MS
            || (fg_changed && (mods_changed || elapsed >= SUPPRESSED_KEY_GRACE_MS))
            || (mods_changed && elapsed >= SUPPRESSED_KEY_GRACE_MS);
        if stale {
            self.vks.remove(&vk);
            self.meta.remove(&vk);
        }
        stale
    }

    pub fn prune_all_stale(&mut self, now_ms: u64, fg_hwnd: isize) {
        let mut expired = Vec::new();
        for (&vk, &m) in &self.meta {
            let elapsed = now_ms.saturating_sub(m.pressed_ms);
            let fg_changed = m.fg_hwnd != fg_hwnd;
            if elapsed >= SUPPRESSED_KEY_MAX_HOLD_MS
                || (fg_changed && elapsed >= SUPPRESSED_KEY_GRACE_MS)
            {
                expired.push(vk);
            }
        }
        for vk in expired {
            self.vks.remove(&vk);
            self.meta.remove(&vk);
        }
    }
}

/// Evaluate one keyboard event with automatic stale-suppression recovery.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_kb_event_tracked(
    bindings: &[BindingSnapshot],
    tracker: &mut SuppressedKeyTracker,
    vk: u32,
    is_down: bool,
    is_up: bool,
    alt_pressed: bool,
    ctrl_pressed: bool,
    shift_pressed: bool,
    now_ms: u64,
    fg_hwnd: isize,
    should_suppress_fn: Option<&ShouldSuppressFn>,
    chat_active: bool,
) -> KbDecision {
    if is_up {
        tracker.meta.remove(&vk);
    } else if is_down {
        tracker.prune_stale_on_down(vk, now_ms, fg_hwnd, alt_pressed, ctrl_pressed, shift_pressed);
    }

    let was_present = tracker.vks.contains(&vk);
    let decision = evaluate_kb_event(
        bindings,
        &mut tracker.vks,
        vk,
        is_down,
        is_up,
        alt_pressed,
        ctrl_pressed,
        shift_pressed,
        should_suppress_fn,
        chat_active,
    );
    if is_down && !was_present && tracker.vks.contains(&vk) {
        tracker.meta.insert(
            vk,
            SuppressedKeyMeta {
                fg_hwnd,
                pressed_ms: now_ms,
                has_alt: alt_pressed,
                has_ctrl: ctrl_pressed,
                has_shift: shift_pressed,
            },
        );
    }
    decision
}

thread_local! {
    static HOOK_SUPPRESSED_KEYS: std::cell::RefCell<SuppressedKeyTracker> =
        std::cell::RefCell::new(SuppressedKeyTracker::default());
    static HOOK_SUPPRESSED_COUNT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[inline]
fn set_suppressed_count(count: usize) {
    HOOK_SUPPRESSED_COUNT.with(|c| c.set(count.min(u8::MAX as usize) as u8));
}

/// Decides one keyboard event on the hook thread. `true` = swallow it before the game sees it.
#[allow(clippy::too_many_arguments)]
fn handle_kb_event_with_hooks(
    vk: u32,
    is_down: bool,
    is_up: bool,
    injected: bool,
    recording_bypass: &AtomicBool,
    chat_guard: &ChatUiHotkeyGuard,
    vk_in_mask: impl FnOnce(u32) -> bool,
    mod_in_mask: impl FnOnce(u32, u8) -> bool,
    read_mods: impl FnOnce() -> (bool, bool, bool),
    load_state: impl FnOnce() -> Option<Arc<SharedHookState>>,
) -> bool {
    let now_ms = monotonic_ms();
    LAST_KB_EVENT_MS.store(now_ms, Ordering::Relaxed);
    KB_EVENTS_SEEN.fetch_add(1, Ordering::Relaxed);
    if vk == u32::from(VK_PACKET.0) || is_modifier_vk(vk) {
        return false;
    }
    let was_suppressed = if HOOK_SUPPRESSED_COUNT.with(|c| c.get()) > 0 {
        HOOK_SUPPRESSED_KEYS.with(|c| c.borrow().contains(vk))
    } else {
        false
    };

    // CRITICAL INVARIANT: Clear & swallow paired/orphaned KEYUP BEFORE `recording_bypass`,
    // BEFORE `try_read()`, and BEFORE any chat-guard check so recording mode, lock contention,
    // or chat opening can never leave `vk` permanently trapped suppressed.
    if is_up && was_suppressed {
        HOOK_SUPPRESSED_KEYS.with(|c| {
            let mut tracker = c.borrow_mut();
            tracker.release(vk);
            set_suppressed_count(tracker.len());
        });
        return true;
    }

    if recording_bypass.load(Ordering::Acquire) {
        return false;
    }

    // Lock-free Layer-1 chat-guard prime (`VK_RETURN` -> 280 ms) & immediate cancel
    // (`VK_ESCAPE`), strictly before `vk_in_active_mask` early exit and ignoring injected keys.
    if is_down && !injected {
        chat_guard.observe_key_down(vk, now_ms);
    }

    if was_suppressed || (is_down && vk_in_mask(vk)) {
        let (alt_pressed, ctrl_pressed, shift_pressed) = read_mods();
        let mod_idx = kb_mod_combo_index(alt_pressed, ctrl_pressed, shift_pressed);
        let mod_matches = is_down && mod_in_mask(vk, mod_idx);

        if was_suppressed || mod_matches {
            let fg_hwnd = foreground_hwnd();

            let still_suppressed = if is_down && was_suppressed {
                !HOOK_SUPPRESSED_KEYS.with(|c| {
                    let mut tracker = c.borrow_mut();
                    let pruned = tracker.prune_stale_on_down(
                        vk,
                        now_ms,
                        fg_hwnd,
                        alt_pressed,
                        ctrl_pressed,
                        shift_pressed,
                    );
                    set_suppressed_count(tracker.len());
                    pruned
                })
            } else {
                was_suppressed
            };

            if still_suppressed || mod_matches {
                let chat_active = chat_guard.is_active_at(now_ms);
                if let Some(state) = load_state() {
                    if state.recording_bypass.load(Ordering::Acquire) {
                        return false;
                    }
                    if let Ok(bindings_guard) = state.bindings.try_read() {
                        let bindings = Arc::clone(&*bindings_guard);
                        drop(bindings_guard);
                        let suppress_fn = state
                            .should_suppress
                            .try_read()
                            .ok()
                            .and_then(|g| g.as_ref().map(Arc::clone));

                        let decision = HOOK_SUPPRESSED_KEYS.with(|cell| {
                            let mut tracker = cell.borrow_mut();
                            let out = evaluate_kb_event_tracked(
                                &bindings,
                                &mut tracker,
                                vk,
                                is_down,
                                is_up,
                                alt_pressed,
                                ctrl_pressed,
                                shift_pressed,
                                now_ms,
                                fg_hwnd,
                                suppress_fn.as_ref(),
                                chat_active,
                            );
                            set_suppressed_count(tracker.len());
                            out
                        });

                        for cb in decision.callbacks {
                            state.dispatch_callback(cb);
                        }

                        if decision.action == KbHookAction::SuppressTrigger {
                            return true;
                        }
                    } else {
                        KB_TRY_READ_SKIPS.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    KB_TRY_READ_SKIPS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    false
}

/// Decides one keyboard event on the hook thread. `true` = swallow it before the game sees it.
fn handle_kb_event(vk: u32, is_down: bool, is_up: bool, alt_flag: bool, injected: bool) -> bool {
    handle_kb_event_with_hooks(
        vk,
        is_down,
        is_up,
        injected,
        &ACTIVE_KB_RECORDING_BYPASS,
        &ACTIVE_CHAT_GUARD,
        vk_in_active_mask,
        vk_mod_in_active_mask,
        || {
            (
                alt_flag || is_vk_down(i32::from(VK_MENU.0)),
                is_vk_down(i32::from(VK_CONTROL.0)),
                is_vk_down(i32::from(VK_SHIFT.0)),
            )
        },
        || {
            kb_state_slot()
                .try_read()
                .ok()
                .and_then(|g| g.as_ref().map(Arc::clone))
        },
    )
}

unsafe extern "system" fn ll_keyboard_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    let hhook_raw = kb_hhook_slot().load(Ordering::Acquire);
    let hhook = if hhook_raw == 0 {
        None
    } else {
        Some(HHOOK(hhook_raw as *mut std::ffi::c_void))
    };

    if n_code >= 0 && l_param.0 != 0 {
        // SAFETY: When `n_code >= 0` in `WH_KEYBOARD_LL`, `l_param` points to `KBDLLHOOKSTRUCT`.
        let kb = unsafe { &*(l_param.0 as *const KBDLLHOOKSTRUCT) };
        let msg = w_param.0 as u32;
        if handle_kb_event(
            kb.vkCode,
            msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN,
            msg == WM_KEYUP || msg == WM_SYSKEYUP,
            kb.flags.0 & LLKHF_ALTDOWN.0 != 0,
            kb.flags.0 & LLKHF_INJECTED.0 != 0,
        ) {
            return LRESULT(1);
        }
    }

    // SAFETY: Forwarding unhandled/pass-through events to the next hook in chain.
    unsafe { CallNextHookEx(hhook, n_code, w_param, l_param) }
}

unsafe extern "system" fn ll_mouse_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    let hhook_raw = mouse_hhook_slot().load(Ordering::Acquire);
    let hhook = if hhook_raw == 0 {
        None
    } else {
        Some(HHOOK(hhook_raw as *mut std::ffi::c_void))
    };

    if n_code >= 0
        && l_param.0 != 0
        && !ACTIVE_MOUSE_RECORDING_BYPASS.load(Ordering::Acquire)
    {
        let msg = w_param.0 as u32;
        let btn: Option<&'static str> = match msg {
            WM_MBUTTONDOWN => Some("middle"),
            WM_RBUTTONDOWN => Some("right"),
            WM_XBUTTONDOWN => {
                // SAFETY: `l_param` points to `MSLLHOOKSTRUCT` in `WH_MOUSE_LL`.
                let ms = unsafe { &*(l_param.0 as *const MSLLHOOKSTRUCT) };
                let xbutton = (ms.mouseData >> 16) & 0xFFFF;
                match xbutton {
                    1 => Some("mouse4"),
                    2 => Some("mouse5"),
                    _ => None,
                }
            }
            _ => None,
        };

        if let Some(clicked_btn) = btn
            && (ACTIVE_MOUSE_MASK.load(Ordering::Acquire) & mouse_btn_bit(clicked_btn)) != 0
            && let Some(state) = mouse_state_slot()
                .try_read()
                .ok()
                .and_then(|g| g.as_ref().map(Arc::clone))
            && !state.recording_bypass.load(Ordering::Acquire)
            && let Ok(bindings_guard) = state.bindings.try_read()
        {
            let bindings = Arc::clone(&*bindings_guard);
            drop(bindings_guard);
            let alt_pressed = is_vk_down(i32::from(VK_MENU.0));
            let ctrl_pressed = is_vk_down(i32::from(VK_CONTROL.0));
            let shift_pressed = is_vk_down(i32::from(VK_SHIFT.0));
            let now_ms = monotonic_ms();
            let chat_active = if state.is_active_kb_owner.load(Ordering::Acquire) {
                ACTIVE_CHAT_GUARD.is_active_at(now_ms)
            } else {
                state.chat_guard.is_active_at(now_ms)
            };

            for b in bindings.iter() {
                if b.enabled
                    && b.is_mouse
                    && b.mouse_btn.as_deref() == Some(clicked_btn)
                    && b.has_alt == alt_pressed
                    && b.has_ctrl == ctrl_pressed
                    && b.has_shift == shift_pressed
                {
                    if chat_active && !action_exempt_from_chat_guard(&b.name) {
                        continue;
                    }
                    state.dispatch_callback(Arc::clone(&b.callback));
                }
            }
        }
    }

    // Mouse hook NEVER suppresses mouse clicks; always passes to next hook.
    // SAFETY: Forwarding mouse event to next hook.
    unsafe { CallNextHookEx(hhook, n_code, w_param, l_param) }
}

struct HookThreadRuntime {
    is_keyboard: bool,
    hhook_raw: isize,
    thread_id: u32,
    join_handle: JoinHandle<()>,
}

fn join_handle_until(handle: JoinHandle<()>, deadline: Instant) -> bool {
    if handle.thread().id() == std::thread::current().id() {
        return true;
    }
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
        true
    } else {
        false
    }
}

fn sync_active_masks_from_shared(is_keyboard: bool, shared: &SharedHookState) {
    if is_keyboard {
        let words = [
            shared.kb_vk_mask[0].load(Ordering::Acquire),
            shared.kb_vk_mask[1].load(Ordering::Acquire),
            shared.kb_vk_mask[2].load(Ordering::Acquire),
            shared.kb_vk_mask[3].load(Ordering::Acquire),
        ];
        store_kb_mask(&ACTIVE_KB_VK_MASK, words);
        for (dst, src) in ACTIVE_KB_VK_MOD_MASK.iter().zip(shared.kb_mod_mask.iter()) {
            dst.store(src.load(Ordering::Acquire), Ordering::Release);
        }
        ACTIVE_CHAT_GUARD.set_enabled(shared.chat_guard.is_enabled());
        ACTIVE_CHAT_GUARD.set_visual_open(shared.chat_guard.is_visual_open());
        ACTIVE_CHAT_GUARD.prime_until_ms.store(
            shared.chat_guard.prime_until_ms.load(Ordering::Acquire),
            Ordering::Release,
        );
        ACTIVE_KB_RECORDING_BYPASS.store(
            shared.recording_bypass.load(Ordering::Acquire),
            Ordering::Release,
        );
    } else {
        ACTIVE_MOUSE_MASK.store(shared.mouse_mask.load(Ordering::Acquire), Ordering::Release);
        ACTIVE_MOUSE_RECORDING_BYPASS.store(
            shared.recording_bypass.load(Ordering::Acquire),
            Ordering::Release,
        );
    }
}

fn start_hook_thread(
    is_keyboard: bool,
    shared: Arc<SharedHookState>,
) -> Option<HookThreadRuntime> {
    if is_keyboard {
        if let Ok(mut slot) = kb_state_slot().write() {
            if let Some(prev) = slot.as_ref() {
                prev.is_active_kb_owner.store(false, Ordering::Release);
            }
            shared.is_active_kb_owner.store(true, Ordering::Release);
            *slot = Some(Arc::clone(&shared));
        }
        sync_active_masks_from_shared(true, &shared);
    } else {
        if let Ok(mut slot) = mouse_state_slot().write() {
            if let Some(prev) = slot.as_ref() {
                prev.is_active_mouse_owner.store(false, Ordering::Release);
            }
            shared.is_active_mouse_owner.store(true, Ordering::Release);
            *slot = Some(Arc::clone(&shared));
        }
        sync_active_masks_from_shared(false, &shared);
    }

    let (tx, rx) = mpsc::channel::<Result<(isize, u32), ()>>();
    let thread_name = if is_keyboard {
        "gh-kb-hook"
    } else {
        "gh-mouse-hook"
    };

    let join_handle = std::thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            // SAFETY: Raise hook message-pump thread priority so OS hook callbacks are never starved
            // past Windows 10's LowLevelHooksTimeout during heavy GPU/CPU scenes (cutscenes).
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            // SAFETY: Obtaining module handle & thread ID for dedicated LL hook message pump.
            let tid = unsafe { GetCurrentThreadId() };
            let hmod = unsafe { GetModuleHandleW(None) }
                .ok()
                .map(|m| HINSTANCE(m.0));
            let hook_id = if is_keyboard {
                WH_KEYBOARD_LL
            } else {
                WH_MOUSE_LL
            };
            let proc = if is_keyboard {
                ll_keyboard_proc as unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT
            } else {
                ll_mouse_proc as unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT
            };

            let virtual_desk = crate::virtual_desktop::active();
            let installed = if virtual_desk.is_some() {
                // No global hook: keys arrive as `WM_APP_VIRTUAL_KEY` messages instead.
                Ok(HHOOK(std::ptr::dangling_mut()))
            } else {
                // SAFETY: Installing global low-level hook on this dedicated message-pump thread.
                unsafe { SetWindowsHookExW(hook_id, Some(proc), hmod, 0) }
            };
            let mut hhook = match installed {
                Ok(h) if !h.is_invalid() => h,
                _ => {
                    let _ = tx.send(Err(()));
                    return;
                }
            };
            let mut raw = hhook.0 as isize;
            if is_keyboard {
                kb_hhook_slot().store(raw, Ordering::Release);
                LAST_KB_EVENT_MS.store(monotonic_ms(), Ordering::Release);
            } else {
                mouse_hhook_slot().store(raw, Ordering::Release);
            }

            let mut msg = MSG::default();
            // SAFETY: Force Win32 thread message queue creation before signaling readiness so an
            // immediate `PostThreadMessageW(WM_QUIT)` cannot fail with `ERROR_INVALID_THREAD_ID`.
            unsafe {
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }

            if virtual_desk.is_some() && is_keyboard {
                VIRTUAL_KB_THREAD.store(tid, Ordering::Release);
            }
            let _ = tx.send(Ok((raw, tid)));

            loop {
                // SAFETY: Pumping Win32 messages until `WM_QUIT` (`GetMessageW` returns 0 or -1).
                let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if ret.0 <= 0 {
                    break;
                }
                if virtual_desk.is_some() && msg.hwnd.0.is_null() {
                    if msg.message == WM_APP_VIRTUAL_KEY {
                        let down = msg.lParam.0 != 0;
                        let alt = is_vk_down(i32::from(VK_MENU.0));
                        let swallowed = handle_kb_event(msg.wParam.0 as u32, down, !down, alt, false);
                        if let Some(reply) =
                            VIRTUAL_KEY_REPLY.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            let _ = reply.send(swallowed);
                        }
                    }
                    continue;
                }
                if is_keyboard && msg.hwnd.0.is_null() && msg.message == WM_APP_REARM_HOOK {
                    let modifiers_down = is_vk_down(i32::from(VK_MENU.0))
                        || is_vk_down(i32::from(VK_CONTROL.0))
                        || is_vk_down(i32::from(VK_SHIFT.0));
                    let now_ms = monotonic_ms();
                    let fg_hwnd = foreground_hwnd();
                    let any_suppressed = HOOK_SUPPRESSED_KEYS.with(|c| {
                        let mut tracker = c.borrow_mut();
                        tracker.prune_all_stale(now_ms, fg_hwnd);
                        set_suppressed_count(tracker.len());
                        !tracker.is_empty()
                    });
                    if !modifiers_down && !any_suppressed {
                        // SAFETY: Re-arm WH_KEYBOARD_LL on the same thread when no suppressed key
                        // or modifier is held (recovers silently evicted hooks post-cutscene).
                        if let Ok(new_hhook) =
                            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hmod, 0) }
                            && !new_hhook.is_invalid()
                        {
                            let new_raw = new_hhook.0 as isize;
                            kb_hhook_slot().store(new_raw, Ordering::Release);
                            unsafe {
                                let _ = UnhookWindowsHookEx(hhook);
                            }
                            hhook = new_hhook;
                            raw = new_raw;
                            HOOK_SUPPRESSED_KEYS.with(|c| {
                                c.borrow_mut().clear();
                                set_suppressed_count(0);
                            });
                            KB_REARM_COUNT.fetch_add(1, Ordering::Relaxed);
                            LAST_KB_EVENT_MS.store(monotonic_ms(), Ordering::Release);
                        }
                    }
                    continue;
                }
                // SAFETY: Standard Win32 message dispatch.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            if virtual_desk.is_none() {
                // SAFETY: Ensure current hook is unhooked before thread terminates and clear TLS set.
                unsafe {
                    let _ = UnhookWindowsHookEx(hhook);
                }
            }
            // Clear the slot only if it still holds this hook (a newer hook may already own it).
            if is_keyboard {
                HOOK_SUPPRESSED_KEYS.with(|c| {
                    c.borrow_mut().clear();
                    set_suppressed_count(0);
                });
                let _ = kb_hhook_slot().compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire);
            } else {
                let _ = mouse_hhook_slot().compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire);
            }
        })
        .ok()?;

    match rx.recv_timeout(Duration::from_secs(1)) {
        Ok(Ok((hhook_raw, thread_id))) => Some(HookThreadRuntime {
            is_keyboard,
            hhook_raw,
            thread_id,
            join_handle,
        }),
        _ => {
            clear_hook_state_slot(is_keyboard, &shared);
            let _ = join_handle_until(
                join_handle,
                Instant::now() + Duration::from_millis(HOOK_JOIN_TIMEOUT_MS),
            );
            None
        }
    }
}

/// Sends one key event through the production hook handler and returns whether the app swallowed
/// it. `None` when the app has no keyboard hook running. Only works on the virtual desktop.
pub fn send_virtual_key(vk: u32, down: bool) -> Option<bool> {
    let desk = crate::virtual_desktop::active()?;
    desk.set_key(vk as i32, down);
    let tid = VIRTUAL_KB_THREAD.load(Ordering::Acquire);
    if tid == 0 {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    *VIRTUAL_KEY_REPLY.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    // SAFETY: Posting a thread message by id; a dead id only makes the call fail.
    unsafe { PostThreadMessageW(tid, WM_APP_VIRTUAL_KEY, WPARAM(vk as usize), LPARAM(isize::from(down))) }
        .ok()?;
    rx.recv_timeout(Duration::from_secs(1)).ok()
}

fn clear_hook_state_slot(is_keyboard: bool, shared: &Arc<SharedHookState>) {
    if is_keyboard {
        if let Ok(mut slot) = kb_state_slot().write()
            && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, shared))
        {
            shared.is_active_kb_owner.store(false, Ordering::Release);
            *slot = None;
            store_kb_mask(&ACTIVE_KB_VK_MASK, [0; 4]);
            store_kb_mod_mask(&ACTIVE_KB_VK_MOD_MASK, &[0u8; 256]);
            ACTIVE_CHAT_GUARD.reset();
            ACTIVE_CHAT_GUARD.set_enabled(true);
            ACTIVE_KB_RECORDING_BYPASS.store(false, Ordering::Release);
        }
    } else if let Ok(mut slot) = mouse_state_slot().write()
        && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, shared))
    {
        shared.is_active_mouse_owner.store(false, Ordering::Release);
        *slot = None;
        ACTIVE_MOUSE_MASK.store(0, Ordering::Release);
        ACTIVE_MOUSE_RECORDING_BYPASS.store(false, Ordering::Release);
    }
}

fn join_hook_thread(runtime: Option<HookThreadRuntime>) {
    if let Some(rt) = runtime {
        // SAFETY: Posting `WM_QUIT` breaks `GetMessageW` cleanly so the hook thread unhooks its
        // current `HHOOK` (even if re-armed). Unhook live slot as fallback if it stalls.
        unsafe {
            let _ = PostThreadMessageW(rt.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if rt.join_handle.thread().id() == std::thread::current().id() {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(HOOK_JOIN_TIMEOUT_MS);
        let first_wait = Instant::now() + Duration::from_millis(200);
        while !rt.join_handle.is_finished() && Instant::now() < first_wait {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !rt.join_handle.is_finished() {
            let live_raw = if rt.is_keyboard {
                kb_hhook_slot().load(Ordering::Acquire)
            } else {
                mouse_hhook_slot().load(Ordering::Acquire)
            };
            let hhook_to_drop = if live_raw != 0 { live_raw } else { rt.hhook_raw };
            unsafe {
                let _ = UnhookWindowsHookEx(HHOOK(hhook_to_drop as *mut std::ffi::c_void));
                let _ = PostThreadMessageW(rt.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let _ = join_handle_until(rt.join_handle, deadline);
    }
}

/// Non-PII health & contention snapshot for low-level hotkey hooks (zero VKs, keys, or HWNDs).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HookHealthSnapshot {
    pub is_running: bool,
    pub install_os_hooks: bool,
    pub kb_hook_active: bool,
    pub mouse_hook_active: bool,
    pub kb_events_seen: u64,
    pub last_kb_event_age_ms: Option<u64>,
    pub kb_rearm_count: u64,
    pub kb_try_read_skips: u64,
    pub dispatch_count: u64,
    pub dispatch_fallback_count: u64,
    pub suppress_triggers: bool,
    pub active_bindings_count: usize,
    pub lock_busy: bool,
}

struct InnerManager {
    bindings: BTreeMap<String, BindingEntry>,
    binding_order: Vec<String>,
    suppress_triggers: bool,
    kb_hook: Option<HookThreadRuntime>,
    mouse_hook: Option<HookThreadRuntime>,
    callback_workers: Vec<JoinHandle<()>>,
}

/// Multi-binding low-level Win32 keyboard & mouse hotkey manager (`src/hotkey.py:83-636`).
///
/// Supports up to all 12 `AppConfig` actions with lazy hook installation, trigger-only VK
/// suppression gated on foreground game/HUD windows, and live rebinding.
pub struct UnifiedHotkeyManager {
    shared: Arc<SharedHookState>,
    inner: Mutex<InnerManager>,
    recording_bypass: Arc<AtomicBool>,
    is_running: AtomicBool,
    last_rearm_ms: AtomicU64,
    /// `false` under `GH_DESKTOP_SANDBOX=1`: bindings are parsed, validated and reported as
    /// usual, but no global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hook is installed, so black-box
    /// test instances never see or delay the user's real keyboard/mouse input.
    install_os_hooks: bool,
}

impl Default for UnifiedHotkeyManager {
    fn default() -> Self {
        Self::new(true, None)
    }
}

impl UnifiedHotkeyManager {
    /// Installs real OS hooks unless `GH_DESKTOP_SANDBOX=1` (black-box sandbox) is set.
    pub fn new(suppress_triggers: bool, should_suppress: Option<ShouldSuppressFn>) -> Self {
        Self::with_os_hooks(
            suppress_triggers,
            should_suppress,
            !crate::runtime::is_desktop_sandbox_env(),
        )
    }

    /// Explicit constructor; `install_os_hooks = false` keeps all binding bookkeeping but never
    /// calls `SetWindowsHookExW` (desktop-safe tests / sandbox).
    pub fn with_os_hooks(
        suppress_triggers: bool,
        should_suppress: Option<ShouldSuppressFn>,
        install_os_hooks: bool,
    ) -> Self {
        let recording_bypass = Arc::new(AtomicBool::new(false));
        Self {
            shared: Arc::new(SharedHookState {
                bindings: RwLock::new(Arc::new(Vec::new())),
                should_suppress: RwLock::new(should_suppress),
                callback_tx: Mutex::new(None),
                kb_vk_mask: [
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                    AtomicU64::new(0),
                ],
                kb_mod_mask: std::array::from_fn(|_| AtomicU8::new(0)),
                mouse_mask: AtomicU8::new(0),
                chat_guard: ChatUiHotkeyGuard::new(),
                recording_bypass: Arc::clone(&recording_bypass),
                is_active_kb_owner: AtomicBool::new(false),
                is_active_mouse_owner: AtomicBool::new(false),
            }),
            inner: Mutex::new(InnerManager {
                bindings: BTreeMap::new(),
                binding_order: Vec::new(),
                suppress_triggers,
                kb_hook: None,
                mouse_hook: None,
                callback_workers: Vec::new(),
            }),
            recording_bypass,
            is_running: AtomicBool::new(false),
            last_rearm_ms: AtomicU64::new(0),
            install_os_hooks,
        }
    }

    fn refresh_snapshot_locked(&self, inner: &InnerManager) {
        let mut m_mask = 0u8;
        let snaps: Vec<BindingSnapshot> = inner
            .binding_order
            .iter()
            .filter_map(|name| inner.bindings.get(name))
            .map(|entry| {
                if entry.enabled && entry.parsed.is_mouse
                    && let Some(ref btn) = entry.parsed.mouse_btn
                {
                    m_mask |= mouse_btn_bit(btn);
                }
                BindingSnapshot::from(entry)
            })
            .collect();
        let (kb_words, kb_mod_masks) = build_kb_masks(&snaps);
        store_kb_mask(&self.shared.kb_vk_mask, kb_words);
        store_kb_mod_mask(&self.shared.kb_mod_mask, &kb_mod_masks);
        self.shared.mouse_mask.store(m_mask, Ordering::Release);
        if let Ok(mut g) = self.shared.bindings.write() {
            *g = Arc::new(snaps);
        }
        if let Ok(slot) = kb_state_slot().read()
            && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &self.shared))
        {
            store_kb_mask(&ACTIVE_KB_VK_MASK, kb_words);
            store_kb_mod_mask(&ACTIVE_KB_VK_MOD_MASK, &kb_mod_masks);
        }
        if let Ok(slot) = mouse_state_slot().read()
            && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &self.shared))
        {
            ACTIVE_MOUSE_MASK.store(m_mask, Ordering::Release);
        }
    }

    fn ensure_callback_worker_locked(&self, inner: &mut InnerManager) {
        if !inner.callback_workers.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel::<HotkeyCallback>();
        if let Ok(mut g) = self.shared.callback_tx.lock() {
            *g = Some(tx);
        }
        let shared_rx = Arc::new(Mutex::new(rx));
        for idx in 0..HOTKEY_DISPATCH_WORKERS {
            let rx_clone = Arc::clone(&shared_rx);
            if let Ok(handle) = std::thread::Builder::new()
                .name(format!("gh-hotkey-dispatch-{idx}"))
                .spawn(move || {
                    loop {
                        let next_cb = {
                            let Ok(guard) = rx_clone.lock() else {
                                break;
                            };
                            guard.recv().ok()
                        };
                        let Some(cb) = next_cb else {
                            break;
                        };
                        let _ = catch_unwind(AssertUnwindSafe(|| cb()));
                    }
                })
            {
                inner.callback_workers.push(handle);
            }
        }
    }

    fn sync_kb_hook_state_locked(&self, inner: &mut InnerManager) -> Option<HookThreadRuntime> {
        let running = self.is_running.load(Ordering::Acquire);
        let need_kb = running
            && inner.bindings.values().any(|b| {
                b.enabled && !b.parsed.is_mouse && b.use_ll_kb && b.vk.is_some()
            });
        if need_kb && inner.kb_hook.is_none() && self.install_os_hooks {
            self.ensure_callback_worker_locked(inner);
            inner.kb_hook = start_hook_thread(true, Arc::clone(&self.shared));
            None
        } else if !need_kb && inner.kb_hook.is_some() {
            clear_hook_state_slot(true, &self.shared);
            inner.kb_hook.take()
        } else {
            None
        }
    }

    fn sync_mouse_hook_state_locked(&self, inner: &mut InnerManager) -> Option<HookThreadRuntime> {
        let running = self.is_running.load(Ordering::Acquire);
        let need_mouse = running
            && inner
                .bindings
                .values()
                .any(|b| b.enabled && b.parsed.is_mouse);
        if need_mouse && inner.mouse_hook.is_none() && self.install_os_hooks {
            self.ensure_callback_worker_locked(inner);
            inner.mouse_hook = start_hook_thread(false, Arc::clone(&self.shared));
            None
        } else if !need_mouse && inner.mouse_hook.is_some() {
            clear_hook_state_slot(false, &self.shared);
            inner.mouse_hook.take()
        } else {
            None
        }
    }

    pub fn register(
        &self,
        name: &str,
        hotkey_str: &str,
        callback: HotkeyCallback,
        enabled: bool,
        suppress_override: Option<bool>,
    ) {
        let clean_key = hotkey_str.trim().to_ascii_lowercase();
        let parsed = parse_hotkey(&clean_key);
        let vk = if parsed.is_mouse {
            None
        } else {
            hotkey_to_vk_combo(&clean_key).map(|(vk, _)| vk)
        };

        let (kb_stop, mouse_stop) = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let suppress = suppress_override.unwrap_or(inner.suppress_triggers);
            let use_ll_kb = enabled && !parsed.is_mouse && vk.is_some();

            if !inner.bindings.contains_key(name) {
                inner.binding_order.push(name.to_owned());
            }
            inner.bindings.insert(
                name.to_owned(),
                BindingEntry {
                    name: name.to_owned(),
                    hotkey_str: clean_key,
                    callback,
                    parsed,
                    vk,
                    use_ll_kb,
                    suppress,
                    enabled,
                },
            );
            self.refresh_snapshot_locked(&inner);

            if self.is_running.load(Ordering::Acquire) {
                (
                    self.sync_kb_hook_state_locked(&mut inner),
                    self.sync_mouse_hook_state_locked(&mut inner),
                )
            } else {
                (None, None)
            }
        };
        join_hook_thread(kb_stop);
        join_hook_thread(mouse_stop);
    }

    pub fn start(&self) -> bool {
        let (ok, kb_stop, mouse_stop) = {
            let Ok(mut inner) = self.inner.lock() else {
                return false;
            };
            self.is_running.store(true, Ordering::Release);
            for b in inner.bindings.values_mut() {
                b.use_ll_kb = b.enabled && !b.parsed.is_mouse && b.vk.is_some();
            }
            self.refresh_snapshot_locked(&inner);
            let kb_stop = self.sync_kb_hook_state_locked(&mut inner);
            let mouse_stop = self.sync_mouse_hook_state_locked(&mut inner);

            let needs_kb = inner
                .bindings
                .values()
                .any(|b| b.enabled && !b.parsed.is_mouse && b.vk.is_some());
            let needs_mouse = inner
                .bindings
                .values()
                .any(|b| b.enabled && b.parsed.is_mouse);
            let ok = !self.install_os_hooks
                || ((!needs_kb || inner.kb_hook.is_some())
                    && (!needs_mouse || inner.mouse_hook.is_some()));
            (ok, kb_stop, mouse_stop)
        };
        join_hook_thread(kb_stop);
        join_hook_thread(mouse_stop);
        ok
    }

    pub fn stop(&self) {
        self.is_running.store(false, Ordering::Release);
        let (kb_rt, mouse_rt, workers) = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            for b in inner.bindings.values_mut() {
                b.use_ll_kb = false;
            }
            self.refresh_snapshot_locked(&inner);

            self.shared.chat_guard.reset();
            self.recording_bypass.store(false, Ordering::Release);
            clear_hook_state_slot(true, &self.shared);
            clear_hook_state_slot(false, &self.shared);
            let kb_rt = inner.kb_hook.take();
            let mouse_rt = inner.mouse_hook.take();

            if let Ok(mut tx_slot) = self.shared.callback_tx.lock() {
                *tx_slot = None;
            }
            let workers = std::mem::take(&mut inner.callback_workers);
            (kb_rt, mouse_rt, workers)
        };

        join_hook_thread(kb_rt);
        join_hook_thread(mouse_rt);

        let deadline = Instant::now() + Duration::from_millis(WORKER_JOIN_TIMEOUT_MS);
        for worker in workers {
            let _ = join_handle_until(worker, deadline);
        }
    }

    /// Re-arms `WH_KEYBOARD_LL` in place if no keyboard event was observed for `max_idle`,
    /// recovering silently evicted hooks (e.g., Windows 10 `LowLevelHooksTimeout` during
    /// cutscenes). Strict no-op when `install_os_hooks == false`, stopped, or cooled down.
    pub fn rearm_kb_hook_if_stale(&self, max_idle: Duration) -> bool {
        if !self.install_os_hooks || !self.is_running.load(Ordering::Acquire) {
            return false;
        }
        let now_ms = monotonic_ms();
        let last_evt = LAST_KB_EVENT_MS.load(Ordering::Acquire);
        let idle_ms = now_ms.saturating_sub(last_evt);
        if idle_ms < max_idle.as_millis() as u64 {
            return false;
        }
        let prev_rearm = self.last_rearm_ms.load(Ordering::Acquire);
        if prev_rearm != 0 && now_ms.saturating_sub(prev_rearm) < REARM_COOLDOWN_MS {
            return false;
        }
        let tid = {
            let Ok(inner) = self.inner.lock() else {
                return false;
            };
            let Some(ref kb) = inner.kb_hook else {
                return false;
            };
            kb.thread_id
        };
        if self
            .last_rearm_ms
            .compare_exchange(prev_rearm, now_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        // SAFETY: `tid` is our active `gh-kb-hook` thread running `GetMessageW`.
        unsafe { PostThreadMessageW(tid, WM_APP_REARM_HOOK, WPARAM(0), LPARAM(0)).is_ok() }
    }

    /// Returns a lock-free / try-lock diagnostic snapshot without risking `LowLevelHooksTimeout`.
    pub fn health_snapshot(&self) -> HookHealthSnapshot {
        let now_ms = monotonic_ms();
        let last_evt = LAST_KB_EVENT_MS.load(Ordering::Acquire);
        let last_kb_event_age_ms = if last_evt == 0 {
            None
        } else {
            Some(now_ms.saturating_sub(last_evt))
        };
        let (kb_hook_active, mouse_hook_active, suppress_triggers, lock_busy) =
            match self.inner.try_lock() {
                Ok(inner) => (
                    inner.kb_hook.is_some(),
                    inner.mouse_hook.is_some(),
                    inner.suppress_triggers,
                    false,
                ),
                Err(_) => (
                    kb_hhook_slot().load(Ordering::Acquire) != 0,
                    mouse_hhook_slot().load(Ordering::Acquire) != 0,
                    true,
                    true,
                ),
            };
        let active_bindings_count = self
            .shared
            .bindings
            .try_read()
            .map(|b| b.iter().filter(|e| e.enabled).count())
            .unwrap_or(0);
        HookHealthSnapshot {
            is_running: self.is_running.load(Ordering::Acquire),
            install_os_hooks: self.install_os_hooks,
            kb_hook_active,
            mouse_hook_active,
            kb_events_seen: KB_EVENTS_SEEN.load(Ordering::Relaxed),
            last_kb_event_age_ms,
            kb_rearm_count: KB_REARM_COUNT.load(Ordering::Relaxed),
            kb_try_read_skips: KB_TRY_READ_SKIPS.load(Ordering::Relaxed),
            dispatch_count: DISPATCH_COUNT.load(Ordering::Relaxed),
            dispatch_fallback_count: DISPATCH_FALLBACK_COUNT.load(Ordering::Relaxed),
            suppress_triggers,
            active_bindings_count,
            lock_busy,
        }
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        let (kb_stop, mouse_stop) = {
            let Ok(mut inner) = self.inner.lock() else {
                return false;
            };
            let Some(entry) = inner.bindings.get_mut(name) else {
                return false;
            };
            entry.enabled = enabled;
            entry.use_ll_kb = enabled && !entry.parsed.is_mouse && entry.vk.is_some();
            self.refresh_snapshot_locked(&inner);

            if self.is_running.load(Ordering::Acquire) {
                (
                    self.sync_kb_hook_state_locked(&mut inner),
                    self.sync_mouse_hook_state_locked(&mut inner),
                )
            } else {
                (None, None)
            }
        };
        join_hook_thread(kb_stop);
        join_hook_thread(mouse_stop);
        true
    }

    pub fn set_suppress_triggers(&self, enabled: bool) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.suppress_triggers = enabled;
        for b in inner.bindings.values_mut() {
            b.suppress = enabled;
        }
        self.refresh_snapshot_locked(&inner);
    }

    pub fn set_should_suppress(&self, callback: Option<ShouldSuppressFn>) {
        if let Ok(mut g) = self.shared.should_suppress.write() {
            *g = callback;
        }
    }

    /// Temporarily bypasses all hotkey matching and suppression while the user is recording
    /// a new hotkey binding in settings. Paired/orphaned keyups for already-suppressed VKs are
    /// still cleared and swallowed in the keyboard hook so no key can remain trapped down.
    pub fn set_recording_bypass(&self, active: bool) {
        self.recording_bypass.store(active, Ordering::Release);
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_KB_RECORDING_BYPASS.store(active, Ordering::Release);
        }
        if self.shared.is_active_mouse_owner.load(Ordering::Acquire) {
            ACTIVE_MOUSE_RECORDING_BYPASS.store(active, Ordering::Release);
        }
    }

    /// Updates Layer-2 visual chat-UI open state (pushed lock-free from the tracking loop).
    pub fn set_chat_ui_open(&self, open: bool) {
        self.shared.chat_guard.set_visual_open(open);
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_CHAT_GUARD.set_visual_open(open);
        }
    }

    /// Returns whether Layer-2 visual chat-UI state is currently open.
    pub fn is_chat_ui_open(&self) -> bool {
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_CHAT_GUARD.is_visual_open()
        } else {
            self.shared.chat_guard.is_visual_open()
        }
    }

    /// Enables or disables both layers of the chat-UI hotkey guard (defaults to `true`).
    pub fn set_chat_guard_enabled(&self, enabled: bool) {
        self.shared.chat_guard.set_enabled(enabled);
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_CHAT_GUARD.set_enabled(enabled);
        }
    }

    /// Returns whether the chat-UI hotkey guard is currently enabled.
    pub fn is_chat_guard_enabled(&self) -> bool {
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_CHAT_GUARD.is_enabled()
        } else {
            self.shared.chat_guard.is_enabled()
        }
    }

    /// Returns whether either Layer-1 (Enter prime) or Layer-2 (visual open) is actively guarding.
    pub fn is_chat_guard_active(&self) -> bool {
        let now_ms = monotonic_ms();
        if self.shared.is_active_kb_owner.load(Ordering::Acquire) {
            ACTIVE_CHAT_GUARD.is_active_at(now_ms)
        } else {
            self.shared.chat_guard.is_active_at(now_ms)
        }
    }

    pub fn update_binding(&self, name: &str, new_hotkey_str: &str) -> bool {
        let clean = new_hotkey_str.trim().to_ascii_lowercase();
        if clean.is_empty() {
            return false;
        }
        let parsed = parse_hotkey(&clean);
        let vk = if parsed.is_mouse {
            None
        } else {
            hotkey_to_vk_combo(&clean).map(|(vk, _)| vk)
        };
        if !parsed.is_mouse && vk.is_none() {
            return false;
        }

        let (kb_stop, mouse_stop) = {
            let Ok(mut inner) = self.inner.lock() else {
                return false;
            };
            let Some(entry) = inner.bindings.get_mut(name) else {
                return false;
            };
            entry.hotkey_str = clean;
            entry.parsed = parsed;
            entry.vk = vk;
            entry.use_ll_kb = entry.enabled && !entry.parsed.is_mouse && entry.vk.is_some();
            self.refresh_snapshot_locked(&inner);

            if self.is_running.load(Ordering::Acquire) {
                (
                    self.sync_kb_hook_state_locked(&mut inner),
                    self.sync_mouse_hook_state_locked(&mut inner),
                )
            } else {
                (None, None)
            }
        };
        join_hook_thread(kb_stop);
        join_hook_thread(mouse_stop);
        true
    }

    pub fn update_hotkey(&self, new_hotkey_str: &str) -> bool {
        let target = {
            let Ok(inner) = self.inner.lock() else {
                return false;
            };
            if inner.bindings.contains_key("nav_mark") {
                Some("nav_mark".to_owned())
            } else {
                inner.binding_order.first().cloned()
            }
        };
        match target {
            Some(name) => self.update_binding(&name, new_hotkey_str),
            None => false,
        }
    }

    pub fn get_display_name(&self, name: &str) -> String {
        let Ok(inner) = self.inner.lock() else {
            return "NONE".to_owned();
        };
        if let Some(b) = inner.bindings.get(name) {
            return format_display_name(&b.hotkey_str);
        }
        if let Some(first_name) = inner.binding_order.first()
            && let Some(b) = inner.bindings.get(first_name)
        {
            return format_display_name(&b.hotkey_str);
        }
        "NONE".to_owned()
    }

    pub fn get_hotkey_str(&self, name: &str) -> String {
        let Ok(inner) = self.inner.lock() else {
            return String::new();
        };
        inner
            .bindings
            .get(name)
            .map(|b| b.hotkey_str.clone())
            .unwrap_or_default()
    }

    pub fn is_kb_hook_active(&self) -> bool {
        self.inner.lock().is_ok_and(|g| g.kb_hook.is_some())
    }

    pub fn is_mouse_hook_active(&self) -> bool {
        self.inner.lock().is_ok_and(|g| g.mouse_hook.is_some())
    }

    pub fn binding_enabled(&self, name: &str) -> Option<bool> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.bindings.get(name).map(|b| b.enabled))
    }

    pub fn binding_suppress(&self, name: &str) -> Option<bool> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.bindings.get(name).map(|b| b.suppress))
    }
}

impl Drop for UnifiedHotkeyManager {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn parse_hotkey_and_display_name_parity() {
        let p = parse_hotkey("Shift+Alt+K");
        assert!(!p.is_mouse);
        assert_eq!(p.main_key, "k");
        assert_eq!(p.clean_str, "alt+shift+k");

        let pm = parse_hotkey("alt+xbutton1");
        assert!(pm.is_mouse);
        assert_eq!(pm.mouse_btn.as_deref(), Some("mouse4"));
        assert_eq!(pm.clean_str, "alt+mouse4");

        assert_eq!(
            format_display_name("alt+mouse4"),
            format_hotkey_display_name("alt+mouse4")
        );
        assert_eq!(
            gh_core::protocol::format_hotkey_display_name_lang("alt+mouse4", Some("vi")),
            "Alt + Mouse 4 (Chuột hông)"
        );
        assert_eq!(
            gh_core::protocol::format_hotkey_display_name_lang("middle", Some("vi")),
            "Chuột giữa (Con lăn)"
        );
        assert_eq!(
            gh_core::protocol::format_hotkey_display_name_lang("right", Some("vi")),
            "Chuột phải"
        );
        assert_eq!(
            gh_core::protocol::format_hotkey_display_name_lang("alt+mouse4", Some("ja")),
            "Alt + マウス4 (サイドボタン)"
        );
        assert_eq!(format_display_name(""), "");
    }

    #[test]
    fn sandbox_manager_tracks_bindings_without_installing_os_hooks() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        mgr.register("nav_mark", "f9", Arc::new(|| {}), true, None);
        mgr.register("switch", "mouse5", Arc::new(|| {}), true, None);

        assert!(mgr.start(), "start must succeed without OS hooks");
        assert!(!mgr.is_kb_hook_active());
        assert!(!mgr.is_mouse_hook_active());

        // Bookkeeping & rebinding behave exactly like the hooked manager.
        assert!(mgr.set_enabled("switch", false));
        assert!(mgr.update_binding("nav_mark", "alt+shift+k"));
        assert_eq!(mgr.get_display_name("nav_mark"), "Alt + Shift + K");
        assert!(mgr.update_hotkey("mouse4"));
        assert_eq!(mgr.get_hotkey_str("nav_mark"), "mouse4");
        assert!(!mgr.is_kb_hook_active());
        assert!(!mgr.is_mouse_hook_active());
        mgr.stop();
    }

    #[test]
    fn hook_lifecycle_lazy_enable_disable_and_live_rebind() {
        // Real OS hooks on purpose (hook lifecycle); runs exclusively via nextest `desktop-hooks`.
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, Some(Arc::new(|_| false)), true);
        mgr.register("nav_mark", "f9", Arc::new(|| {}), true, None);
        mgr.register("switch", "mouse5", Arc::new(|| {}), false, None);

        assert!(mgr.start());
        assert!(mgr.is_kb_hook_active());
        assert!(
            !mgr.is_mouse_hook_active(),
            "mouse hook must stay uninstalled while switch binding is disabled"
        );
        assert_eq!(mgr.get_display_name("nav_mark"), "F9");
        assert_eq!(mgr.get_display_name("missing_action"), "F9");

        // Enabling mouse binding installs WH_MOUSE_LL; disabling removes it.
        assert!(mgr.set_enabled("switch", true));
        assert!(mgr.is_mouse_hook_active());
        assert!(mgr.set_enabled("switch", false));
        assert!(!mgr.is_mouse_hook_active());

        // Toggling suppression & live rebind keeps KB hook alive
        mgr.set_suppress_triggers(false);
        assert_eq!(mgr.binding_suppress("nav_mark"), Some(false));
        mgr.set_suppress_triggers(true);
        assert_eq!(mgr.binding_suppress("nav_mark"), Some(true));

        assert!(mgr.update_binding("nav_mark", "alt+shift+k"));
        assert_eq!(mgr.get_hotkey_str("nav_mark"), "alt+shift+k");
        assert_eq!(mgr.get_display_name("nav_mark"), "Alt + Shift + K");
        assert!(mgr.is_kb_hook_active());

        // Switching nav_mark to mouse removes KB hook and installs mouse hook
        assert!(mgr.update_hotkey("mouse4"));
        assert!(!mgr.is_kb_hook_active());
        assert!(mgr.is_mouse_hook_active());

        mgr.stop();
        assert!(!mgr.is_kb_hook_active());
        assert!(!mgr.is_mouse_hook_active());
    }

    #[test]
    fn trigger_only_vk_suppression_logic_respects_modifiers_repeats_and_gating() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let bindings = vec![BindingSnapshot {
            name: "nav_mark".to_owned(),
            callback: Arc::new(move || {
                hits_cb.fetch_add(1, Ordering::Relaxed);
            }),
            is_mouse: false,
            mouse_btn: None,
            has_alt: true,
            has_ctrl: false,
            has_shift: false,
            vk: Some(0x4B), // 'K'
            use_ll_kb: true,
            suppress: true,
            enabled: true,
        }];
        let mut suppressed = HashSet::new();

        // 1. VK_PACKET and modifier VKs are always passed through and never added to suppressed_vks
        let pkt = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            u32::from(VK_PACKET.0),
            true,
            false,
            true,
            false,
            false,
            None,
            false,
        );
        assert_eq!(pkt.action, KbHookAction::PassToNextHook);
        assert!(pkt.callbacks.is_empty());

        for &mod_vk in &MODIFIER_VKS {
            let m = evaluate_kb_event(
                &bindings,
                &mut suppressed,
                mod_vk,
                true,
                false,
                true,
                false,
                false,
                None,
                false,
            );
            assert_eq!(m.action, KbHookAction::PassToNextHook);
            assert!(!suppressed.contains(&mod_vk));
        }

        // 2. When should_suppress returns false, callback fires WITHOUT suppressing trigger key
        let gate_off: ShouldSuppressFn = Arc::new(|_| false);
        let pass_d = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x4B,
            true,
            false,
            true,
            false,
            false,
            Some(&gate_off),
            false,
        );
        assert_eq!(pass_d.action, KbHookAction::PassToNextHook);
        assert_eq!(pass_d.callbacks.len(), 1);
        pass_d.callbacks[0]();
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert!(!suppressed.contains(&0x4B));

        // 3. When should_suppress returns true, initial down fires callback & suppresses trigger VK
        let gate_on: ShouldSuppressFn = Arc::new(|_| true);
        let sup_d = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x4B,
            true,
            false,
            true,
            false,
            false,
            Some(&gate_on),
            false,
        );
        assert_eq!(sup_d.action, KbHookAction::SuppressTrigger);
        assert_eq!(sup_d.callbacks.len(), 1);
        assert!(suppressed.contains(&0x4B));

        // 4. Auto-repeat keydown while VK is suppressed is suppressed WITHOUT re-firing callback
        let rep = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x4B,
            true,
            false,
            true,
            false,
            false,
            Some(&gate_on),
            false,
        );
        assert_eq!(rep.action, KbHookAction::SuppressTrigger);
        assert!(rep.callbacks.is_empty());

        // 5. Matching keyup consumes suppressed VK and suppresses orphaned keyup
        let up = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x4B,
            false,
            true,
            true,
            false,
            false,
            Some(&gate_on),
            false,
        );
        assert_eq!(up.action, KbHookAction::SuppressTrigger);
        assert!(!suppressed.contains(&0x4B));

        // Subsequent unrelated keyup passes through
        let up2 = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x4B,
            false,
            true,
            true,
            false,
            false,
            Some(&gate_on),
            false,
        );
        assert_eq!(up2.action, KbHookAction::PassToNextHook);
    }

    /// Players hold Shift to sprint: Alt+Shift+<key> must still run the Alt hotkey and keep the
    /// key from the game, unless the user bound Alt+Shift+<key> to something else.
    #[test]
    fn sprinting_with_shift_still_fires_and_swallows_alt_hotkeys() {
        let fired: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let bind = |name: &'static str, vk: u32, shift: bool| {
            let log = Arc::clone(&fired);
            BindingSnapshot {
                name: name.to_owned(),
                callback: Arc::new(move || log.lock().unwrap().push(name)),
                is_mouse: false,
                mouse_btn: None,
                has_alt: true,
                has_ctrl: false,
                has_shift: shift,
                vk: Some(vk),
                use_ll_kb: true,
                suppress: true,
                enabled: true,
            }
        };
        const VK_F2: u32 = 0x71;
        const VK_X: u32 = 0x58;
        let bindings = vec![
            bind("nav_unlock", VK_F2, false),
            bind("nav_toggle", VK_X, false),
            bind("custom_alt_shift_x", VK_X, true),
        ];
        let game_in_front: ShouldSuppressFn = Arc::new(|_| true);
        let game_behind: ShouldSuppressFn = Arc::new(|_| false);
        // (vk, alt, ctrl, shift, gate) -> (action, names fired)
        let press = |vk: u32, alt: bool, ctrl: bool, shift: bool, gate: &ShouldSuppressFn| {
            fired.lock().unwrap().clear();
            let mut suppressed = HashSet::new();
            let d = evaluate_kb_event(
                &bindings, &mut suppressed, vk, true, false, alt, ctrl, shift, Some(gate), false,
            );
            for cb in &d.callbacks {
                cb();
            }
            let up = evaluate_kb_event(
                &bindings, &mut suppressed, vk, false, true, alt, ctrl, shift, Some(gate), false,
            );
            assert_eq!(up.action, d.action, "keyup must follow keydown for vk={vk:#x}");
            (d.action, fired.lock().unwrap().clone())
        };

        // Sprinting (Shift held) + Alt+F2: Cancel lock runs, F2 (Co-op) never reaches the game.
        assert_eq!(
            press(VK_F2, true, false, true, &game_in_front),
            (KbHookAction::SuppressTrigger, vec!["nav_unlock"])
        );
        // A binding the user put on Alt+Shift+X wins over Alt+X.
        assert_eq!(
            press(VK_X, true, false, true, &game_in_front),
            (KbHookAction::SuppressTrigger, vec!["custom_alt_shift_x"])
        );
        assert_eq!(
            press(VK_X, true, false, false, &game_in_front),
            (KbHookAction::SuppressTrigger, vec!["nav_toggle"])
        );
        // Shift alone, or Ctrl+Alt (AltGr), is not the hotkey: the game keeps the key.
        assert_eq!(
            press(VK_F2, false, false, true, &game_in_front),
            (KbHookAction::PassToNextHook, vec![])
        );
        assert_eq!(
            press(VK_F2, true, true, false, &game_in_front),
            (KbHookAction::PassToNextHook, vec![])
        );
        // Game not in front: the hotkey runs and the key goes on to the focused window.
        assert_eq!(
            press(VK_F2, true, false, true, &game_behind),
            (KbHookAction::PassToNextHook, vec!["nav_unlock"])
        );
    }

    #[test]
    fn lost_keyup_auto_recovers_on_focus_change_grace_or_ttl() {
        let hits = Arc::new(AtomicU64::new(0));
        let hits_cb = Arc::clone(&hits);
        let bindings = vec![BindingSnapshot {
            name: "nav_mark".to_owned(),
            callback: Arc::new(move || {
                hits_cb.fetch_add(1, Ordering::Relaxed);
            }),
            is_mouse: false,
            mouse_btn: None,
            has_alt: true,
            has_ctrl: false,
            has_shift: false,
            vk: Some(0x46), // 'F'
            use_ll_kb: true,
            suppress: true,
            enabled: true,
        }];
        let gate_on: ShouldSuppressFn = Arc::new(|_| true);
        let mut tracker = SuppressedKeyTracker::default();
        let hwnd_game: isize = 0x1001;
        let hwnd_notepad: isize = 0x2002;

        // 1. Suppress Alt+F on game window at t=1000 (WM_KEYUP subsequently lost via UIPI/UAC).
        let d1 = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            true,
            false,
            false,
            1000,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert_eq!(d1.action, KbHookAction::SuppressTrigger);
        assert!(tracker.contains(0x46));
        assert_eq!(d1.callbacks.len(), 1);

        // 2. Same window + sloppy Alt lift 60ms later -> auto-repeat still suppressed!
        let rep = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            false,
            false,
            false,
            1060,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert_eq!(rep.action, KbHookAction::SuppressTrigger);
        assert!(rep.callbacks.is_empty());

        // 3. Focus switched to Notepad & user types bare 'F' (mods differ) -> immediate recovery!
        let pass_notepad = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            false,
            false,
            false,
            1100,
            hwnd_notepad,
            Some(&gate_on),
            false,
        );
        assert_eq!(pass_notepad.action, KbHookAction::PassToNextHook);
        assert!(!tracker.contains(0x46));

        // 4. Suppress Alt+F again at t=2000, lose KEYUP, hold past MAX_HOLD_MS (2000ms) -> auto-evicts!
        let d2 = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            true,
            false,
            false,
            2000,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert_eq!(d2.action, KbHookAction::SuppressTrigger);
        let pass_ttl = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            false,
            false,
            false,
            4050,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert_eq!(pass_ttl.action, KbHookAction::PassToNextHook);
        assert!(!tracker.contains(0x46));

        // 5. Rearm stale pruning clears lost suppressions after focus shift / TTL.
        let _ = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            true,
            false,
            false,
            5000,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert!(!tracker.is_empty());
        tracker.prune_all_stale(5500, hwnd_notepad);
        assert!(tracker.is_empty());
    }

    #[test]
    fn all_8_action_bindings_register_cleanly() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, true);
        let defaults = [
            ("debug", "alt+f12", true),
            ("switch", "alt+q", false),
            ("nav_mark", "alt+k", true),
            ("nav_undo", "alt+shift+k", true),
            ("nav_guide", "alt+h", true),
            ("nav_next", "alt+n", true),
            ("nav_layout", "alt+shift+h", true),
            ("nav_toggle", "alt+x", true),
        ];
        for (idx, &(name, hk, enabled)) in defaults.iter().enumerate() {
            assert_eq!(name, HOTKEY_ACTION_NAMES[idx]);
            mgr.register(name, hk, Arc::new(|| {}), enabled, None);
            assert_eq!(mgr.get_hotkey_str(name), hk);
            assert_eq!(mgr.binding_enabled(name), Some(enabled));
        }
    }

    #[test]
    fn stop_does_not_deadlock_when_in_flight_callback_reads_manager() {
        let mgr = Arc::new(UnifiedHotkeyManager::with_os_hooks(true, None, true));
        let entered = Arc::new(AtomicBool::new(false));
        let proceed = Arc::new(AtomicBool::new(false));

        let mgr_cb = Arc::clone(&mgr);
        let entered_cb = Arc::clone(&entered);
        let proceed_cb = Arc::clone(&proceed);
        mgr.register(
            "nav_mark",
            "f9",
            Arc::new(move || {
                entered_cb.store(true, Ordering::Release);
                while !proceed_cb.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                let _ = mgr_cb.get_display_name("nav_mark");
                let _ = mgr_cb.set_enabled("nav_mark", false);
            }),
            true,
            None,
        );
        assert!(mgr.start());

        // Dispatch the callback on gh-hotkey-dispatch, wait until it is executing, then invoke
        // stop() on another thread so stop() reaches worker.join() before releasing the callback.
        let snap_cb = mgr.shared.bindings.read().expect("bindings")[0]
            .callback
            .clone();
        mgr.shared.dispatch_callback(snap_cb);
        while !entered.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let mgr_stop = Arc::clone(&mgr);
        let stopper = std::thread::spawn(move || {
            mgr_stop.stop();
        });
        std::thread::sleep(Duration::from_millis(20));
        proceed.store(true, Ordering::Release);
        stopper.join().expect("stop() must not deadlock with re-entrant callback");
        assert!(!mgr.is_kb_hook_active());
    }

    #[test]
    fn vk_mask_tracks_enabled_bindings_and_clears_on_stop() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        mgr.register("debug", "alt+f12", Arc::new(|| {}), true, None);
        mgr.register("nav_mark", "alt+f", Arc::new(|| {}), true, None);

        let f12_vk = 0x7Bu32;
        let f_vk = 0x46u32;
        let w_vk = 0x57u32;
        let has_vk = |vk: u32| -> bool {
            let word = mgr.shared.kb_vk_mask[(vk >> 6) as usize].load(Ordering::Acquire);
            ((word >> (vk & 63)) & 1) != 0
        };
        assert!(has_vk(f12_vk));
        assert!(has_vk(f_vk));
        assert!(!has_vk(w_vk));

        assert!(mgr.set_enabled("nav_mark", false));
        assert!(!has_vk(f_vk));
        assert!(has_vk(f12_vk));

        mgr.stop();
        assert!(!has_vk(f12_vk));
    }

    #[test]
    fn worker_pool_runs_fast_callback_when_another_blocks_and_stop_is_bounded() {
        let mgr = Arc::new(UnifiedHotkeyManager::with_os_hooks(true, None, false));
        let blocker_entered = Arc::new(AtomicBool::new(false));
        let blocker_release = Arc::new(AtomicBool::new(false));
        let fast_ran = Arc::new(AtomicBool::new(false));

        let be = Arc::clone(&blocker_entered);
        let br = Arc::clone(&blocker_release);
        mgr.register(
            "slow",
            "f9",
            Arc::new(move || {
                be.store(true, Ordering::Release);
                while !br.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }),
            true,
            None,
        );
        let fr = Arc::clone(&fast_ran);
        mgr.register(
            "fast",
            "f10",
            Arc::new(move || {
                fr.store(true, Ordering::Release);
            }),
            true,
            None,
        );

        {
            let mut inner = mgr.inner.lock().unwrap();
            mgr.ensure_callback_worker_locked(&mut inner);
        }
        let snaps = mgr.shared.bindings.read().unwrap().clone();
        mgr.shared.dispatch_callback(Arc::clone(&snaps[0].callback));
        while !blocker_entered.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        mgr.shared.dispatch_callback(Arc::clone(&snaps[1].callback));
        let fast_deadline = Instant::now() + Duration::from_secs(1);
        while !fast_ran.load(Ordering::Acquire) && Instant::now() < fast_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            fast_ran.load(Ordering::Acquire),
            "fast hotkey must not be head-of-line blocked by a slow action"
        );

        let stop_t0 = Instant::now();
        mgr.stop();
        assert!(
            stop_t0.elapsed() < Duration::from_millis(1800),
            "stop() must bound worker join even when a callback is wedged"
        );
        blocker_release.store(true, Ordering::Release);
    }

    #[test]
    fn rearm_kb_hook_if_stale_respects_sandbox_and_cooldown() {
        let sandbox_mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        sandbox_mgr.register("nav_mark", "f9", Arc::new(|| {}), true, None);
        assert!(sandbox_mgr.start());
        assert!(!sandbox_mgr.rearm_kb_hook_if_stale(Duration::ZERO));
        sandbox_mgr.stop();
    }

    #[test]
    fn health_snapshot_is_non_blocking_even_under_inner_lock() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        mgr.register("nav_mark", "alt+f", Arc::new(|| {}), true, None);
        mgr.register("debug", "alt+f12", Arc::new(|| {}), false, None);
        assert!(mgr.start());

        let snap = mgr.health_snapshot();
        assert!(snap.is_running);
        assert!(!snap.install_os_hooks);
        assert_eq!(snap.active_bindings_count, 1);
        assert!(!snap.lock_busy);

        let _held = mgr.inner.lock().unwrap();
        let busy_snap = mgr.health_snapshot();
        assert!(busy_snap.lock_busy);
        drop(_held);

        mgr.stop();
    }

    #[test]
    fn build_kb_masks_tracks_modifiers_and_alt_shift_takeover() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        mgr.register("nav_next", "alt+e", Arc::new(|| {}), true, None);
        mgr.register("combo_f", "ctrl+shift+f", Arc::new(|| {}), true, None);

        let e_vk = 0x45usize;
        let f_vk = 0x46usize;
        let e_mods = mgr.shared.kb_mod_mask[e_vk].load(Ordering::Acquire);
        let f_mods = mgr.shared.kb_mod_mask[f_vk].load(Ordering::Acquire);

        let bit = |alt: bool, ctrl: bool, shift: bool| -> u8 {
            1u8 << kb_mod_combo_index(alt, ctrl, shift)
        };

        // Alt+E matches Alt+E AND Alt+Shift+E (sprint takeover), rejects bare/Ctrl/Shift/Ctrl+Shift/Ctrl+Alt.
        assert_ne!(e_mods & bit(true, false, false), 0);
        assert_ne!(e_mods & bit(true, false, true), 0);
        assert_eq!(e_mods & bit(false, false, false), 0);
        assert_eq!(e_mods & bit(false, true, false), 0);
        assert_eq!(e_mods & bit(false, false, true), 0);
        assert_eq!(e_mods & bit(false, true, true), 0);
        assert_eq!(e_mods & bit(true, true, false), 0);

        // Ctrl+Shift+F matches only Ctrl+Shift+F.
        assert_ne!(f_mods & bit(false, true, true), 0);
        assert_eq!(f_mods & bit(false, true, false), 0);
        assert_eq!(f_mods & bit(true, true, true), 0);

        // Disabling clears both VK word bit and modifier mask byte.
        assert!(mgr.set_enabled("nav_next", false));
        assert_eq!(mgr.shared.kb_mod_mask[e_vk].load(Ordering::Acquire), 0);
        let word = mgr.shared.kb_vk_mask[e_vk >> 6].load(Ordering::Acquire);
        assert_eq!((word >> (e_vk & 63)) & 1, 0);

        // Re-enabling restores bits; rebinding to Alt+G clears E and sets G; disabling clears completely.
        assert!(mgr.set_enabled("nav_next", true));
        assert_ne!(mgr.shared.kb_mod_mask[e_vk].load(Ordering::Acquire), 0);
        assert!(mgr.update_binding("nav_next", "alt+g"));
        assert_eq!(mgr.shared.kb_mod_mask[e_vk].load(Ordering::Acquire), 0);
        assert_ne!(mgr.shared.kb_mod_mask[0x47].load(Ordering::Acquire), 0);
        assert!(mgr.set_enabled("nav_next", false));
        assert!(mgr.set_enabled("combo_f", false));
        assert_eq!(mgr.shared.kb_mod_mask[0x47].load(Ordering::Acquire), 0);
        assert_eq!(mgr.shared.kb_mod_mask[f_vk].load(Ordering::Acquire), 0);
    }

    #[test]
    fn chat_prime_on_enter_blocks_gameplay_within_280ms_and_allows_after() {
        let guard = ChatUiHotkeyGuard::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let bindings = vec![BindingSnapshot {
            name: "nav_mark".to_owned(),
            callback: Arc::new(move || {
                hits_cb.fetch_add(1, Ordering::Relaxed);
            }),
            is_mouse: false,
            mouse_btn: None,
            has_alt: true,
            has_ctrl: false,
            has_shift: false,
            vk: Some(0x46), // 'F'
            use_ll_kb: true,
            suppress: true,
            enabled: true,
        }];
        let gate_on: ShouldSuppressFn = Arc::new(|_| true);
        let mut suppressed = HashSet::new();

        // Enter pressed at t = 1000 -> prime active in [1000, 1280).
        guard.observe_key_down(u32::from(VK_RETURN.0), 1000);
        assert!(guard.is_active_at(1000));
        assert!(guard.is_active_at(1279));
        assert!(!guard.is_active_at(1280));

        // Within 280 ms window: nav_mark is blocked, NOT suppressed, NOT added to suppressed_vks.
        let d_blocked = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x46,
            true,
            false,
            true,
            false,
            false,
            Some(&gate_on),
            guard.is_active_at(1150),
        );
        assert_eq!(d_blocked.action, KbHookAction::PassToNextHook);
        assert!(d_blocked.callbacks.is_empty());
        assert!(!suppressed.contains(&0x46));

        // After 280 ms window expires: nav_mark fires and suppresses normally.
        let d_allowed = evaluate_kb_event(
            &bindings,
            &mut suppressed,
            0x46,
            true,
            false,
            true,
            false,
            false,
            Some(&gate_on),
            guard.is_active_at(1280),
        );
        assert_eq!(d_allowed.action, KbHookAction::SuppressTrigger);
        assert_eq!(d_allowed.callbacks.len(), 1);
        d_allowed.callbacks[0]();
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert!(suppressed.contains(&0x46));
    }

    #[test]
    fn chat_escape_immediately_cancels_prime_and_visual_open() {
        let guard = ChatUiHotkeyGuard::new();
        guard.observe_key_down(u32::from(VK_RETURN.0), 5000);
        guard.set_visual_open(true);
        assert!(guard.is_visual_open());
        assert!(guard.is_active_at(5050));

        // VK_ESCAPE clears both Layer-1 prime and Layer-2 visual-open immediately.
        guard.observe_key_down(u32::from(VK_ESCAPE.0), 5060);
        assert!(!guard.is_visual_open());
        assert!(!guard.is_active_at(5060));
        assert!(!guard.is_active_at(5100));
    }

    #[test]
    fn chat_visual_open_blocks_gameplay_but_allows_exempt_actions() {
        let fired: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let mk = |name: &'static str, vk: u32| {
            let log = Arc::clone(&fired);
            BindingSnapshot {
                name: name.to_owned(),
                callback: Arc::new(move || log.lock().unwrap().push(name)),
                is_mouse: false,
                mouse_btn: None,
                has_alt: true,
                has_ctrl: false,
                has_shift: false,
                vk: Some(vk),
                use_ll_kb: true,
                suppress: true,
                enabled: true,
            }
        };
        let bindings = vec![
            mk("nav_mark", 0x46),     // F
            mk("nav_next", 0x45),     // E
            mk("route_next", 0x75),   // F6
            mk("debug", 0x7B),        // F12 (exempt)
            mk("nav_toggle", 0x58),   // X (exempt)
            mk("radar_toggle", 0xC0), // ` (exempt)
        ];
        let gate_on: ShouldSuppressFn = Arc::new(|_| true);

        // Verify exemption classification directly.
        for exempt in [
            "debug",
            "switch",
            "nav_toggle",
            "radar_toggle",
            "world_map_toggle",
            "edit_mode_cancel",
            "dev_record_toggle",
        ] {
            assert!(action_exempt_from_chat_guard(exempt), "{exempt} should be exempt");
        }
        for guarded in [
            "nav_mark",
            "nav_undo",
            "nav_guide",
            "nav_guide_next",
            "nav_next",
            "nav_unlock",
            "nav_detour",
            "nav_floor",
            "route_prev",
            "route_next",
            "route_stop",
            "nav_layout",
        ] {
            assert!(!action_exempt_from_chat_guard(guarded), "{guarded} should be guarded");
        }

        let mgr = UnifiedHotkeyManager::with_os_hooks(true, None, false);
        mgr.set_chat_ui_open(true);
        assert!(mgr.is_chat_ui_open());
        assert!(mgr.is_chat_guard_active());

        let mut suppressed = HashSet::new();
        for blocked_vk in [0x46u32, 0x45, 0x75] {
            let d = evaluate_kb_event(
                &bindings,
                &mut suppressed,
                blocked_vk,
                true,
                false,
                true,
                false,
                false,
                Some(&gate_on),
                mgr.is_chat_guard_active(),
            );
            assert_eq!(d.action, KbHookAction::PassToNextHook);
            assert!(d.callbacks.is_empty());
            assert!(!suppressed.contains(&blocked_vk));
        }

        for (exempt_vk, expected_name) in [(0x7Bu32, "debug"), (0x58, "nav_toggle"), (0xC0, "radar_toggle")] {
            fired.lock().unwrap().clear();
            let d = evaluate_kb_event(
                &bindings,
                &mut suppressed,
                exempt_vk,
                true,
                false,
                true,
                false,
                false,
                Some(&gate_on),
                mgr.is_chat_guard_active(),
            );
            assert_eq!(d.action, KbHookAction::SuppressTrigger);
            assert_eq!(d.callbacks.len(), 1);
            d.callbacks[0]();
            assert_eq!(*fired.lock().unwrap(), vec![expected_name]);
            let up = evaluate_kb_event(
                &bindings,
                &mut suppressed,
                exempt_vk,
                false,
                true,
                true,
                false,
                false,
                Some(&gate_on),
                mgr.is_chat_guard_active(),
            );
            assert_eq!(up.action, KbHookAction::SuppressTrigger);
        }

        // Disabling chat guard allows guarded actions even while visual_open is true; stop() resets.
        mgr.set_chat_guard_enabled(false);
        assert!(!mgr.is_chat_guard_active());
        mgr.set_chat_guard_enabled(true);
        assert!(mgr.is_chat_guard_active());
        mgr.stop();
        assert!(!mgr.is_chat_ui_open());
        assert!(!mgr.is_chat_guard_active());
    }

    #[test]
    fn suppressed_key_before_chat_opens_still_swallows_and_releases_keyup() {
        let bindings = vec![BindingSnapshot {
            name: "nav_mark".to_owned(),
            callback: Arc::new(|| {}),
            is_mouse: false,
            mouse_btn: None,
            has_alt: true,
            has_ctrl: false,
            has_shift: false,
            vk: Some(0x46), // 'F'
            use_ll_kb: true,
            suppress: true,
            enabled: true,
        }];
        let gate_on: ShouldSuppressFn = Arc::new(|_| true);
        let mut tracker = SuppressedKeyTracker::default();
        let hwnd_game: isize = 0x1001;

        // 1. Keydown BEFORE chat opens -> suppressed & tracked.
        let down = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            true,
            false,
            false,
            1000,
            hwnd_game,
            Some(&gate_on),
            false,
        );
        assert_eq!(down.action, KbHookAction::SuppressTrigger);
        assert!(tracker.contains(0x46));

        // 2. Chat opens while key is still held, then keyup arrives -> MUST still clear & swallow!
        let up = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            false,
            true,
            true,
            false,
            false,
            1050,
            hwnd_game,
            Some(&gate_on),
            true,
        );
        assert_eq!(up.action, KbHookAction::SuppressTrigger);
        assert!(up.callbacks.is_empty());
        assert!(
            !tracker.contains(0x46),
            "suppressed keyup must be cleared even after chat opens"
        );

        // 3. Subsequent keypress while chat is open passes straight through to chat input.
        let typing = evaluate_kb_event_tracked(
            &bindings,
            &mut tracker,
            0x46,
            true,
            false,
            true,
            false,
            false,
            1100,
            hwnd_game,
            Some(&gate_on),
            true,
        );
        assert_eq!(typing.action, KbHookAction::PassToNextHook);
        assert!(typing.callbacks.is_empty());
        assert!(!tracker.contains(0x46));
    }

    #[test]
    fn recording_bypass_passes_bound_combos_and_releases_suppressed_keyup() {
        let mgr = UnifiedHotkeyManager::with_os_hooks(true, Some(Arc::new(|_| true)), false);
        let (tx, rx) = mpsc::channel::<()>();
        mgr.register(
            "nav_mark",
            "alt+f",
            Arc::new(move || {
                let _ = tx.send(());
            }),
            true,
            None,
        );
        assert!(mgr.start());

        let fire_alt_f = |is_down: bool, is_up: bool| {
            handle_kb_event_with_hooks(
                0x46,
                is_down,
                is_up,
                false,
                &mgr.recording_bypass,
                &mgr.shared.chat_guard,
                |vk| {
                    let word = mgr.shared.kb_vk_mask[(vk >> 6) as usize].load(Ordering::Acquire);
                    ((word >> (vk & 63)) & 1) != 0
                },
                |vk, mod_idx| {
                    (mgr.shared.kb_mod_mask[vk as usize].load(Ordering::Acquire) & (1u8 << mod_idx))
                        != 0
                },
                || (true, false, false),
                || Some(Arc::clone(&mgr.shared)),
            )
        };

        // Ensure clean thread-local suppressed state before test.
        HOOK_SUPPRESSED_KEYS.with(|c| {
            c.borrow_mut().clear();
            set_suppressed_count(0);
        });

        // 1. Keydown BEFORE recording bypass -> suppressed, tracked, and callback fired.
        assert!(fire_alt_f(true, false));
        assert!(HOOK_SUPPRESSED_KEYS.with(|c| c.borrow().contains(0x46)));
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_ok());

        // 2. Enable recording bypass while 'F' is still held -> KEYUP MUST still clear & swallow!
        mgr.set_recording_bypass(true);
        assert!(fire_alt_f(false, true));
        assert!(
            !HOOK_SUPPRESSED_KEYS.with(|c| c.borrow().contains(0x46)),
            "suppressed keyup must be cleared even after recording bypass turns on"
        );
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());

        // 3. Subsequent bound combo while recording bypass is active passes straight through
        //    with zero suppression and zero callbacks fired.
        assert!(!fire_alt_f(true, false));
        assert!(!HOOK_SUPPRESSED_KEYS.with(|c| c.borrow().contains(0x46)));
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());

        // 4. Disabling recording bypass restores normal hotkey matching & suppression.
        mgr.set_recording_bypass(false);
        assert!(fire_alt_f(true, false));
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_ok());
        assert!(fire_alt_f(false, true));
        assert!(!HOOK_SUPPRESSED_KEYS.with(|c| c.borrow().contains(0x46)));

        mgr.stop();
    }
}
