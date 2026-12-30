//! Read-only XInput 1.4 + RawInput HID controller manager for Windows.
//!
//! Architecture:
//! - Pure `GamepadEngineCore` handles chord specificity (`R3+DpadUp` > `DpadUp`),
//!   analog trigger hysteresis, hotplug stuck-combo clearing, record-binding
//!   capture, and non-PII diagnostic telemetry.
//! - `GamepadManager` runs a dedicated Win32 background thread owning:
//!   1. `XInputGetState` across all 4 slots (`0..4`) so HOTAS/wheel on Slot 0
//!      cannot lock out a controller on Slot 1..3.
//!   2. Hidden `HWND_MESSAGE` window receiving `WM_INPUT` (`RIDEV_INPUTSINK |
//!      RIDEV_DEVNOTIFY`) for non-XInput HID gamepads (`DualSense`, `DualShock 4`,
//!      `Switch Pro`, `SDL_GameControllerDB`), filtering `IG_` paths so XInput
//!      devices never double-fire.
//!   3. Zero `SendInput` calls — input is strictly read-only.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gh_core::gamepad::{
    GAMEPAD_ACTION_NAMES, GamepadButton, GamepadConfig, GamepadGlyphStyle, ParsedGamepadCombo,
    format_gamepad_combo_display, parse_gamepad_combo,
};
use serde::{Deserialize, Serialize};

use crate::gamepad_db::GamepadDb;
use crate::gamepad_hid::{
    GenericHidDescriptor, decode_known_hid_report_with_transport, format_vid_pid,
    infer_glyph_family, is_bluetooth_raw_device_path, is_sony_ds4, is_sony_dualsense,
    is_xinput_raw_device_path, parse_vid_pid_from_raw_device_path, should_ignore_raw_hid_device,
};

pub type GamepadActionCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type GamepadControllersChangedCallback = Arc<dyn Fn() + Send + Sync>;
pub type GamepadForegroundCheck = Arc<dyn Fn() -> bool + Send + Sync>;

const ACTION_RETRIGGER_GUARD_MS: u64 = 120;
const RECORD_TIMEOUT_MS: u64 = 15_000;
const ACTIVE_POLL_INTERVAL_MS: u64 = 16; // ~60 Hz
const BACKGROUND_POLL_INTERVAL_MS: u64 = 250; // ~4 Hz
const IDLE_POLL_INTERVAL_MS: u64 = 1000; // ~1 Hz when no pad connected
// Match HotkeyManager so a slow action (e.g. `debug` snapshot) cannot block other chords or exit.
const GAMEPAD_DISPATCH_WORKERS: usize = 2;
const GAMEPAD_DISPATCH_JOIN_TIMEOUT_MS: u64 = 1000;

const XINPUT_GAMEPAD_DPAD_UP: u16 = 0x0001;
const XINPUT_GAMEPAD_DPAD_DOWN: u16 = 0x0002;
const XINPUT_GAMEPAD_DPAD_LEFT: u16 = 0x0004;
const XINPUT_GAMEPAD_DPAD_RIGHT: u16 = 0x0008;
const XINPUT_GAMEPAD_START: u16 = 0x0010;
const XINPUT_GAMEPAD_BACK: u16 = 0x0020;
const XINPUT_GAMEPAD_LEFT_THUMB: u16 = 0x0040;
const XINPUT_GAMEPAD_RIGHT_THUMB: u16 = 0x0080;
const XINPUT_GAMEPAD_LEFT_SHOULDER: u16 = 0x0100;
const XINPUT_GAMEPAD_RIGHT_SHOULDER: u16 = 0x0200;
const XINPUT_GAMEPAD_A: u16 = 0x1000;
const XINPUT_GAMEPAD_B: u16 = 0x2000;
const XINPUT_GAMEPAD_X: u16 = 0x4000;
const XINPUT_GAMEPAD_Y: u16 = 0x8000;

/// Backend identifier stored in non-PII diagnostics and runtime state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GamepadBackend {
    XInput,
    RawInputHid,
}

impl GamepadBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::XInput => "xinput",
            Self::RawInputHid => "rawinput_hid",
        }
    }
}

/// Unique handle key per connected controller instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKey {
    XInput(u8),
    RawHid(usize),
}

/// Non-PII per-controller telemetry item emitted in status and `03_report.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectedControllerInfo {
    pub backend: String,
    pub vid_pid: String,
    pub slot: Option<u8>,
    pub protocol: String,
    pub glyph_family: String,
    pub last_event_age_ms: u64,
    pub deadzone: f32,
    pub poll_hz: u32,
}

/// Snapshot of current record-binding state exposed to `/gamepad/record/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadRecordStatus {
    pub state: String,
    pub action: Option<String>,
    pub combo: Option<String>,
    pub display: Option<String>,
    pub live_combo: Option<String>,
    pub live_display: Option<String>,
    pub detected_glyph_style: String,
}

/// Non-PII aggregate gamepad telemetry for `03_report.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GamepadTelemetrySnapshot {
    pub enabled: bool,
    pub hud_safe_area: bool,
    pub glyph_style: String,
    pub detected_glyph_style: String,
    pub trigger_threshold: f32,
    pub stick_deadzone: f32,
    pub poll_hz: u32,
    pub foreground_active: bool,
    pub connected_controllers: Vec<ConnectedControllerInfo>,
}

#[derive(Debug, Clone)]
struct CompiledBinding {
    action: String,
    combo: ParsedGamepadCombo,
    latched: bool,
    last_fired_ms: Option<u64>,
}

#[derive(Debug, Clone)]
struct DeviceRuntimeState {
    backend: GamepadBackend,
    vid_pid: String,
    slot: Option<u8>,
    protocol: &'static str,
    glyph_family: GamepadGlyphStyle,
    effective_mask: u32,
    lt_active: bool,
    rt_active: bool,
    last_event_ms: u64,
}

#[derive(Debug, Clone)]
enum RecordPhase {
    Idle,
    Listening {
        action: String,
        started_ms: u64,
        had_press: bool,
        peak_mask: u32,
        current_mask: u32,
    },
    Captured {
        action: String,
        combo: String,
        display: String,
    },
    Cancelled {
        action: Option<String>,
    },
    Expired {
        action: Option<String>,
    },
}

/// Deterministic controller state machine (chord evaluation, hysteresis, hotplug, capture).
pub struct GamepadEngineCore {
    config: GamepadConfig,
    compiled: Vec<CompiledBinding>,
    devices: HashMap<DeviceKey, DeviceRuntimeState>,
    combined_mask: u32,
    record: RecordPhase,
    poll_hz: u32,
    foreground_active: bool,
}

impl GamepadEngineCore {
    pub fn new(mut config: GamepadConfig) -> Self {
        config.normalize();
        let compiled = compile_bindings(&config);
        Self {
            config,
            compiled,
            devices: HashMap::new(),
            combined_mask: 0,
            record: RecordPhase::Idle,
            poll_hz: 1,
            foreground_active: false,
        }
    }

    pub fn update_config(&mut self, mut config: GamepadConfig) {
        config.normalize();
        self.compiled = compile_bindings(&config);
        self.config = config;
        // Re-evaluate latch cleanly against current held buttons without edge firing.
        for b in &mut self.compiled {
            b.latched = (self.combined_mask & b.combo.full_mask) == b.combo.full_mask;
        }
    }

    pub fn config(&self) -> &GamepadConfig {
        &self.config
    }

    pub fn set_poll_metrics(&mut self, poll_hz: u32, foreground_active: bool) {
        self.poll_hz = poll_hz;
        self.foreground_active = foreground_active;
    }

    pub fn connected_count(&self) -> usize {
        self.devices.len()
    }

