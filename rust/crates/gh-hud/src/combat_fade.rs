//! Passive Combat Auto-Fade detector (100% read-only, zero `SendInput`, zero extra hooks).
//!
//! Distilled from real-world gameplay UX: when the player is actively fighting (OS cursor hidden
//! inside the foreground game window), overlays like Mini-HUD and Live Radar smoothly dim to
//! [`COMBAT_FADE_MIN_ALPHA`] so combat telegraphs remain unobstructed, then restore automatically
//! [`COMBAT_COOLDOWN_S`] seconds after the last combat signal (or immediately if the cursor
//! becomes visible for menus, Map `M`, Alt-interaction, or desktop focus).
//!
//! Trigger rules (intentionally ignores `E` because players use `E` for sprint/mobility skills
//! while exploring):
//! - `Q` (Elemental Burst) rising edge -> immediate combat state.
//! - `R` (Aim Mode) rising edge -> immediate combat state.
//! - Left mouse button (`VK_LBUTTON`):
//!   - Rapid attack: `>= 3` rising edges within [`COMBAT_LMB_WINDOW_S`] (2.0 s).
//!   - Charged attack: continuous hold `>=` [`COMBAT_LMB_HOLD_S`] (0.5 s), refreshing while held.

use std::collections::VecDeque;

/// Seconds of combat inactivity before overlays automatically fade back to full opacity.
pub const COMBAT_COOLDOWN_S: f64 = 3.0;
/// Sliding window (seconds) for counting rapid primary-attack (`LMB`) taps.
pub const COMBAT_LMB_WINDOW_S: f64 = 2.0;
/// Minimum primary-attack (`LMB`) rising edges within [`COMBAT_LMB_WINDOW_S`] to enter combat.
pub const COMBAT_LMB_RAPID_TAPS: usize = 3;
/// Minimum continuous primary-attack (`LMB`) hold duration (seconds) for charged attacks.
pub const COMBAT_LMB_HOLD_S: f64 = 0.5;
/// Target overlay `SourceConstantAlpha` while dimmed in combat (~28% opacity).
pub const COMBAT_FADE_MIN_ALPHA: u8 = 72;

/// Passive snapshot of combat-relevant inputs at one tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatInputSample {
    /// True ONLY when the game is foreground and the OS cursor is hidden (active 3D camera).
    pub cursor_hidden: bool,
    /// `Q` key (Elemental Burst) currently held.
    pub q_down: bool,
    /// `R` key (Aim Mode) currently held.
    pub r_down: bool,
    /// Primary mouse button (`VK_LBUTTON`) currently held.
    pub lmb_down: bool,
}

/// Deterministic, zero-allocation passive combat state machine.
#[derive(Debug, Clone, Default)]
pub struct CombatFadeDetector {
    prev_q: bool,
    prev_r: bool,
    prev_lmb: bool,
    lmb_down_since_s: Option<f64>,
    lmb_press_times: VecDeque<f64>,
    last_combat_s: Option<f64>,
}

impl CombatFadeDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets all combat timing and key-edge history (call on disable, game unfocus, or close).
    pub fn reset(&mut self) {
        self.prev_q = false;
        self.prev_r = false;
        self.prev_lmb = false;
        self.lmb_down_since_s = None;
        self.lmb_press_times.clear();
        self.last_combat_s = None;
    }

    /// Feeds one passive input sample at monotonic timestamp `now_s` (seconds) and returns
    /// whether overlays should currently be dimmed for combat.
    pub fn step(&mut self, now_s: f64, sample: CombatInputSample) -> bool {
        if !now_s.is_finite() {
            return false;
        }
        // Visible cursor (Map M, inventory, pause, Alt-interact, dialog, Alt+Tab) immediately
        // restores full opacity and discards stale attack history.
        if !sample.cursor_hidden {
            self.prev_q = sample.q_down;
            self.prev_r = sample.r_down;
            self.prev_lmb = sample.lmb_down;
            self.lmb_down_since_s = None;
            self.lmb_press_times.clear();
            self.last_combat_s = None;
            return false;
        }

        let mut triggered = false;
        if sample.q_down && !self.prev_q {
            triggered = true;
        }
        if sample.r_down && !self.prev_r {
            triggered = true;
        }

        if sample.lmb_down {
            if !self.prev_lmb {
                while self
                    .lmb_press_times
                    .front()
                    .is_some_and(|&t| now_s - t > COMBAT_LMB_WINDOW_S || now_s < t)
                {
                    self.lmb_press_times.pop_front();
                }
                if self.lmb_press_times.len() >= 8 {
                    self.lmb_press_times.pop_front();
                }
                self.lmb_press_times.push_back(now_s);
                if self.lmb_press_times.len() >= COMBAT_LMB_RAPID_TAPS {
                    triggered = true;
                }
                self.lmb_down_since_s = Some(now_s);
            } else if let Some(since) = self.lmb_down_since_s
                && now_s >= since
                && (now_s - since) >= COMBAT_LMB_HOLD_S
            {
                triggered = true;
            }
        } else {
            self.lmb_down_since_s = None;
        }

        self.prev_q = sample.q_down;
        self.prev_r = sample.r_down;
        self.prev_lmb = sample.lmb_down;

        if triggered {
            self.last_combat_s = Some(now_s);
        }

        self.last_combat_s
            .is_some_and(|t| now_s >= t && (now_s - t) < COMBAT_COOLDOWN_S)
    }

    pub fn is_in_combat_at(&self, now_s: f64) -> bool {
        now_s.is_finite()
            && self
                .last_combat_s
                .is_some_and(|t| now_s >= t && (now_s - t) < COMBAT_COOLDOWN_S)
    }
}