    pub fn resolved_glyph_style(&self) -> GamepadGlyphStyle {
        let configured = GamepadGlyphStyle::from_str_lossy(&self.config.glyph_style);
        if configured != GamepadGlyphStyle::Auto {
            return configured;
        }
        // Prefer RawInput PlayStation/Nintendo over generic XInput when both exist.
        for dev in self.devices.values() {
            if dev.glyph_family != GamepadGlyphStyle::Xbox {
                return dev.glyph_family;
            }
        }
        GamepadGlyphStyle::Xbox
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.record, RecordPhase::Listening { .. })
    }

    pub fn start_recording(&mut self, action: &str, now_ms: u64) -> Result<(), String> {
        if !GAMEPAD_ACTION_NAMES.contains(&action) {
            return Err(format!("Unknown gamepad action: {action}"));
        }
        self.record = RecordPhase::Listening {
            action: action.to_string(),
            started_ms: now_ms,
            had_press: false,
            peak_mask: 0,
            current_mask: self.combined_mask,
        };
        Ok(())
    }

    pub fn cancel_recording(&mut self) {
        let action = match &self.record {
            RecordPhase::Listening { action, .. } => Some(action.clone()),
            _ => None,
        };
        self.record = RecordPhase::Cancelled { action };
    }

    pub fn poll_record_status(&mut self, now_ms: u64) -> GamepadRecordStatus {
        if let RecordPhase::Listening {
            action, started_ms, ..
        } = &self.record
            && now_ms.saturating_sub(*started_ms) >= RECORD_TIMEOUT_MS
        {
            self.record = RecordPhase::Expired {
                action: Some(action.clone()),
            };
        }

        let style = self.resolved_glyph_style();
        match &self.record {
            RecordPhase::Idle => GamepadRecordStatus {
                state: "idle".to_string(),
                action: None,
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Listening {
                action,
                peak_mask,
                current_mask,
                ..
            } => {
                let preview_mask = if *current_mask != 0 {
                    *current_mask
                } else {
                    *peak_mask
                };
                let live_combo = mask_to_canonical_combo(preview_mask);
                let live_display = live_combo
                    .as_deref()
                    .map(|c| format_gamepad_combo_display(c, style));
                GamepadRecordStatus {
                    state: "listening".to_string(),
                    action: Some(action.clone()),
                    combo: None,
                    display: None,
                    live_combo,
                    live_display,
                    detected_glyph_style: style.as_str().to_string(),
                }
            }
            RecordPhase::Captured {
                action,
                combo,
                display,
            } => GamepadRecordStatus {
                state: "captured".to_string(),
                action: Some(action.clone()),
                combo: Some(combo.clone()),
                display: Some(display.clone()),
                live_combo: Some(combo.clone()),
                live_display: Some(display.clone()),
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Cancelled { action } => GamepadRecordStatus {
                state: "cancelled".to_string(),
                action: action.clone(),
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
            RecordPhase::Expired { action } => GamepadRecordStatus {
                state: "expired".to_string(),
                action: action.clone(),
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: style.as_str().to_string(),
            },
        }
    }

    /// Register an idle connected controller (for immediate UI/telemetry visibility before first report).
    #[allow(clippy::too_many_arguments)]
    pub fn register_connected_device(
        &mut self,
        key: DeviceKey,
        backend: GamepadBackend,
        vid_pid: &str,
        slot: Option<u8>,
        protocol: &'static str,
        glyph_family: GamepadGlyphStyle,
        now_ms: u64,
    ) {
        self.devices.entry(key).or_insert_with(|| DeviceRuntimeState {
            backend,
            vid_pid: vid_pid.to_owned(),
            slot,
            protocol,
            glyph_family,
            effective_mask: 0,
            lt_active: false,
            rt_active: false,
            last_event_ms: now_ms,
        });
    }

    /// Process a raw device input snapshot and return any triggered hotkey actions.
    #[allow(clippy::too_many_arguments)]
    pub fn update_device(
        &mut self,
        key: DeviceKey,
        backend: GamepadBackend,
        vid_pid: &str,
        slot: Option<u8>,
        protocol: &'static str,
        glyph_family: GamepadGlyphStyle,
        raw_digital_mask: u32,
        lt_analog: f32,
        rt_analog: f32,
        now_ms: u64,
        foreground_active: bool,
    ) -> Vec<String> {
        let press_thresh = self.config.trigger_threshold.clamp(0.15, 0.90);
        let release_thresh = (press_thresh - 0.12).max(0.05);

        let (prev_lt, prev_rt) = self
            .devices
            .get(&key)
            .map(|d| (d.lt_active, d.rt_active))
            .unwrap_or((false, false));

        let lt_digital = (raw_digital_mask & GamepadButton::Lt.bit()) != 0;
        let rt_digital = (raw_digital_mask & GamepadButton::Rt.bit()) != 0;

        let next_lt = if prev_lt {
            lt_analog >= release_thresh || lt_digital
        } else {
            lt_analog >= press_thresh || lt_digital
        };
        let next_rt = if prev_rt {
            rt_analog >= release_thresh || rt_digital
        } else {
            rt_analog >= press_thresh || rt_digital
        };

        let mut effective_mask =
            raw_digital_mask & !(GamepadButton::Lt.bit() | GamepadButton::Rt.bit());
        if next_lt {
            effective_mask |= GamepadButton::Lt.bit();
        }
        if next_rt {
            effective_mask |= GamepadButton::Rt.bit();
        }

        let prev_dev_mask = self
            .devices
            .get(&key)
            .map(|d| d.effective_mask)
            .unwrap_or(0);
        let is_new_device = !self.devices.contains_key(&key);
        let state_changed = is_new_device || prev_dev_mask != effective_mask;

        if let Some(existing) = self.devices.get_mut(&key) {
            existing.effective_mask = effective_mask;
            existing.lt_active = next_lt;
            existing.rt_active = next_rt;
            if state_changed {
                existing.last_event_ms = now_ms;
            }
            existing.protocol = protocol;
        } else {
            self.devices.insert(
                key,
                DeviceRuntimeState {
                    backend,
                    vid_pid: vid_pid.to_owned(),
                    slot,
                    protocol,
                    glyph_family,
                    effective_mask,
                    lt_active: next_lt,
                    rt_active: next_rt,
                    last_event_ms: now_ms,
                },
            );
        }

        let prev_combined = self.combined_mask;
        self.recompute_combined_mask();
        self.foreground_active = foreground_active;

        // Recording mode intercepts inputs before normal dispatch.
        if let RecordPhase::Listening {
            action,
            started_ms,
            had_press,
            peak_mask,
            current_mask,
        } = &mut self.record
        {
            if now_ms.saturating_sub(*started_ms) >= RECORD_TIMEOUT_MS {
                self.record = RecordPhase::Expired {
                    action: Some(action.clone()),
                };
                return Vec::new();
            }
            *current_mask = self.combined_mask;
            if self.combined_mask != 0 {
                // Only count newly-added buttons or fresh gesture after release.
                let new_bits = self.combined_mask & !prev_combined;
                if *had_press || new_bits != 0 {
                    *had_press = true;
                    let candidate = *peak_mask | self.combined_mask;
                    if candidate.count_ones() <= 3 {
                        *peak_mask = candidate;
                    }
                }
            } else if *had_press && *peak_mask != 0 {
                let final_mask = *peak_mask;
                let act = action.clone();
                let style = self.resolved_glyph_style();
                if let Some(combo) = mask_to_canonical_combo(final_mask) {
                    let display = format_gamepad_combo_display(&combo, style);
                    self.record = RecordPhase::Captured {
                        action: act,
                        combo,
                        display,
                    };
                }
            }
            return Vec::new();
        }

        // Release latch for any binding whose buttons are no longer all held.
        for b in &mut self.compiled {
            if b.latched && (self.combined_mask & b.combo.full_mask) != b.combo.full_mask {
                b.latched = false;
            }
        }

        if !self.config.enabled || !foreground_active {
            return Vec::new();
        }

        let rising_bits = self.combined_mask & !prev_combined;
        if rising_bits == 0 {
            return Vec::new();
        }

        // Gather unlatched satisfied bindings that include at least one rising edge button.
        let mut candidates: Vec<usize> = self
            .compiled
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| {
                let all_held = (self.combined_mask & b.combo.full_mask) == b.combo.full_mask;
                let has_rising = (b.combo.full_mask & rising_bits) != 0;
                if all_held && !b.latched && has_rising {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        // Sort highest specificity (most buttons in chord) first.
        candidates.sort_by(|&a, &b| {
            let ca = self.compiled[a].combo.full_mask.count_ones();
            let cb = self.compiled[b].combo.full_mask.count_ones();
            cb.cmp(&ca).then_with(|| a.cmp(&b))
        });

        let mut consumed_bits = 0u32;
        let mut triggered = Vec::new();
        for idx in candidates {
            let mask = self.compiled[idx].combo.full_mask;
            // Skip strict subset bindings already absorbed by a higher-specificity chord.
            if (mask & !consumed_bits) == 0 {
                continue;
            }
            let guard_ok = self.compiled[idx]
                .last_fired_ms
                .map(|last| now_ms.saturating_sub(last) >= ACTION_RETRIGGER_GUARD_MS)
                .unwrap_or(true);
            if !guard_ok {
                continue;
            }
            self.compiled[idx].latched = true;
            self.compiled[idx].last_fired_ms = Some(now_ms);
            consumed_bits |= mask;
            triggered.push(self.compiled[idx].action.clone());
        }

        triggered
    }

    /// Clear a disconnected controller so held buttons never stay stuck.
    pub fn remove_device(&mut self, key: DeviceKey, now_ms: u64) {
        if self.devices.remove(&key).is_some() {
            self.recompute_combined_mask();
            for b in &mut self.compiled {
                if b.latched && (self.combined_mask & b.combo.full_mask) != b.combo.full_mask {
                    b.latched = false;
                }
            }
            if let RecordPhase::Listening {
                action,
                had_press,
                peak_mask,
                current_mask,
                ..
            } = &mut self.record
            {
                *current_mask = self.combined_mask;
                if self.combined_mask == 0 && *had_press && *peak_mask != 0 {
                    let final_mask = *peak_mask;
                    let act = action.clone();
                    let configured = GamepadGlyphStyle::from_str_lossy(&self.config.glyph_style);
                    let style = if configured != GamepadGlyphStyle::Auto {
                        configured
                    } else {
                        GamepadGlyphStyle::Xbox
                    };
                    if let Some(combo) = mask_to_canonical_combo(final_mask) {
                        let display = format_gamepad_combo_display(&combo, style);
                        self.record = RecordPhase::Captured {
                            action: act,
                            combo,
                            display,
                        };
                    }
                }
            }
            let _ = now_ms;
        }
    }

    fn recompute_combined_mask(&mut self) {
        self.combined_mask = self
            .devices
            .values()
            .fold(0u32, |acc, d| acc | d.effective_mask);
    }

    /// Build zero-PII diagnostic snapshot (`03_report.json` + `/status`).
    pub fn telemetry_snapshot(&self, now_ms: u64) -> GamepadTelemetrySnapshot {
        let mut controllers: Vec<ConnectedControllerInfo> = self
            .devices
            .values()
            .map(|d| ConnectedControllerInfo {
                backend: d.backend.as_str().to_string(),
                vid_pid: d.vid_pid.clone(),
                slot: d.slot,
                protocol: d.protocol.to_string(),
                glyph_family: d.glyph_family.as_str().to_string(),
                last_event_age_ms: now_ms.saturating_sub(d.last_event_ms),
                deadzone: self.config.stick_deadzone,
                poll_hz: self.poll_hz,
            })
            .collect();
        controllers.sort_by(|a, b| {
            a.backend
                .cmp(&b.backend)
                .then_with(|| a.slot.cmp(&b.slot))
                .then_with(|| a.vid_pid.cmp(&b.vid_pid))
        });

        GamepadTelemetrySnapshot {
            enabled: self.config.enabled,
            hud_safe_area: self.config.hud_safe_area,
            glyph_style: self.config.glyph_style.as_str().to_string(),
            detected_glyph_style: self.resolved_glyph_style().as_str().to_string(),
            trigger_threshold: self.config.trigger_threshold,
            stick_deadzone: self.config.stick_deadzone,
            poll_hz: self.poll_hz,
            foreground_active: self.foreground_active,
            connected_controllers: controllers,
        }
    }
}

fn compile_bindings(config: &GamepadConfig) -> Vec<CompiledBinding> {
    let mut out = Vec::new();
    for action in GAMEPAD_ACTION_NAMES {
        if let Some(raw) = config.bindings.get(action)
            && !raw.trim().is_empty()
            && let Some(combo) = parse_gamepad_combo(raw)
        {
            out.push(CompiledBinding {
                action: action.to_string(),
                combo,
                latched: false,
                last_fired_ms: None,
            });
        }
    }
    out
}

fn mask_to_canonical_combo(mask: u32) -> Option<String> {
    if mask == 0 {
        return None;
    }
    const DISPLAY_ORDER: [GamepadButton; 17] = [
        GamepadButton::R3,
        GamepadButton::L3,
        GamepadButton::Lb,
        GamepadButton::Rb,
        GamepadButton::Lt,
        GamepadButton::Rt,
        GamepadButton::View,
        GamepadButton::Menu,
        GamepadButton::Touchpad,
        GamepadButton::South,
        GamepadButton::East,
        GamepadButton::West,
        GamepadButton::North,
        GamepadButton::DpadUp,
        GamepadButton::DpadDown,
        GamepadButton::DpadLeft,
        GamepadButton::DpadRight,
    ];
    let mut parts = Vec::new();
    for btn in DISPLAY_ORDER {
        if (mask & btn.bit()) != 0 {
            parts.push(btn.canonical_token());
            if parts.len() >= 3 {
                break;
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        normalize_or_join(&parts)
    }
}

fn normalize_or_join(parts: &[&str]) -> Option<String> {
    let joined = parts.join("+");
    let norm = gh_core::gamepad::normalize_gamepad_combo(&joined);
    if norm.is_empty() { Some(joined) } else { Some(norm) }
}

const VIRTUAL_RAW_HID_BASE: usize = 0x7FFF_0000;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

fn xinput_buttons_to_mask(w_buttons: u16) -> u32 {
    let mut mask = 0u32;
    let map = [
        (XINPUT_GAMEPAD_A, GamepadButton::South),
        (XINPUT_GAMEPAD_B, GamepadButton::East),
        (XINPUT_GAMEPAD_X, GamepadButton::West),
        (XINPUT_GAMEPAD_Y, GamepadButton::North),
        (XINPUT_GAMEPAD_DPAD_UP, GamepadButton::DpadUp),
        (XINPUT_GAMEPAD_DPAD_DOWN, GamepadButton::DpadDown),
        (XINPUT_GAMEPAD_DPAD_LEFT, GamepadButton::DpadLeft),
        (XINPUT_GAMEPAD_DPAD_RIGHT, GamepadButton::DpadRight),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, GamepadButton::Lb),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, GamepadButton::Rb),
        (XINPUT_GAMEPAD_BACK, GamepadButton::View),
        (XINPUT_GAMEPAD_START, GamepadButton::Menu),
        (XINPUT_GAMEPAD_LEFT_THUMB, GamepadButton::L3),
        (XINPUT_GAMEPAD_RIGHT_THUMB, GamepadButton::R3),
    ];
    for (bit, btn) in map {
        if (w_buttons & bit) != 0 {
            mask |= btn.bit();
        }
    }
    mask
}

fn mask_to_xinput_buttons(mask: u32) -> u16 {
    let mut w_buttons = 0u16;
    let map = [
        (XINPUT_GAMEPAD_A, GamepadButton::South),
        (XINPUT_GAMEPAD_B, GamepadButton::East),
        (XINPUT_GAMEPAD_X, GamepadButton::West),
        (XINPUT_GAMEPAD_Y, GamepadButton::North),
        (XINPUT_GAMEPAD_DPAD_UP, GamepadButton::DpadUp),
        (XINPUT_GAMEPAD_DPAD_DOWN, GamepadButton::DpadDown),
        (XINPUT_GAMEPAD_DPAD_LEFT, GamepadButton::DpadLeft),
        (XINPUT_GAMEPAD_DPAD_RIGHT, GamepadButton::DpadRight),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, GamepadButton::Lb),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, GamepadButton::Rb),
        (XINPUT_GAMEPAD_BACK, GamepadButton::View),
        (XINPUT_GAMEPAD_START, GamepadButton::Menu),
        (XINPUT_GAMEPAD_LEFT_THUMB, GamepadButton::L3),
        (XINPUT_GAMEPAD_RIGHT_THUMB, GamepadButton::R3),
    ];
    for (bit, btn) in map {
        if (mask & btn.bit()) != 0 {
            w_buttons |= bit;
        }
    }
    w_buttons
}

fn fill_virtual_xinput_state(
    desk: &crate::virtual_desktop::VirtualDesktop,
    slot: u8,
    xstate: &mut windows::Win32::UI::Input::XboxController::XINPUT_STATE,
) -> u32 {
    let Some(st) = desk.virtual_xinput_state(slot) else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    let eff_lt = if (st.buttons & GamepadButton::Lt.bit()) != 0 {
        st.lt.max(1.0)
    } else {
        st.lt
    };
    let eff_rt = if (st.buttons & GamepadButton::Rt.bit()) != 0 {
        st.rt.max(1.0)
    } else {
        st.rt
    };
    xstate.dwPacketNumber = st.packet;
    xstate.Gamepad.wButtons =
        windows::Win32::UI::Input::XboxController::XINPUT_GAMEPAD_BUTTON_FLAGS(
            mask_to_xinput_buttons(st.buttons),
        );
    xstate.Gamepad.bLeftTrigger = (eff_lt.clamp(0.0, 1.0) * 255.0).round() as u8;
    xstate.Gamepad.bRightTrigger = (eff_rt.clamp(0.0, 1.0) * 255.0).round() as u8;
    xstate.Gamepad.sThumbLX = (st.lx.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    xstate.Gamepad.sThumbLY = (st.ly.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    xstate.Gamepad.sThumbRX = (st.rx.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    xstate.Gamepad.sThumbRY = (st.ry.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    0
}

fn dpad_mask_to_hat_nibble(mask: u32) -> u8 {
    let up = (mask & GamepadButton::DpadUp.bit()) != 0;
    let down = (mask & GamepadButton::DpadDown.bit()) != 0;
    let left = (mask & GamepadButton::DpadLeft.bit()) != 0;
    let right = (mask & GamepadButton::DpadRight.bit()) != 0;
    match (up, down, left, right) {
        (true, false, false, false) => 0,
        (true, false, false, true) => 1,
        (false, false, false, true) => 2,
        (false, true, false, true) => 3,
        (false, true, false, false) => 4,
        (false, true, true, false) => 5,
        (false, false, true, false) => 6,
        (true, false, true, false) => 7,
        _ => 8,
    }
}

fn stick_axis_to_u8(v: f32) -> u8 {
    ((v.clamp(-1.0, 1.0) * 127.0) + 128.0).round().clamp(0.0, 255.0) as u8
}

fn encode_virtual_dualsense_usb_report(
    st: &crate::virtual_desktop::VirtualGamepadState,
) -> [u8; 64] {
    let mut rpt = [0u8; 64];
    rpt[0] = 0x01;
    rpt[1] = stick_axis_to_u8(st.lx);
    rpt[2] = stick_axis_to_u8(-st.ly);
    rpt[3] = stick_axis_to_u8(st.rx);
    rpt[4] = stick_axis_to_u8(-st.ry);
    let eff_lt = if (st.buttons & GamepadButton::Lt.bit()) != 0 {
        st.lt.max(1.0)
    } else {
        st.lt
    };
    let eff_rt = if (st.buttons & GamepadButton::Rt.bit()) != 0 {
        st.rt.max(1.0)
    } else {
        st.rt
    };
    rpt[5] = (eff_lt.clamp(0.0, 1.0) * 255.0).round() as u8;
    rpt[6] = (eff_rt.clamp(0.0, 1.0) * 255.0).round() as u8;

    let mut btn1 = dpad_mask_to_hat_nibble(st.buttons);
    if (st.buttons & GamepadButton::West.bit()) != 0 {
        btn1 |= 0x10;
    }
    if (st.buttons & GamepadButton::South.bit()) != 0 {
        btn1 |= 0x20;
    }
    if (st.buttons & GamepadButton::East.bit()) != 0 {
        btn1 |= 0x40;
    }
    if (st.buttons & GamepadButton::North.bit()) != 0 {
        btn1 |= 0x80;
    }

    let mut btn2 = 0u8;
    if (st.buttons & GamepadButton::Lb.bit()) != 0 {
        btn2 |= 0x01;
    }
    if (st.buttons & GamepadButton::Rb.bit()) != 0 {
        btn2 |= 0x02;
    }
    if (st.buttons & GamepadButton::View.bit()) != 0 {
        btn2 |= 0x10;
    }
    if (st.buttons & GamepadButton::Menu.bit()) != 0 {
        btn2 |= 0x20;
    }
    if (st.buttons & GamepadButton::L3.bit()) != 0 {
        btn2 |= 0x40;
    }
    if (st.buttons & GamepadButton::R3.bit()) != 0 {
        btn2 |= 0x80;
    }

    let mut btn3 = 0u8;
    if (st.buttons & GamepadButton::Touchpad.bit()) != 0 {
        btn3 |= 0x02;
    }

    rpt[8] = btn1;
    rpt[9] = btn2;
    rpt[10] = btn3;
    rpt
}

fn encode_virtual_switch_pro_report(
    st: &crate::virtual_desktop::VirtualGamepadState,
) -> [u8; 12] {
    let mut rpt = [0u8; 12];
    rpt[0] = 0x30;
    let mut right = 0u8;
    if (st.buttons & GamepadButton::West.bit()) != 0 {
        right |= 0x01;
    }
    if (st.buttons & GamepadButton::North.bit()) != 0 {
        right |= 0x02;
    }
    if (st.buttons & GamepadButton::South.bit()) != 0 {
        right |= 0x04;
    }
    if (st.buttons & GamepadButton::East.bit()) != 0 {
        right |= 0x08;
    }
    if (st.buttons & GamepadButton::Rb.bit()) != 0 {
        right |= 0x40;
    }
    if (st.buttons & GamepadButton::Rt.bit()) != 0 || st.rt >= 0.5 {
        right |= 0x80;
    }

    let mut shared = 0u8;
    if (st.buttons & GamepadButton::View.bit()) != 0 {
        shared |= 0x01;
    }
    if (st.buttons & GamepadButton::Menu.bit()) != 0 {
        shared |= 0x02;
    }
    if (st.buttons & GamepadButton::R3.bit()) != 0 {
        shared |= 0x04;
    }
    if (st.buttons & GamepadButton::L3.bit()) != 0 {
        shared |= 0x08;
    }
    if (st.buttons & GamepadButton::Touchpad.bit()) != 0 {
        shared |= 0x20;
    }

    let mut left = 0u8;
    if (st.buttons & GamepadButton::DpadDown.bit()) != 0 {
        left |= 0x01;
    }
    if (st.buttons & GamepadButton::DpadUp.bit()) != 0 {
        left |= 0x02;
    }
    if (st.buttons & GamepadButton::DpadRight.bit()) != 0 {
        left |= 0x04;
    }
    if (st.buttons & GamepadButton::DpadLeft.bit()) != 0 {
        left |= 0x08;
    }
    if (st.buttons & GamepadButton::Lb.bit()) != 0 {
        left |= 0x40;
    }
    if (st.buttons & GamepadButton::Lt.bit()) != 0 || st.lt >= 0.5 {
        left |= 0x80;
    }

    rpt[3] = right;
    rpt[4] = shared;
    rpt[5] = left;
    rpt
}

fn virtual_raw_hid_spec(
    st: &crate::virtual_desktop::VirtualGamepadState,
) -> Option<(u16, u16, Vec<u8>)> {
    use crate::gamepad_hid::{PID_DUALSENSE, PID_SWITCH_PRO, VID_NINTENDO, VID_SONY};
    use crate::virtual_desktop::VirtualGamepadKind;
    match st.kind {
        VirtualGamepadKind::PlayStation => Some((
            VID_SONY,
            PID_DUALSENSE,
            encode_virtual_dualsense_usb_report(st).to_vec(),
        )),
        VirtualGamepadKind::Nintendo => Some((
            VID_NINTENDO,
            PID_SWITCH_PRO,
            encode_virtual_switch_pro_report(st).to_vec(),
        )),
        VirtualGamepadKind::Xbox => None,
    }
}

struct RawHidDeviceEntry {
    vid: u16,
    pid: u16,
    vid_pid: String,
    glyph: GamepadGlyphStyle,
    is_bluetooth: bool,
    device_path: Option<String>,
    report_len: usize,
    generic_desc: Option<GenericHidDescriptor>,
    reader_open_attempted: bool,
    reader: Option<OverlappedHidReader>,
    last_dedup_state: Option<(u32, u32, u32, bool)>,
}

struct OverlappedHidReader {
    file: windows::Win32::Foundation::HANDLE,
    event: windows::Win32::Foundation::HANDLE,
    overlapped: Box<windows::Win32::System::IO::OVERLAPPED>,
    buf: Box<[u8]>,
    pending: bool,
}

impl OverlappedHidReader {
    fn open(device_path: &str, report_len: usize) -> Option<Self> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, GENERIC_READ};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::Win32::System::IO::OVERLAPPED;
        use windows::Win32::System::Threading::CreateEventW;
        use windows::core::PCWSTR;

        let mut wide: Vec<u16> = device_path.encode_utf16().collect();
        wide.push(0);

        let file = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;

        let event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(file);
                }
                return None;
            }
        };

        let mut reader = Self {
            file,
            event,
            overlapped: Box::new(OVERLAPPED {
                hEvent: event,
                ..Default::default()
            }),
            buf: vec![0u8; report_len.clamp(64, 1024)].into_boxed_slice(),
            pending: false,
        };
        // Pre-arm initial overlapped read so MsgWaitForMultipleObjects wakes on first packet.
        if let Err(()) = reader.arm_read() {
            // Expected only if not supported; caller may fall back to WM_INPUT.
            let _ = ERROR_IO_PENDING;
            return None;
        }
        Some(reader)
    }

    fn event_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.event
    }

    fn arm_read(&mut self) -> Result<Option<usize>, ()> {
        use windows::Win32::Foundation::ERROR_IO_PENDING;
        use windows::Win32::Storage::FileSystem::ReadFile;
        use windows::Win32::System::IO::OVERLAPPED;
        use windows::Win32::System::Threading::ResetEvent;

        if self.pending {
            return Ok(None);
        }
        *self.overlapped = OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        };
        let _ = unsafe { ResetEvent(self.event) };
        let mut nread = 0u32;
        let res = unsafe {
            ReadFile(
                self.file,
                Some(&mut self.buf),
                Some(&mut nread),
                Some(self.overlapped.as_mut()),
            )
        };
        match res {
            Ok(()) => {
                self.pending = false;
                Ok(Some(nread as usize))
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                self.pending = true;
                Ok(None)
            }
            Err(_) => {
                self.pending = false;
                Err(())
            }
        }
    }

    fn drain_ready<F>(&mut self, max_reports: usize, mut on_report: F) -> bool
    where
        F: FnMut(&[u8]),
    {
        use windows::Win32::Foundation::ERROR_IO_INCOMPLETE;
        use windows::Win32::System::IO::GetOverlappedResult;

        for _ in 0..max_reports {
            if self.pending {
                let mut nread = 0u32;
                let res = unsafe {
                    GetOverlappedResult(
                        self.file,
                        self.overlapped.as_ref(),
                        &mut nread,
                        false,
                    )
                };
                match res {
                    Ok(()) => {
                        self.pending = false;
                        let len = (nread as usize).min(self.buf.len());
                        if len > 0 {
                            on_report(&self.buf[..len]);
                        }
                    }
                    Err(err) if err.code() == ERROR_IO_INCOMPLETE.to_hresult() => break,
                    Err(_) => {
                        self.pending = false;
                        return false;
                    }
                }
            }
            match self.arm_read() {
                Ok(Some(n)) => {
                    let len = n.min(self.buf.len());
                    if len > 0 {
                        on_report(&self.buf[..len]);
                    }
                }
                Ok(None) => break,
                Err(()) => return false,
            }
        }
        true
    }
}