/// Passively samples cursor visibility and `Q`/`R`/`LMB` state using read-only OS queries.
/// Returns `cursor_hidden = false` when no real desktop cursor state is available (e.g. virtual
/// desktop tests or non-Windows platforms).
#[cfg(windows)]
pub fn poll_combat_input_sample() -> CombatInputSample {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_MENU,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};

    // Never leak host desktop keyboard/mouse state into virtual-desktop test runs.
    if gh_win32::virtual_desktop::active().is_some() {
        return CombatInputSample::default();
    }

    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCursorInfo` and `GetAsyncKeyState` are read-only Win32 queries.
    let ok = unsafe { GetCursorInfo(&mut ci).is_ok() };
    if !ok {
        return CombatInputSample::default();
    }
    let cursor_hidden = (ci.flags.0 & CURSOR_SHOWING.0) == 0;
    if !cursor_hidden {
        return CombatInputSample {
            cursor_hidden: false,
            ..Default::default()
        };
    }

    const VK_Q: i32 = 0x51;
    const VK_R: i32 = 0x52;
    // SAFETY: Read-only Win32 key-state queries.
    let (alt_or_ctrl, q_down, r_down, lmb_down) = unsafe {
        (
            GetAsyncKeyState(i32::from(VK_MENU.0)) < 0
                || GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0,
            GetAsyncKeyState(VK_Q) < 0,
            GetAsyncKeyState(VK_R) < 0,
            GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0,
        )
    };
    CombatInputSample {
        cursor_hidden,
        q_down: q_down && !alt_or_ctrl,
        r_down: r_down && !alt_or_ctrl,
        lmb_down,
    }
}

#[cfg(not(windows))]
pub fn poll_combat_input_sample() -> CombatInputSample {
    CombatInputSample::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden(q: bool, r: bool, lmb: bool) -> CombatInputSample {
        CombatInputSample {
            cursor_hidden: true,
            q_down: q,
            r_down: r,
            lmb_down: lmb,
        }
    }

    #[test]
    fn q_and_r_trigger_immediately_and_restore_after_cooldown() {
        let mut det = CombatFadeDetector::new();
        assert!(!det.step(0.0, hidden(false, false, false)));
        // Q burst triggers combat immediately.
        assert!(det.step(1.0, hidden(true, false, false)));
        assert!(det.step(2.5, hidden(false, false, false)));
        assert!(det.step(3.99, hidden(false, false, false)));
        // Cooldown expires at 1.0 + 3.0 = 4.0s.
        assert!(!det.step(4.0, hidden(false, false, false)));

        // R aim mode triggers combat immediately.
        assert!(det.step(5.0, hidden(false, true, false)));
        assert!(det.step(7.9, hidden(false, false, false)));
        assert!(!det.step(8.05, hidden(false, false, false)));
    }

    #[test]
    fn rapid_lmb_requires_three_taps_within_window_and_charged_hold_refreshes() {
        let mut det = CombatFadeDetector::new();
        // 2 quick clicks -> not yet combat (avoids accidental single/double-click).
        assert!(!det.step(1.0, hidden(false, false, true)));
        assert!(!det.step(1.1, hidden(false, false, false)));
        assert!(!det.step(1.4, hidden(false, false, true)));
        assert!(!det.step(1.5, hidden(false, false, false)));
        // 3rd click within 2.0s window -> triggers combat.
        assert!(det.step(1.9, hidden(false, false, true)));
        assert!(det.step(2.0, hidden(false, false, false)));
        assert!(!det.step(5.0, hidden(false, false, false)));

        // 3 clicks spaced >2.0s apart -> never triggers.
        let mut det2 = CombatFadeDetector::new();
        for &t in &[1.0, 3.5, 6.0] {
            assert!(!det2.step(t, hidden(false, false, true)));
            assert!(!det2.step(t + 0.1, hidden(false, false, false)));
        }

        // Charged attack: holding LMB >= 0.5s triggers and keeps refreshing while held.
        let mut det3 = CombatFadeDetector::new();
        assert!(!det3.step(10.0, hidden(false, false, true)));
        assert!(!det3.step(10.4, hidden(false, false, true)));
        assert!(det3.step(10.55, hidden(false, false, true)));
        assert!(det3.step(12.0, hidden(false, false, true)));
        // Release at 12.1 -> cooldown counts from last refreshed tick (12.0 + 3.0 = 15.0).
        assert!(det3.step(14.9, hidden(false, false, false)));
        assert!(!det3.step(15.05, hidden(false, false, false)));
    }

    #[test]
    fn visible_cursor_immediately_cancels_combat_and_ignores_menu_clicks() {
        let mut det = CombatFadeDetector::new();
        assert!(det.step(1.0, hidden(true, false, false)));
        // Opening Map / menu / holding Alt shows cursor -> immediate restore.
        assert!(!det.step(
            1.2,
            CombatInputSample {
                cursor_hidden: false,
                q_down: true,
                r_down: true,
                lmb_down: true,
            }
        ));
        // Returning to hidden cursor does NOT resurrect prior combat or treat already-held Q as
        // a new rising edge.
        assert!(!det.step(1.3, hidden(true, true, true)));
        // Releasing and pressing Q fresh triggers normally.
        assert!(!det.step(1.4, hidden(false, false, false)));
        assert!(det.step(1.5, hidden(true, false, false)));
    }
}