impl Drop for OverlappedHidReader {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::IO::{CancelIo, GetOverlappedResult};

        if self.pending {
            unsafe {
                let _ = CancelIo(self.file);
                let mut dummy = 0u32;
                let _ = GetOverlappedResult(
                    self.file,
                    self.overlapped.as_ref(),
                    &mut dummy,
                    true,
                );
            }
            self.pending = false;
        }
        unsafe {
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.file);
        }
    }
}

enum GamepadDispatchEvent {
    Action(String),
    ControllersChanged,
}

/// Thread-safe Win32 controller hotkey manager.
pub struct GamepadManager {
    core: Arc<Mutex<GamepadEngineCore>>,
    on_action: GamepadActionCallback,
    on_controllers_changed: Mutex<Option<GamepadControllersChangedCallback>>,
    foreground_check: Mutex<Option<GamepadForegroundCheck>>,
    running: Arc<AtomicBool>,
    epoch: Arc<Instant>,
    worker: Mutex<Option<JoinHandle<()>>>,
    dispatcher_tx: Mutex<Option<std::sync::mpsc::Sender<GamepadDispatchEvent>>>,
    dispatcher_threads: Mutex<Vec<JoinHandle<()>>>,
    msg_hwnd: Arc<Mutex<Option<isize>>>,
}

impl GamepadManager {
    pub fn new(config: GamepadConfig, on_action: GamepadActionCallback) -> Arc<Self> {
        Arc::new(Self {
            core: Arc::new(Mutex::new(GamepadEngineCore::new(config))),
            on_action,
            on_controllers_changed: Mutex::new(None),
            foreground_check: Mutex::new(None),
            running: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(Instant::now()),
            worker: Mutex::new(None),
            dispatcher_tx: Mutex::new(None),
            dispatcher_threads: Mutex::new(Vec::new()),
            msg_hwnd: Arc::new(Mutex::new(None)),
        })
    }

    pub fn set_on_controllers_changed(&self, cb: GamepadControllersChangedCallback) {
        if let Ok(mut guard) = self.on_controllers_changed.lock() {
            *guard = Some(cb);
        }
    }

    pub fn set_foreground_check(&self, check: GamepadForegroundCheck) {
        if let Ok(mut guard) = self.foreground_check.lock() {
            *guard = Some(check);
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn is_foreground_active(&self) -> bool {
        self.foreground_check
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|f| f()))
            .unwrap_or(false)
    }

    pub fn update_config(&self, config: GamepadConfig) {
        if let Ok(mut core) = self.core.lock() {
            core.update_config(config);
        }
        self.wake_worker();
    }

    pub fn start_recording(&self, action: &str) -> Result<(), String> {
        let now_ms = self.now_ms();
        let res = self
            .core
            .lock()
            .map_err(|_| "Gamepad state lock poisoned".to_string())?
            .start_recording(action, now_ms);
        self.wake_worker();
        res
    }

    pub fn cancel_recording(&self) {
        if let Ok(mut core) = self.core.lock() {
            core.cancel_recording();
        }
        self.wake_worker();
    }

    pub fn poll_record_status(&self) -> GamepadRecordStatus {
        let now_ms = self.now_ms();
        self.core
            .lock()
            .map(|mut core| core.poll_record_status(now_ms))
            .unwrap_or_else(|_| GamepadRecordStatus {
                state: "idle".to_string(),
                action: None,
                combo: None,
                display: None,
                live_combo: None,
                live_display: None,
                detected_glyph_style: "xbox".to_string(),
            })
    }

    pub fn telemetry_snapshot(&self) -> GamepadTelemetrySnapshot {
        let now_ms = self.now_ms();
        self.core
            .lock()
            .map(|core| core.telemetry_snapshot(now_ms))
            .unwrap_or_else(|_| GamepadTelemetrySnapshot {
                enabled: false,
                hud_safe_area: false,
                glyph_style: "auto".to_string(),
                detected_glyph_style: "xbox".to_string(),
                trigger_threshold: 0.45,
                stick_deadzone: 0.20,
                poll_hz: 0,
                foreground_active: false,
                connected_controllers: Vec::new(),
            })
    }

    /// Start the background XInput + RawInput HID worker thread (action dispatcher spawns lazily on first event;
    /// skipped in `GH_DESKTOP_SANDBOX`).
    pub fn start(self: &Arc<Self>) {
        if crate::runtime::is_desktop_sandbox_env() {
            return;
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }

        let me = Arc::clone(self);
        match std::thread::Builder::new()
            .name("gh-gamepad".into())
            .spawn(move || me.worker_loop())
        {
            Ok(handle) => {
                if let Ok(mut guard) = self.worker.lock() {
                    *guard = Some(handle);
                }
            }
            Err(_) => {
                self.running.store(false, Ordering::SeqCst);
            }
        }
    }

    fn ensure_dispatcher_tx(
        self: &Arc<Self>,
    ) -> Option<std::sync::mpsc::Sender<GamepadDispatchEvent>> {
        if !self.running.load(Ordering::Acquire) {
            return None;
        }
        if let Ok(guard) = self.dispatcher_tx.lock()
            && let Some(ref tx) = *guard
        {
            return Some(tx.clone());
        }
        let mut dt_guard = self.dispatcher_threads.lock().ok()?;
        if !self.running.load(Ordering::Acquire) {
            return None;
        }
        if let Ok(guard) = self.dispatcher_tx.lock()
            && let Some(ref tx) = *guard
        {
            return Some(tx.clone());
        }
        if !dt_guard.is_empty() {
            return None;
        }

        let (tx, rx) = std::sync::mpsc::channel::<GamepadDispatchEvent>();
        let shared_rx = Arc::new(Mutex::new(rx));
        let mut spawned = Vec::with_capacity(GAMEPAD_DISPATCH_WORKERS);
        for idx in 0..GAMEPAD_DISPATCH_WORKERS {
            let rx_worker = Arc::clone(&shared_rx);
            let running_disp = Arc::clone(&self.running);
            let on_action_disp = Arc::clone(&self.on_action);
            let me_disp = Arc::downgrade(self);
            if let Ok(handle) = std::thread::Builder::new()
                .name(format!("gh-gamepad-dispatch-{idx}"))
                .spawn(move || {
                    loop {
                        let next_evt = {
                            let Ok(guard) = rx_worker.lock() else {
                                break;
                            };
                            guard.recv().ok()
                        };
                        let Some(evt) = next_evt else {
                            break;
                        };
                        if !running_disp.load(Ordering::Acquire) {
                            break;
                        }
                        match evt {
                            GamepadDispatchEvent::Action(act) => on_action_disp(&act),
                            GamepadDispatchEvent::ControllersChanged => {
                                if let Some(mgr) = me_disp.upgrade()
                                    && let Some(cb) = mgr
                                        .on_controllers_changed
                                        .lock()
                                        .ok()
                                        .and_then(|g| g.clone())
                                {
                                    cb();
                                }
                            }
                        }
                    }
                })
            {
                spawned.push(handle);
            }
        }
        if spawned.is_empty() {
            return None;
        }

        *dt_guard = spawned;
        if let Ok(mut guard) = self.dispatcher_tx.lock() {
            *guard = Some(tx.clone());
        }
        Some(tx)
    }

    /// Stop background threads cleanly (never holds a mutex across join).
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.dispatcher_tx.lock().ok().and_then(|mut g| g.take());
        self.wake_worker();
        let worker = self.worker.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = worker {
            let _ = h.join();
        }
        let _ = self.dispatcher_tx.lock().ok().and_then(|mut g| g.take());
        let disps = self
            .dispatcher_threads
            .lock()
            .ok()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        let deadline = Instant::now() + Duration::from_millis(GAMEPAD_DISPATCH_JOIN_TIMEOUT_MS);
        for h in disps {
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }

    fn wake_worker(&self) {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
        const WM_APP_WAKE: u32 = WM_APP + 1;
        if let Ok(guard) = self.msg_hwnd.lock()
            && let Some(raw) = *guard
            && raw != 0
        {
            let _ = unsafe { PostMessageW(Some(HWND(raw as *mut _)), WM_APP_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    fn dispatch_actions(self: &Arc<Self>, actions: Vec<String>) {
        if actions.is_empty() {
            return;
        }
        if let Some(tx) = self.ensure_dispatcher_tx() {
            for act in actions {
                let _ = tx.send(GamepadDispatchEvent::Action(act));
            }
        }
    }

    /// Tells the app when a controller joins or leaves while at least one is connected, because
    /// the button names to show (`R3 + □` or `R3 + X`) can change. When the last one leaves,
    /// the labels keep the names of the controller the player just used.
    fn notify_controllers_changed(self: &Arc<Self>, prev_count: usize, new_count: usize) {
        if prev_count != new_count
            && new_count > 0
            && let Some(tx) = self.ensure_dispatcher_tx()
        {
            let _ = tx.send(GamepadDispatchEvent::ControllersChanged);
        }
    }

    fn remove_device(self: &Arc<Self>, key: DeviceKey, now_ms: u64) {
        let mut prev_count = 0usize;
        let mut new_count = 0usize;
        if let Ok(mut core) = self.core.lock() {
            prev_count = core.connected_count();
            core.remove_device(key, now_ms);
            new_count = core.connected_count();
        }
        self.notify_controllers_changed(prev_count, new_count);
    }

    fn register_raw_hid_entry(self: &Arc<Self>, handle_key: usize, entry: &RawHidDeviceEntry, now_ms: u64) {
        let mut prev_count = 0usize;
        let mut new_count = 0usize;
        if let Ok(mut core) = self.core.lock() {
            prev_count = core.connected_count();
            core.register_connected_device(
                DeviceKey::RawHid(handle_key),
                GamepadBackend::RawInputHid,
                &entry.vid_pid,
                None,
                "rawinput_idle",
                entry.glyph,
                now_ms,
            );
            new_count = core.connected_count();
        }
        self.notify_controllers_changed(prev_count, new_count);
    }

    fn try_register_vacant_raw_hid(
        self: &Arc<Self>,
        raw_devices: &mut HashMap<usize, RawHidDeviceEntry>,
        rejected_raw_handles: &mut HashSet<usize>,
        handle_key: usize,
        raw_handle: *mut std::ffi::c_void,
        db: &GamepadDb,
        now_ms: u64,
    ) {
        if rejected_raw_handles.contains(&handle_key) {
            return;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = raw_devices.entry(handle_key) {
            let kb_ids = collect_keyboard_vid_pids();
            if let Some(entry) = inspect_raw_hid_device(raw_handle, db, &kb_ids) {
                self.register_raw_hid_entry(handle_key, &entry, now_ms);
                slot.insert(entry);
            } else {
                rejected_raw_handles.insert(handle_key);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_raw_hid_report(
        self: &Arc<Self>,
        handle_key: usize,
        vid: u16,
        pid: u16,
        vid_pid: &str,
        glyph: GamepadGlyphStyle,
        is_bluetooth: bool,
        generic_desc: Option<&GenericHidDescriptor>,
        db: &GamepadDb,
        report: &[u8],
        now_ms: u64,
        fg_active: bool,
        threshold: f32,
        is_recording: bool,
        last_dedup_state: &mut Option<(u32, u32, u32, bool)>,
        scratch_report: &mut Vec<u8>,
    ) {
        let decoded =
            decode_known_hid_report_with_transport(vid, pid, report, is_bluetooth, threshold)
                .or_else(|| {
                    generic_desc.and_then(|d| {
                        d.decode_with_db(vid, pid, report, db, threshold, scratch_report)
                    })
                });
        if let Some(st) = decoded {
            let dedup_key = (st.button_mask, st.lt.to_bits(), st.rt.to_bits(), fg_active);
            if !is_recording && *last_dedup_state == Some(dedup_key) {
                return;
            }
            *last_dedup_state = Some(dedup_key);
            let mut prev_count = 0usize;
            let mut new_count = 0usize;
            let actions = self
                .core
                .lock()
                .map(|mut core| {
                    prev_count = core.connected_count();
                    let out = core.update_device(
                        DeviceKey::RawHid(handle_key),
                        GamepadBackend::RawInputHid,
                        vid_pid,
                        None,
                        st.protocol,
                        glyph,
                        st.button_mask,
                        st.lt,
                        st.rt,
                        now_ms,
                        fg_active,
                    );
                    new_count = core.connected_count();
                    out
                })
                .unwrap_or_default();
            self.notify_controllers_changed(prev_count, new_count);
            self.dispatch_actions(actions);
        }
    }

    fn worker_loop(self: Arc<Self>) {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::Input::XboxController::{
            XINPUT_STATE, XInputGetState,
        };
        use windows::Win32::UI::Input::{
            HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_HEADER, RID_INPUT,
            RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIM_TYPEHID, RegisterRawInputDevices,
            GetRawInputData,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
            PM_REMOVE, PeekMessageW, RegisterClassW, TranslateMessage, WM_INPUT,
            WM_INPUT_DEVICE_CHANGE, WNDCLASSW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjects, QS_ALLINPUT};

        const GIDC_ARRIVAL: usize = 1;
        const GIDC_REMOVAL: usize = 2;
        const WM_APP_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
        const FG_REFRESH_INTERVAL: Duration = Duration::from_millis(100);

        unsafe extern "system" fn msg_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let virtual_desk = crate::virtual_desktop::active();
        let db = GamepadDb::load_default();
        let mut raw_devices: HashMap<usize, RawHidDeviceEntry> = HashMap::new();
        let mut rejected_raw_handles: HashSet<usize> = HashSet::new();
        let mut virtual_raw_packets: HashMap<usize, u32> = HashMap::new();
        let mut virtual_raw_fg: HashMap<usize, bool> = HashMap::new();
        let mut xinput_connected = [false; 4];
        let mut xinput_prev_packet: [Option<u32>; 4] = [None; 4];
        let mut xinput_prev_fg = [false; 4];
        let mut raw_buf_u64: Vec<u64> = Vec::with_capacity(64);
        let mut scratch_report: Vec<u8> = Vec::with_capacity(128);
        let mut wait_handles: Vec<HANDLE> = Vec::with_capacity(16);
        let mut disconnected_raw: Vec<usize> = Vec::new();
        let mut cached_fg_active = false;
        let mut prev_raw_hid_stream_active = false;
        let mut next_fg_refresh = Instant::now();
        let mut next_xinput_poll = Instant::now();
        let mut next_disconnected_xinput_scan = Instant::now();

        let class_name = windows::core::w!("GenshinHelperGamepadMsg");
        let hinstance = unsafe { GetModuleHandleW(None).ok().map(Into::into) };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(msg_wnd_proc),
            hInstance: hinstance.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                windows::core::w!("GH_Gamepad"),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                hinstance,
                None,
            )
        }
        .ok();

        if let Some(h) = hwnd {
            if let Ok(mut guard) = self.msg_hwnd.lock() {
                *guard = Some(h.0 as isize);
            }
            if let Some(desk) = virtual_desk {
                let wake_me = Arc::clone(&self);
                desk.set_gamepad_waker(Some(Arc::new(move || wake_me.wake_worker())));
            } else {
                let rids = [
                    RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x05, // Gamepad
                        dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                        hwndTarget: h,
                    },
                    RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x04, // Joystick
                        dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                        hwndTarget: h,
                    },
                ];
                if unsafe { RegisterRawInputDevices(&rids, size_of::<RAWINPUTDEVICE>() as u32) }
                    .is_ok()
                {
                    refresh_raw_device_catalog(&mut raw_devices, &db);
                    let init_ms = self.now_ms();
                    for (&handle_key, dev) in &raw_devices {
                        self.register_raw_hid_entry(handle_key, dev, init_ms);
                    }
                }
            }
        }

        while self.running.load(Ordering::SeqCst) {
            let now_inst = Instant::now();
            let now_ms = self.now_ms();
            let mut wake_requested = false;
            let (mut enabled, mut is_recording, mut trigger_threshold) = self
                .core
                .lock()
                .map(|c| {
                    (
                        c.config().enabled,
                        c.is_recording(),
                        c.config().trigger_threshold,
                    )
                })
                .unwrap_or((false, false, 0.45));
            let mut should_stream = enabled || is_recording;

            let has_any_controller =
                !raw_devices.is_empty() || xinput_connected.iter().any(|&c| c);
            let mut fg_refreshed_this_tick = false;
            if should_stream && has_any_controller {
                if now_inst >= next_fg_refresh {
                    cached_fg_active = self.is_foreground_active();
                    next_fg_refresh = now_inst + FG_REFRESH_INTERVAL;
                    fg_refreshed_this_tick = true;
                }
            } else {
                cached_fg_active = false;
            }
            let mut fg_active = cached_fg_active;

            // 1. Poll RawInput messages cleanly (device arrival/removal, wakeups, and fallback WM_INPUT).
            if let Some(_h) = hwnd {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
                    match msg.message {
                        WM_APP_WAKE => {
                            wake_requested = true;
                        }
                        WM_INPUT_DEVICE_CHANGE if virtual_desk.is_none() => {
                            wake_requested = true;
                            let handle_key = msg.lParam.0 as usize;
                            match msg.wParam.0 {
                                GIDC_ARRIVAL => {
                                    rejected_raw_handles.remove(&handle_key);
                                    next_disconnected_xinput_scan = now_inst;
                                    self.try_register_vacant_raw_hid(
                                        &mut raw_devices,
                                        &mut rejected_raw_handles,
                                        handle_key,
                                        msg.lParam.0 as *mut c_void,
                                        &db,
                                        now_ms,
                                    );
                                }
                                GIDC_REMOVAL => {
                                    rejected_raw_handles.remove(&handle_key);
                                    raw_devices.remove(&handle_key);
                                    self.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                                }
                                _ => {}
                            }
                        }
                        WM_INPUT if virtual_desk.is_none() => {
                            let hraw = HRAWINPUT(msg.lParam.0 as *mut c_void);
                            let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
                            let mut header = RAWINPUTHEADER::default();
                            let mut hdr_cb = hdr_size;
                            let res_hdr = unsafe {
                                GetRawInputData(
                                    hraw,
                                    RID_HEADER,
                                    Some((&mut header as *mut RAWINPUTHEADER).cast::<c_void>()),
                                    &mut hdr_cb,
                                    hdr_size,
                                )
                            };
                            if res_hdr != u32::MAX
                                && header.dwType == RIM_TYPEHID.0
                                && !header.hDevice.is_invalid()
                            {
                                let handle_key = header.hDevice.0 as usize;
                                if !rejected_raw_handles.contains(&handle_key) {
                                    if !raw_devices.contains_key(&handle_key) {
                                        self.try_register_vacant_raw_hid(
                                            &mut raw_devices,
                                            &mut rejected_raw_handles,
                                            handle_key,
                                            header.hDevice.0,
                                            &db,
                                            now_ms,
                                        );
                                    }
                                    if (is_recording || (enabled && fg_active))
                                        && raw_devices
                                            .get(&handle_key)
                                            .is_some_and(|dev| dev.reader.is_none())
                                    {
                                        let mut cb_size = 0u32;
                                        let res0 = unsafe {
                                            GetRawInputData(
                                                hraw,
                                                RID_INPUT,
                                                None,
                                                &mut cb_size,
                                                hdr_size,
                                            )
                                        };
                                        if res0 == 0 && cb_size > 0 && cb_size <= 16384 {
                                            let needed_u64 = (cb_size as usize).div_ceil(8);
                                            if raw_buf_u64.len() < needed_u64 {
                                                raw_buf_u64.resize(needed_u64, 0);
                                            }
                                            let copied = unsafe {
                                                GetRawInputData(
                                                    hraw,
                                                    RID_INPUT,
                                                    Some(raw_buf_u64.as_mut_ptr() as *mut c_void),
                                                    &mut cb_size,
                                                    hdr_size,
                                                )
                                            };
                                            if copied != u32::MAX
                                                && (copied as usize) >= size_of::<RAWINPUTHEADER>()
                                                && let Some(dev) = raw_devices.get_mut(&handle_key)
                                            {
                                                let RawHidDeviceEntry {
                                                    vid,
                                                    pid,
                                                    vid_pid,
                                                    glyph,
                                                    is_bluetooth,
                                                    generic_desc,
                                                    last_dedup_state,
                                                    ..
                                                } = dev;
                                                let raw_ptr = raw_buf_u64.as_ptr() as *const RAWINPUT;
                                                let base_offset =
                                                    std::mem::offset_of!(RAWINPUT, data.hid.bRawData);
                                                if (copied as usize) >= base_offset {
                                                    let hid_header = unsafe { &(*raw_ptr).data.hid };
                                                    let report_len = hid_header.dwSizeHid as usize;
                                                    let report_count = hid_header.dwCount as usize;
                                                    let total_needed = base_offset.saturating_add(
                                                        report_len.saturating_mul(report_count),
                                                    );
                                                    let raw_bytes = unsafe {
                                                        std::slice::from_raw_parts(
                                                            raw_buf_u64.as_ptr() as *const u8,
                                                            copied as usize,
                                                        )
                                                    };
                                                    if report_len > 0 && total_needed <= raw_bytes.len()
                                                    {
                                                        prev_raw_hid_stream_active = true;
                                                        for idx in 0..report_count {
                                                            let start =
                                                                base_offset + idx * report_len;
                                                            let report =
                                                                &raw_bytes[start..start + report_len];
                                                            self.process_raw_hid_report(
                                                                handle_key,
                                                                *vid,
                                                                *pid,
                                                                vid_pid.as_str(),
                                                                *glyph,
                                                                *is_bluetooth,
                                                                generic_desc.as_ref(),
                                                                &db,
                                                                report,
                                                                now_ms,
                                                                fg_active,
                                                                trigger_threshold,
                                                                is_recording,
                                                                last_dedup_state,
                                                                &mut scratch_report,
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            unsafe {
                                let _ = DefWindowProcW(msg.hwnd, msg.message, msg.wParam, msg.lParam);
                            }
                        }
                        _ => unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        },
                    }
                }
            }

            if wake_requested {
                (enabled, is_recording, trigger_threshold) = self
                    .core
                    .lock()
                    .map(|c| {
                        (
                            c.config().enabled,
                            c.is_recording(),
                            c.config().trigger_threshold,
                        )
                    })
                    .unwrap_or((false, false, 0.45));
                should_stream = enabled || is_recording;
                let has_any_now =
                    !raw_devices.is_empty() || xinput_connected.iter().any(|&c| c);
                if should_stream && has_any_now {
                    cached_fg_active = self.is_foreground_active();
                    next_fg_refresh = Instant::now() + FG_REFRESH_INTERVAL;
                    fg_refreshed_this_tick = true;
                } else {
                    cached_fg_active = false;
                }
                fg_active = cached_fg_active;
                xinput_prev_packet = [None; 4];
                next_disconnected_xinput_scan = Instant::now();
            }

            // Lazily open OverlappedHidReader handles only while active or recording, and close
            // immediately when disabled (zero idle CreateFileW handles on user peripherals).
            if let Some(desk) = virtual_desk {
                let v_hids = desk.virtual_raw_hid_gamepads();
                let mut active_keys = HashSet::with_capacity(v_hids.len());
                for &(slot, _) in &v_hids {
                    active_keys.insert(VIRTUAL_RAW_HID_BASE + usize::from(slot));
                }
                disconnected_raw.clear();
                for &handle_key in raw_devices.keys() {
                    if !active_keys.contains(&handle_key) {
                        disconnected_raw.push(handle_key);
                    }
                }
                for handle_key in disconnected_raw.drain(..) {
                    raw_devices.remove(&handle_key);
                    virtual_raw_packets.remove(&handle_key);
                    virtual_raw_fg.remove(&handle_key);
                    self.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                }
                for (slot, st) in v_hids {
                    let handle_key = VIRTUAL_RAW_HID_BASE + usize::from(slot);
                    let Some((vid, pid, report)) = virtual_raw_hid_spec(&st) else {
                        continue;
                    };
                    let needs_register = raw_devices
                        .get(&handle_key)
                        .is_none_or(|d| d.vid != vid || d.pid != pid);
                    if needs_register {
                        if raw_devices.remove(&handle_key).is_some() {
                            virtual_raw_packets.remove(&handle_key);
                            virtual_raw_fg.remove(&handle_key);
                            self.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                        }
                        let entry = RawHidDeviceEntry {
                            vid,
                            pid,
                            vid_pid: format_vid_pid(vid, pid),
                            glyph: infer_glyph_family(vid, pid),
                            is_bluetooth: false,
                            device_path: None,
                            report_len: report.len(),
                            generic_desc: None,
                            reader_open_attempted: false,
                            reader: None,
                            last_dedup_state: None,
                        };
                        self.register_raw_hid_entry(handle_key, &entry, now_ms);
                        raw_devices.insert(handle_key, entry);
                        if should_stream && !fg_refreshed_this_tick {
                            cached_fg_active = self.is_foreground_active();
                            next_fg_refresh = Instant::now() + FG_REFRESH_INTERVAL;
                            fg_active = cached_fg_active;
                            fg_refreshed_this_tick = true;
                        }
                    }
                    if should_stream
                        && (virtual_raw_packets.get(&handle_key) != Some(&st.packet)
                            || virtual_raw_fg.get(&handle_key) != Some(&fg_active)
                            || is_recording)
                        && let Some(dev) = raw_devices.get_mut(&handle_key)
                    {
                        virtual_raw_packets.insert(handle_key, st.packet);
                        virtual_raw_fg.insert(handle_key, fg_active);
                        let RawHidDeviceEntry {
                            vid,
                            pid,
                            vid_pid,
                            glyph,
                            last_dedup_state,
                            ..
                        } = dev;
                        self.process_raw_hid_report(
                            handle_key,
                            *vid,
                            *pid,
                            vid_pid.as_str(),
                            *glyph,
                            false,
                            None,
                            &db,
                            &report,
                            now_ms,
                            fg_active,
                            trigger_threshold,
                            is_recording,
                            last_dedup_state,
                            &mut scratch_report,
                        );
                    }
                }
            } else {
                let raw_hid_stream_active = is_recording || (enabled && fg_active);
                let dropped_active_readers =
                    sync_raw_hid_readers(&mut raw_devices, raw_hid_stream_active);
                if !raw_hid_stream_active
                    && (prev_raw_hid_stream_active || dropped_active_readers)
                    && let Ok(mut core) = self.core.lock()
                {
                    neutralize_raw_hid_devices(&mut core, &raw_devices, now_ms);
                }
                prev_raw_hid_stream_active = raw_hid_stream_active;

                // 1b. Drain non-blocking shared overlapped HID streams (works reliably even when Win11 withholds background WM_INPUT).
                if raw_hid_stream_active {
                    disconnected_raw.clear();
                    for (&handle_key, dev) in &mut raw_devices {
                        let RawHidDeviceEntry {
                            vid,
                            pid,
                            vid_pid,
                            glyph,
                            is_bluetooth,
                            generic_desc,
                            reader,
                            last_dedup_state,
                            ..
                        } = dev;
                        let Some(reader) = reader.as_mut() else {
                            continue;
                        };
                        let vid = *vid;
                        let pid = *pid;
                        let glyph = *glyph;
                        let is_bluetooth = *is_bluetooth;
                        let vid_pid_ref = vid_pid.as_str();
                        let generic_desc_ref = generic_desc.as_ref();
                        let ok = reader.drain_ready(16, |report| {
                            self.process_raw_hid_report(
                                handle_key,
                                vid,
                                pid,
                                vid_pid_ref,
                                glyph,
                                is_bluetooth,
                                generic_desc_ref,
                                &db,
                                report,
                                now_ms,
                                fg_active,
                                trigger_threshold,
                                is_recording,
                                last_dedup_state,
                                &mut scratch_report,
                            );
                        });
                        if !ok {
                            disconnected_raw.push(handle_key);
                        }
                    }
                    for handle_key in disconnected_raw.drain(..) {
                        raw_devices.remove(&handle_key);
                        self.remove_device(DeviceKey::RawHid(handle_key), now_ms);
                    }
                }
            }

            // 2. Poll connected XInput slots when due; rescan disconnected slots every 4s (or wake/arrival).
            let poll_now = Instant::now();
            let poll_due = wake_requested || poll_now >= next_xinput_poll;
            let disconnected_scan_due =
                wake_requested || poll_now >= next_disconnected_xinput_scan;
            if disconnected_scan_due {
                next_disconnected_xinput_scan = poll_now + Duration::from_secs(4);
            }
            if poll_due || disconnected_scan_due {
                for (slot_idx, was_connected) in xinput_connected.iter_mut().enumerate() {
                    if !*was_connected && !disconnected_scan_due {
                        continue;
                    }
                    if *was_connected && !poll_due {
                        continue;
                    }
                    let mut xstate = XINPUT_STATE::default();
                    let rc = if let Some(desk) = virtual_desk {
                        fill_virtual_xinput_state(desk, slot_idx as u8, &mut xstate)
                    } else {
                        unsafe { XInputGetState(slot_idx as u32, &mut xstate) }
                    };
                    if rc == 0 {
                        let newly_connected = !*was_connected;
                        *was_connected = true;
                        if newly_connected && should_stream && !fg_refreshed_this_tick {
                            cached_fg_active = self.is_foreground_active();
                            next_fg_refresh = Instant::now() + FG_REFRESH_INTERVAL;
                            fg_active = cached_fg_active;
                            fg_refreshed_this_tick = true;
                        }
                        if !newly_connected
                            && !is_recording
                            && fg_active == xinput_prev_fg[slot_idx]
                            && xinput_prev_packet[slot_idx] == Some(xstate.dwPacketNumber)
                        {
                            continue;
                        }
                        xinput_prev_packet[slot_idx] = Some(xstate.dwPacketNumber);
                        xinput_prev_fg[slot_idx] = fg_active;
                        let mask = xinput_buttons_to_mask(xstate.Gamepad.wButtons.0);
                        let lt = f32::from(xstate.Gamepad.bLeftTrigger) / 255.0;
                        let rt = f32::from(xstate.Gamepad.bRightTrigger) / 255.0;
                        let mut prev_count = 0usize;
                        let mut new_count = 0usize;
                        let actions = self
                            .core
                            .lock()
                            .map(|mut core| {
                                prev_count = core.connected_count();
                                let out = core.update_device(
                                    DeviceKey::XInput(slot_idx as u8),
                                    GamepadBackend::XInput,
                                    "045E:028E",
                                    Some(slot_idx as u8),
                                    "xinput_1_4",
                                    GamepadGlyphStyle::Xbox,
                                    mask,
                                    lt,
                                    rt,
                                    now_ms,
                                    fg_active,
                                );
                                new_count = core.connected_count();
                                out
                            })
                            .unwrap_or_default();
                        self.notify_controllers_changed(prev_count, new_count);
                        self.dispatch_actions(actions);
                    } else if *was_connected {
                        *was_connected = false;
                        xinput_prev_packet[slot_idx] = None;
                        xinput_prev_fg[slot_idx] = false;
                        self.remove_device(DeviceKey::XInput(slot_idx as u8), now_ms);
                    }
                }
            }

            // 3. Adaptive sleep using MsgWaitForMultipleObjects (instant wakeup on WM_INPUT/device arrival).
            let (sleep_ms, _poll_hz) = {
                if let Ok(mut core) = self.core.lock() {
                    let connected = core.connected_count() > 0;
                    let rec = core.is_recording();
                    let active_mode = rec || (core.config().enabled && fg_active && connected);
                    let (ms, hz) = if active_mode {
                        (ACTIVE_POLL_INTERVAL_MS, 60u32)
                    } else if connected {
                        (BACKGROUND_POLL_INTERVAL_MS, 4u32)
                    } else {
                        (IDLE_POLL_INTERVAL_MS, 1u32)
                    };
                    core.set_poll_metrics(hz, fg_active);
                    (ms as u32, hz)
                } else {
                    (IDLE_POLL_INTERVAL_MS as u32, 1u32)
                }
            };
            if poll_due {
                next_xinput_poll = Instant::now() + Duration::from_millis(u64::from(sleep_ms));
            }
            let wait_ms = next_xinput_poll
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u128::from(sleep_ms))
                .max(1) as u32;

            wait_handles.clear();
            for dev in raw_devices.values() {
                if let Some(ref reader) = dev.reader
                    && wait_handles.len() < 63
                {
                    wait_handles.push(reader.event_handle());
                }
            }

            if hwnd.is_some() || !wait_handles.is_empty() {
                let slice = if wait_handles.is_empty() {
                    None
                } else {
                    Some(wait_handles.as_slice())
                };
                unsafe {
                    let _ = MsgWaitForMultipleObjects(slice, false, wait_ms, QS_ALLINPUT);
                }
            } else {
                std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
            }
        }

        if let Some(desk) = virtual_desk {
            desk.set_gamepad_waker(None);
        }
        if let Ok(mut guard) = self.msg_hwnd.lock() {
            *guard = None;
        }
        if let Some(h) = hwnd {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

impl Drop for GamepadManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn query_raw_device_path(hdev: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use std::ffi::c_void;
    use windows::Win32::UI::Input::{GetRawInputDeviceInfoW, RIDI_DEVICENAME};

    let mut name_chars = 0u32;
    unsafe {
        GetRawInputDeviceInfoW(Some(hdev), RIDI_DEVICENAME, None, &mut name_chars);
    }
    if name_chars == 0 || name_chars >= 1024 {
        return None;
    }
    let mut wide = vec![0u16; name_chars as usize];
    let rc_name = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICENAME,
            Some(wide.as_mut_ptr().cast::<c_void>()),
            &mut name_chars,
        )
    };
    if rc_name == u32::MAX {
        return None;
    }
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let path = String::from_utf16_lossy(&wide[..len]);
    if path.is_empty() { None } else { Some(path) }
}

fn collect_keyboard_vid_pids() -> HashSet<(u16, u16)> {
    use windows::Win32::UI::Input::{GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEKEYBOARD};

    let mut out = HashSet::new();
    let mut count = 0u32;
    let elem_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    if unsafe { GetRawInputDeviceList(None, &mut count, elem_size) } == u32::MAX || count == 0 {
        return out;
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, elem_size) };
    if got == u32::MAX {
        return out;
    }
    for dev in list.into_iter().take(got as usize) {
        if dev.dwType == RIM_TYPEKEYBOARD
            && !dev.hDevice.is_invalid()
            && let Some(path) = query_raw_device_path(dev.hDevice)
            && let Some((vid, pid)) = parse_vid_pid_from_raw_device_path(&path)
        {
            out.insert((vid, pid));
        }
    }
    out
}

fn sync_raw_hid_readers(
    raw_devices: &mut HashMap<usize, RawHidDeviceEntry>,
    should_stream: bool,
) -> bool {
    let mut dropped_any = false;
    for dev in raw_devices.values_mut() {
        if !should_stream {
            if dev.reader.take().is_some() {
                dropped_any = true;
            }
            dev.reader_open_attempted = false;
            dev.last_dedup_state = None;
        } else if dev.reader.is_none() && !dev.reader_open_attempted {
            dev.reader_open_attempted = true;
            if let Some(ref path) = dev.device_path {
                dev.reader = OverlappedHidReader::open(path, dev.report_len);
            }
        }
    }
    dropped_any
}

/// Feeds a neutral zeroed report (`fg_active = false`) into `GamepadEngineCore` for all tracked
/// RawHID devices when streaming pauses (Alt+Tab, gamepad disabled, or recording stop), ensuring
/// held buttons and binding latches never remain stuck once RawHID reads stop.
fn neutralize_raw_hid_devices(
    core: &mut GamepadEngineCore,
    raw_devices: &HashMap<usize, RawHidDeviceEntry>,
    now_ms: u64,
) {
    for (&handle_key, dev) in raw_devices {
        let dev_key = DeviceKey::RawHid(handle_key);
        let protocol = core
            .devices
            .get(&dev_key)
            .map_or("rawinput_idle", |d| d.protocol);
        let _ = core.update_device(
            dev_key,
            GamepadBackend::RawInputHid,
            &dev.vid_pid,
            None,
            protocol,
            dev.glyph,
            0,
            0.0,
            0.0,
            now_ms,
            false,
        );
    }
}

fn inspect_raw_hid_device(
    raw_handle: *mut std::ffi::c_void,
    db: &GamepadDb,
    keyboard_vid_pids: &HashSet<(u16, u16)>,
) -> Option<RawHidDeviceEntry> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::Input::{
        GetRawInputDeviceInfoW, RID_DEVICE_INFO, RIDI_DEVICEINFO, RIDI_PREPARSEDDATA, RIM_TYPEHID,
    };

    if raw_handle.is_null() {
        return None;
    }
    let hdev = HANDLE(raw_handle);

    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut info_size = info.cbSize;
    let rc_info = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICEINFO,
            Some((&mut info as *mut RID_DEVICE_INFO).cast::<c_void>()),
            &mut info_size,
        )
    };
    if rc_info == u32::MAX || info.dwType != RIM_TYPEHID {
        return None;
    }
    let hid = unsafe { info.Anonymous.hid };
    if hid.usUsagePage != 0x01 || !matches!(hid.usUsage, 0x04 | 0x05) {
        return None;
    }

    // Check RawInput path solely for Microsoft `IG_` XInput mirror exclusion and
    // transient shared-read Overlapped HID opening (never persisted or logged).
    let device_path = query_raw_device_path(hdev);
    if device_path.as_deref().is_some_and(is_xinput_raw_device_path) {
        return None;
    }

    let vid = hid.dwVendorId as u16;
    let pid = hid.dwProductId as u16;

    let mut preparsed_size = 0u32;
    unsafe {
        GetRawInputDeviceInfoW(Some(hdev), RIDI_PREPARSEDDATA, None, &mut preparsed_size);
    }
    let generic_desc = if preparsed_size > 0 && preparsed_size <= 65536 {
        let mut bytes = vec![0u8; preparsed_size as usize];
        let rc_pp = unsafe {
            GetRawInputDeviceInfoW(
                Some(hdev),
                RIDI_PREPARSEDDATA,
                Some(bytes.as_mut_ptr().cast::<c_void>()),
                &mut preparsed_size,
            )
        };
        if rc_pp != u32::MAX {
            GenericHidDescriptor::from_preparsed_bytes(bytes)
        } else {
            None
        }
    } else {
        None
    };

    if should_ignore_raw_hid_device(
        vid,
        pid,
        device_path.as_deref(),
        generic_desc.as_ref(),
        db,
        keyboard_vid_pids,
    )
    .is_some()
    {
        return None;
    }

    let is_bluetooth = device_path
        .as_deref()
        .is_some_and(is_bluetooth_raw_device_path);
    let default_report_len =
        if is_bluetooth && (is_sony_dualsense(vid, pid) || is_sony_ds4(vid, pid)) {
            78
        } else {
            64
        };
    let report_len = generic_desc
        .as_ref()
        .map(|d| d.input_report_len())
        .filter(|&n| n > 0)
        .unwrap_or(default_report_len);

    Some(RawHidDeviceEntry {
        vid,
        pid,
        vid_pid: format_vid_pid(vid, pid),
        glyph: infer_glyph_family(vid, pid),
        is_bluetooth,
        device_path,
        report_len,
        generic_desc,
        reader_open_attempted: false,
        reader: None,
        last_dedup_state: None,
    })
}

fn refresh_raw_device_catalog(raw_devices: &mut HashMap<usize, RawHidDeviceEntry>, db: &GamepadDb) {
    use windows::Win32::UI::Input::{
        GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEHID, RIM_TYPEKEYBOARD,
    };

    let mut count = 0u32;
    let elem_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    if unsafe { GetRawInputDeviceList(None, &mut count, elem_size) } == u32::MAX || count == 0 {
        return;
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, elem_size) };
    if got == u32::MAX {
        return;
    }
    let slice = &list[..got as usize];
    let mut keyboard_vid_pids = HashSet::new();
    for dev in slice {
        if dev.dwType == RIM_TYPEKEYBOARD
            && !dev.hDevice.is_invalid()
            && let Some(path) = query_raw_device_path(dev.hDevice)
            && let Some((vid, pid)) = parse_vid_pid_from_raw_device_path(&path)
        {
            keyboard_vid_pids.insert((vid, pid));
        }
    }
    for dev in slice {
        if dev.dwType == RIM_TYPEHID && !dev.hDevice.is_invalid() {
            let key = dev.hDevice.0 as usize;
            if !raw_devices.contains_key(&key)
                && let Some(entry) = inspect_raw_hid_device(dev.hDevice.0, db, &keyboard_vid_pids)
            {
                raw_devices.insert(key, entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn config_with_bindings(pairs: &[(&str, &str)]) -> GamepadConfig {
        let mut bindings = BTreeMap::new();
        for &(k, v) in pairs {
            bindings.insert(k.to_string(), v.to_string());
        }
        GamepadConfig {
            enabled: true,
            bindings,
            ..GamepadConfig::default()
        }
    }

    #[test]
    fn chord_specificity_prefers_r3_plus_dpad_up_over_single_dpad_up() {
        let cfg = config_with_bindings(&[
            ("nav_mark", "r3+dpad_up"),
            ("nav_next", "dpad_up"),
        ]);
        let mut core = GamepadEngineCore::new(cfg);

        // Hold R3 first -> nothing fires.
        let r1 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1000,
            true,
        );
        assert!(r1.is_empty());

        // Press DpadUp while holding R3 -> only nav_mark fires, NOT nav_next!
        let r2 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1020,
            true,
        );
        assert_eq!(r2, vec!["nav_mark".to_string()]);

        // Releasing R3 while still holding DpadUp must NOT fire nav_next.
        let r3 = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1050,
            true,
        );
        assert!(r3.is_empty());
    }

    #[test]
    fn analog_trigger_hysteresis_prevents_jitter_chatter() {
        let cfg = config_with_bindings(&[("nav_mark", "rt")]);
        let mut core = GamepadEngineCore::new(cfg);

        // Below 0.45 threshold -> off.
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.40,
                1000,
                true,
            )
            .is_empty()
        );

        // Crosses 0.45 -> fires once.
        let fired = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.52,
            1020,
            true,
        );
        assert_eq!(fired, vec!["nav_mark".to_string()]);

        // Jitters down to 0.40 (above release threshold 0.38) -> stays latched!
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.40,
                1040,
                true,
            )
            .is_empty()
        );

        // Rises back to 0.55 -> must NOT double-fire because hysteresis kept it active!
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.55,
                1200,
                true,
            )
            .is_empty()
        );

        // Drops below release threshold -> unlatches.
        assert!(
            core.update_device(
                DeviceKey::XInput(0),
                GamepadBackend::XInput,
                "045E:028E",
                Some(0),
                "xinput_1_4",
                GamepadGlyphStyle::Xbox,
                0,
                0.0,
                0.20,
                1250,
                true,
            )
            .is_empty()
        );

        // Press again after guard -> fires cleanly.
        let refired = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.60,
            1400,
            true,
        );
        assert_eq!(refired, vec!["nav_mark".to_string()]);
    }

    #[test]
    fn multi_slot_slot1_works_and_disconnect_prevents_stuck_combo() {
        let cfg = config_with_bindings(&[("nav_mark", "r3+dpad_up")]);
        let mut core = GamepadEngineCore::new(cfg);

        // Slot 0 present idle; Slot 1 holds R3 then abruptly disconnects!
        core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            0,
            0.0,
            0.0,
            1000,
            true,
        );
        core.update_device(
            DeviceKey::XInput(1),
            GamepadBackend::XInput,
            "045E:028E",
            Some(1),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1010,
            true,
        );
        core.remove_device(DeviceKey::XInput(1), 1020);
        assert_eq!(core.connected_count(), 1);

        // Pressing only DpadUp on Slot 0 must NOT trigger r3+dpad_up!
        let r = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1040,
            true,
        );
        assert!(r.is_empty());
    }

    #[test]
    fn foreground_gate_blocks_dispatch_when_inactive() {
        let cfg = config_with_bindings(&[("nav_mark", "r3+dpad_up")]);
        let mut core = GamepadEngineCore::new(cfg);
        let r = core.update_device(
            DeviceKey::XInput(0),
            GamepadBackend::XInput,
            "045E:028E",
            Some(0),
            "xinput_1_4",
            GamepadGlyphStyle::Xbox,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1000,
            false,
        );
        assert!(r.is_empty());
    }

    #[test]
    fn record_session_captures_peak_chord_on_release_and_displays_ps_glyphs() {
        let cfg = GamepadConfig::default();
        let mut core = GamepadEngineCore::new(cfg);

        // Connect a PlayStation DualSense device first so Auto detects PS glyphs.
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            0,
            0.0,
            0.0,
            1000,
            true,
        );
        core.start_recording("nav_mark", 1010).unwrap();

        // Press R3 then DpadUp, then release R3, then release all.
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit(),
            0.0,
            0.0,
            1020,
            false,
        );
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1040,
            false,
        );
        let mid = core.poll_record_status(1045);
        assert_eq!(mid.state, "listening");
        assert_eq!(mid.live_display.as_deref(), Some("R3 + D-Up"));

        // Release all -> Captured!
        core.update_device(
            DeviceKey::RawHid(99),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            0,
            0.0,
            0.0,
            1080,
            false,
        );
        let done = core.poll_record_status(1090);
        assert_eq!(done.state, "captured");
        assert_eq!(done.combo.as_deref(), Some("r3+dpad_up"));
        assert_eq!(done.display.as_deref(), Some("R3 + D-Up"));
        assert_eq!(done.detected_glyph_style, "playstation");
    }

    /// Every connect and disconnect that leaves a controller must reach the app, or its cached
    /// button names keep the wrong family (ticket 7: a DualSense shown as `R3 + X`).
    #[test]
    fn controller_changes_notify_beyond_the_first_connect() {
        let mgr = GamepadManager::new(GamepadConfig::default(), Arc::new(|_: &str| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        let mgr_cb = Arc::downgrade(&mgr);
        mgr.set_on_controllers_changed(Arc::new(move || {
            if let Some(m) = mgr_cb.upgrade() {
                let _ = tx.send(m.telemetry_snapshot().detected_glyph_style);
            }
        }));
        mgr.running.store(true, Ordering::SeqCst);
        let entry = |vid: u16, pid: u16| RawHidDeviceEntry {
            vid,
            pid,
            vid_pid: format!("{vid:04X}:{pid:04X}"),
            glyph: crate::gamepad_hid::infer_glyph_family(vid, pid),
            is_bluetooth: false,
            device_path: None,
            report_len: 64,
            generic_desc: None,
            reader_open_attempted: false,
            reader: None,
            last_dedup_state: None,
        };
        let next = || rx.recv_timeout(Duration::from_secs(5)).ok();

        mgr.register_raw_hid_entry(1, &entry(0x045E, 0x028E), 0);
        assert_eq!(next().as_deref(), Some("xbox"));
        mgr.register_raw_hid_entry(2, &entry(0x054C, 0x0CE6), 10);
        assert_eq!(next().as_deref(), Some("playstation"), "second controller");
        mgr.remove_device(DeviceKey::RawHid(2), 20);
        assert_eq!(next().as_deref(), Some("xbox"), "PlayStation pad unplugged");

        // Registering a known device again and losing the last one stay silent.
        mgr.register_raw_hid_entry(1, &entry(0x045E, 0x028E), 30);
        mgr.remove_device(DeviceKey::RawHid(1), 40);
        mgr.stop();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn xinput_mask_conversion_covers_face_and_shoulders() {
        let mask = xinput_buttons_to_mask(
            XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_RIGHT_THUMB | XINPUT_GAMEPAD_LEFT_SHOULDER,
        );
        assert_ne!(mask & GamepadButton::South.bit(), 0);
        assert_ne!(mask & GamepadButton::R3.bit(), 0);
        assert_ne!(mask & GamepadButton::Lb.bit(), 0);
        assert_eq!(mask & GamepadButton::North.bit(), 0);
    }

    #[test]
    fn sync_raw_hid_readers_stays_closed_when_idle_and_marks_attempted_when_active() {
        let mut map = HashMap::new();
        map.insert(
            1usize,
            RawHidDeviceEntry {
                vid: 0x054C,
                pid: 0x0CE6,
                vid_pid: "054C:0CE6".to_string(),
                glyph: GamepadGlyphStyle::PlayStation,
                is_bluetooth: false,
                device_path: None,
                report_len: 64,
                generic_desc: None,
                reader_open_attempted: false,
                reader: None,
                last_dedup_state: None,
            },
        );
        sync_raw_hid_readers(&mut map, false);
        assert!(!map[&1].reader_open_attempted);
        assert!(map[&1].reader.is_none());

        sync_raw_hid_readers(&mut map, true);
        assert!(map[&1].reader_open_attempted);

        sync_raw_hid_readers(&mut map, false);
        assert!(!map[&1].reader_open_attempted);
    }

    #[test]
    fn raw_hid_neutralize_on_stream_stop_clears_latched_buttons_and_allows_retrigger() {
        let cfg = config_with_bindings(&[("nav_mark", "r3+dpad_up")]);
        let mut core = GamepadEngineCore::new(cfg);
        let mut raw_devices = HashMap::new();
        let handle_key = 77usize;
        raw_devices.insert(
            handle_key,
            RawHidDeviceEntry {
                vid: 0x054C,
                pid: 0x0CE6,
                vid_pid: "054C:0CE6".to_owned(),
                glyph: GamepadGlyphStyle::PlayStation,
                is_bluetooth: false,
                device_path: None,
                report_len: 64,
                generic_desc: None,
                reader_open_attempted: false,
                reader: None,
                last_dedup_state: Some((
                    GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
                    0.0f32.to_bits(),
                    0.0f32.to_bits(),
                    true,
                )),
            },
        );

        let fired = core.update_device(
            DeviceKey::RawHid(handle_key),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1000,
            true,
        );
        assert_eq!(fired, vec!["nav_mark".to_owned()]);
        assert_ne!(core.combined_mask, 0);

        // Simulate Alt+Tab (`fg_active` false -> `raw_hid_stream_active` false).
        sync_raw_hid_readers(&mut raw_devices, false);
        neutralize_raw_hid_devices(&mut core, &raw_devices, 1050);
        assert_eq!(core.combined_mask, 0);
        assert!(raw_devices[&handle_key].last_dedup_state.is_none());

        // Returning to foreground and pressing only DpadUp must NOT fire `r3+dpad_up`.
        let partial = core.update_device(
            DeviceKey::RawHid(handle_key),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1300,
            true,
        );
        assert!(partial.is_empty());

        // Pressing full chord after retrigger guard fires cleanly (latch was cleared).
        let refired = core.update_device(
            DeviceKey::RawHid(handle_key),
            GamepadBackend::RawInputHid,
            "054C:0CE6",
            None,
            "dualsense_usb_01",
            GamepadGlyphStyle::PlayStation,
            GamepadButton::R3.bit() | GamepadButton::DpadUp.bit(),
            0.0,
            0.0,
            1400,
            true,
        );
        assert_eq!(refired, vec!["nav_mark".to_owned()]);
        let snap = core.telemetry_snapshot(1450);
        assert_eq!(snap.connected_controllers[0].protocol, "dualsense_usb_01");
    }

    #[test]
    fn dualsense_bt_78b_r2_pull_never_fires_default_chords_and_real_chords_work() {
        use crate::gamepad_hid::{PID_DUALSENSE, VID_SONY, decode_known_hid_report_with_transport};

        let cfg = GamepadConfig {
            enabled: true,
            bindings: gh_core::gamepad::safe_default_gamepad_bindings(),
            ..GamepadConfig::default()
        };
        let mut core = GamepadEngineCore::new(cfg);

        let mut base = [0u8; 78];
        base[0] = 0x01;
        base[1] = 0x80;
        base[2] = 0x80;
        base[3] = 0x80;
        base[4] = 0x80;
        base[5] = 0x08; // neutral D-pad

        let mut now_ms = 1000u64;
        let mut feed = |rpt: &[u8], dt_ms: u64| -> Vec<String> {
            let st = decode_known_hid_report_with_transport(
                VID_SONY,
                PID_DUALSENSE,
                rpt,
                true,
                0.50,
            )
            .expect("decoded dualsense report");
            now_ms += dt_ms;
            core.update_device(
                DeviceKey::RawHid(42),
                GamepadBackend::RawInputHid,
                "054C:0CE6",
                None,
                st.protocol,
                GamepadGlyphStyle::PlayStation,
                st.button_mask,
                st.lt,
                st.rt,
                now_ms,
                true,
            )
        };

        // Ramp R2 and L2 across 0..=255 -> must NEVER trigger nav_toggle/radar_toggle/sync/switch/etc.
        for v in 0u8..=255 {
            let mut rpt = base;
            rpt[8] = v;
            rpt[9] = v;
            assert!(
                feed(&rpt, 20).is_empty(),
                "trigger ramp value {v:#04x} unexpectedly fired actions"
            );
        }
        assert!(feed(&base, 20).is_empty());

        // Real BT Simple 0x01 chords fire accurately.
        let mut l3_l1 = base;
        l3_l1[6] = 0x41; // L3 | L1
        assert_eq!(feed(&l3_l1, 200), vec!["nav_toggle".to_string()]);
        assert!(feed(&base, 20).is_empty());

        let mut l3_r1 = base;
        l3_r1[6] = 0x42; // L3 | R1
        assert_eq!(feed(&l3_r1, 200), vec!["radar_toggle".to_string()]);
        assert!(feed(&base, 20).is_empty());

        let mut r3_square = base;
        r3_square[5] = 0x18; // Square + neutral D-pad
        r3_square[6] = 0x80; // R3
        assert_eq!(feed(&r3_square, 200), vec!["nav_mark".to_string()]);
        assert!(feed(&base, 20).is_empty());

        // Mid-session switch to BT Extended 0x31 keeps working cleanly.
        let mut bt31 = [0u8; 78];
        bt31[0] = 0x31;
        bt31[1] = 0x80;
        bt31[2] = 0x80;
        bt31[3] = 0x80;
        bt31[4] = 0x80;
        bt31[9] = 0x18; // Square + neutral D-pad
        bt31[10] = 0x80; // R3
        assert_eq!(feed(&bt31, 200), vec!["nav_mark".to_string()]);
    }

    #[test]
    fn xinput_button_mask_roundtrips_all_bits() {
        let all_xinput = [
            GamepadButton::South,
            GamepadButton::East,
            GamepadButton::West,
            GamepadButton::North,
            GamepadButton::DpadUp,
            GamepadButton::DpadDown,
            GamepadButton::DpadLeft,
            GamepadButton::DpadRight,
            GamepadButton::Lb,
            GamepadButton::Rb,
            GamepadButton::View,
            GamepadButton::Menu,
            GamepadButton::L3,
            GamepadButton::R3,
        ];
        let mut full = 0u32;
        for btn in all_xinput {
            let bit = btn.bit();
            full |= bit;
            assert_eq!(xinput_buttons_to_mask(mask_to_xinput_buttons(bit)), bit);
        }
        assert_eq!(xinput_buttons_to_mask(mask_to_xinput_buttons(full)), full);
    }

    #[test]
    fn virtual_dualsense_usb_report_roundtrips_all_buttons_and_analog_triggers() {
        use crate::gamepad_hid::decode_dualsense_report_with_transport;
        use crate::virtual_desktop::{VirtualGamepadKind, VirtualGamepadState};

        let all_buttons = [
            GamepadButton::South,
            GamepadButton::East,
            GamepadButton::West,
            GamepadButton::North,
            GamepadButton::Lb,
            GamepadButton::Rb,
            GamepadButton::L3,
            GamepadButton::R3,
            GamepadButton::View,
            GamepadButton::Menu,
            GamepadButton::Touchpad,
        ];
        for btn in all_buttons {
            let st = VirtualGamepadState {
                kind: VirtualGamepadKind::PlayStation,
                buttons: btn.bit(),
                lt: 0.0,
                rt: 0.0,
                lx: 0.0,
                ly: 0.0,
                rx: 0.0,
                ry: 0.0,
                packet: 1,
            };
            let rpt = encode_virtual_dualsense_usb_report(&st);
            let dec = decode_dualsense_report_with_transport(&rpt, false, 0.5).unwrap();
            assert_eq!(dec.protocol, "dualsense_usb_01");
            assert_eq!(dec.button_mask, btn.bit(), "button {btn:?}");
        }
        let dpad_combos = [
            GamepadButton::DpadUp.bit(),
            GamepadButton::DpadUp.bit() | GamepadButton::DpadRight.bit(),
            GamepadButton::DpadRight.bit(),
            GamepadButton::DpadDown.bit() | GamepadButton::DpadRight.bit(),
            GamepadButton::DpadDown.bit(),
            GamepadButton::DpadDown.bit() | GamepadButton::DpadLeft.bit(),
            GamepadButton::DpadLeft.bit(),
            GamepadButton::DpadUp.bit() | GamepadButton::DpadLeft.bit(),
            0,
        ];
        for mask in dpad_combos {
            let st = VirtualGamepadState {
                kind: VirtualGamepadKind::PlayStation,
                buttons: mask,
                lt: 0.0,
                rt: 0.0,
                lx: 0.0,
                ly: 0.0,
                rx: 0.0,
                ry: 0.0,
                packet: 1,
            };
            let rpt = encode_virtual_dualsense_usb_report(&st);
            let dec = decode_dualsense_report_with_transport(&rpt, false, 0.5).unwrap();
            assert_eq!(dec.button_mask, mask, "dpad mask {mask:#x}");
        }
        let analog = VirtualGamepadState {
            kind: VirtualGamepadKind::PlayStation,
            buttons: 0,
            lt: 0.42,
            rt: 0.85,
            lx: 0.5,
            ly: -0.5,
            rx: 0.0,
            ry: 0.0,
            packet: 2,
        };
        let rpt = encode_virtual_dualsense_usb_report(&analog);
        let dec = decode_dualsense_report_with_transport(&rpt, false, 0.5).unwrap();
        assert!((dec.lt - 0.42).abs() < 0.01);
        assert!((dec.rt - 0.85).abs() < 0.01);
        assert_eq!(dec.button_mask, GamepadButton::Rt.bit());
    }

    #[test]
    fn virtual_switch_pro_report_roundtrips_buttons() {
        use crate::gamepad_hid::decode_switch_pro_report;
        use crate::virtual_desktop::{VirtualGamepadKind, VirtualGamepadState};

        let mask = GamepadButton::R3.bit()
            | GamepadButton::Lb.bit()
            | GamepadButton::South.bit()
            | GamepadButton::DpadUp.bit()
            | GamepadButton::Lt.bit();
        let st = VirtualGamepadState {
            kind: VirtualGamepadKind::Nintendo,
            buttons: mask,
            lt: 0.0,
            rt: 0.0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            packet: 1,
        };
        let rpt = encode_virtual_switch_pro_report(&st);
        let dec = decode_switch_pro_report(&rpt).unwrap();
        assert_eq!(dec.protocol, "switch_pro_30");
        assert_eq!(dec.button_mask, mask);
    }

    #[test]
    fn slow_gamepad_action_does_not_block_subsequent_action() {
        let (slow_started_tx, slow_started_rx) = std::sync::mpsc::channel();
        let (release_slow_tx, release_slow_rx) = std::sync::mpsc::channel();
        let release_slow_rx = Arc::new(Mutex::new(release_slow_rx));
        let (fast_done_tx, fast_done_rx) = std::sync::mpsc::channel();

        let mgr = GamepadManager::new(
            GamepadConfig::default(),
            Arc::new(move |act: &str| match act {
                "slow" => {
                    let _ = slow_started_tx.send(());
                    if let Ok(rx) = release_slow_rx.lock() {
                        let _ = rx.recv_timeout(Duration::from_secs(3));
                    }
                }
                "fast" => {
                    let _ = fast_done_tx.send(());
                }
                _ => {}
            }),
        );
        mgr.running.store(true, Ordering::SeqCst);
        mgr.dispatch_actions(vec!["slow".to_owned(), "fast".to_owned()]);
        slow_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("slow action should start");
        let fast_res = fast_done_rx.recv_timeout(Duration::from_millis(500));
        let _ = release_slow_tx.send(());
        mgr.stop();
        assert!(
            fast_res.is_ok(),
            "fast gamepad action must not wait behind a slow action such as debug snapshot"
        );
    }
}
