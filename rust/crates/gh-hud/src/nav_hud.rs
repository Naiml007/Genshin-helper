//! 2-layer pre-baked `NavHudRenderer`, `SpringAngleSmoother`, `ScalarSmoother`,
//! `CircularAngleSmoother`, Guide Card zoom modes (`cycle` / `compact` / `large`),
//! and `NavMiniHud` Win32 layered host (`src/nav_hud.py`).

use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use crate::layered::{
    CoalesceAction, LayeredHandler, LayeredWindowConfig, LayeredWindowCtx, LayeredWindowHost,
    TIMER_ID_ALT_INTERACT, TIMER_ID_COALESCE_FLUSH, TIMER_ID_HOVER_FADE, UiCoalescer,
    WDA_REFRESH_MS,
};
use crate::toast::build_rounded_rect_path;
use crate::{HudError, HudResult};
use cosmic_text::{Ellipsize, Wrap};
use gh_core::config::clamp_nav_hud_scale;
use gh_core::frame::RectI32;
use gh_core::i18n::{get_language, t_lang};
use gh_core::nav_controller::{NavGuidance, NavState};
use gh_core::ui_layout::compute_ui_layout;
use gh_win32::capture::WindowFinder;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, Delay, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapMut, PixmapPaint, PremultipliedColorU8, Stroke, Transform,
};
use gh_core::WM_APP;

// ---------------------------------------------------------------------------
// Public Constants
// ---------------------------------------------------------------------------

pub const POSITION_NOISE_M: f64 = 1.4;
pub const RADAR_RANGE_M: f64 = 25.0;
pub const COMPACT_DIST_THRESHOLD_M: f64 = 14.0;
/// Longer waypoint notes are sentences, not a move; they stay on the guide card.
const MAX_WAYPOINT_TITLE_CHARS: usize = 28;
pub const LOCK_ON_DEG: f64 = 12.0;
pub const BEHIND_DEG: f64 = 135.0;
pub const BADGE_STEP_DEG: i32 = 4;
pub const BADGE_COUNT: i32 = 90;
pub const MAX_BADGE_CACHE_BYTES: usize = 480 * 1024; // 491_520 bytes (< 0.5 MB)
pub const MAX_CARD_CACHE_ENTRIES: usize = 32;
pub const MAX_CARD_CACHE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_THUMB_CACHE_ENTRIES: usize = 30;
pub const MAX_GUIDE_CACHE_ENTRIES: usize = 6;
pub const MAX_GUIDE_ANIM_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_GUIDE_CACHE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RADAR_CACHE_ENTRIES: usize = 16;
pub const THUMB_SIZE: (u32, u32) = (72, 54);
/// Cached thumbnails are this many times larger than [`THUMB_SIZE`], so an enlarged Spot Card
/// stays sharp.
const THUMB_OVERSAMPLE: u32 = 3;
/// Limits of the total render scale: window scale (`0.85..=1.6`) times the player's own size.
const RENDER_SCALE_MIN: f32 = 0.68;
const RENDER_SCALE_MAX: f32 = 3.2;
const USER_SCALE_WHEEL_STEP: f64 = 0.05;
const USER_SCALE_PERSIST_DEBOUNCE_MS: u32 = 300;
pub const GUIDE_IMAGE_MAX: (u32, u32) = (960, 600);

pub const POSITION_MODES: [&str; 5] = [
    "under_minimap",
    "right_of_minimap",
    "top_center",
    "bottom_center",
    "custom",
];
pub const GUIDE_ZOOM_MODES: [&str; 3] = ["cycle", "compact", "large"];

pub const WM_APP_UPDATE: u32 = WM_APP + 0x11; // 0x8011
pub const WM_APP_HIDE: u32 = WM_APP + 0x12; // 0x8012
pub const WM_APP_CLOSE: u32 = WM_APP + 0x13; // 0x8013
pub const WM_APP_EDIT: u32 = WM_APP + 0x14; // 0x8014
/// A new video picture: painted at once, ahead of the coalesced updates.
pub const WM_APP_VIDEO: u32 = WM_APP + 0x16; // 0x8016

pub const TIMER_RENDER: usize = 101;
pub const TIMER_GUIDE_ANIM: usize = 103;
const TIMER_USER_SCALE_PERSIST: usize = 104;
pub const RENDER_TICK_MS: u32 = 16;
pub const EDIT_TIMEOUT_S: f64 = 120.0;

const _: () = {
    assert!(TIMER_RENDER != TIMER_ID_HOVER_FADE);
    assert!(TIMER_RENDER != TIMER_ID_COALESCE_FLUSH);
    assert!(TIMER_RENDER != TIMER_ID_ALT_INTERACT);
    assert!(TIMER_GUIDE_ANIM != TIMER_ID_HOVER_FADE);
    assert!(TIMER_GUIDE_ANIM != TIMER_ID_COALESCE_FLUSH);
    assert!(TIMER_GUIDE_ANIM != TIMER_ID_ALT_INTERACT);
    assert!(TIMER_USER_SCALE_PERSIST != TIMER_ID_HOVER_FADE);
    assert!(TIMER_USER_SCALE_PERSIST != TIMER_ID_COALESCE_FLUSH);
    assert!(TIMER_USER_SCALE_PERSIST != TIMER_ID_ALT_INTERACT);
};
pub const HOVER_FADE_FULL_ALPHA: u8 = 255;
pub const HOVER_FADE_MIN_ALPHA: u8 = 78;
pub const HOVER_FADE_STEP: u8 = 11;

const MAX_DECODE_DIM: u32 = 8192;
const MAX_DECODE_PIXELS: u64 = 64_000_000;
const MAX_ANIM_FRAME_PIXELS: u64 = 4_000_000;
const MAX_ANIM_DECODE_ALLOC_BYTES: u64 = 48 * 1024 * 1024;
const MAX_ANIM_SEEK_STEPS: usize = 4_096;
const MAX_GUIDE_DIM_CLAMP: u32 = 4096;

fn decode_limits_for_dims(w: u32, h: u32, max_alloc_cap: u64) -> image::Limits {
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(MAX_DECODE_DIM);
    lim.max_image_height = Some(MAX_DECODE_DIM);
    lim.max_alloc = Some(
        u64::from(w)
            .saturating_mul(u64::from(h))
            .saturating_mul(4)
            .saturating_mul(3)
            .clamp(4 * 1024 * 1024, max_alloc_cap),
    );
    lim
}

fn anim_decode_limits(w: u32, h: u32) -> image::Limits {
    decode_limits_for_dims(w, h, MAX_ANIM_DECODE_ALLOC_BYTES)
}
const MIN_ANIM_FRAME_DELAY_MS: u32 = 10;
const DEFAULT_FAST_GIF_DELAY_MS: u32 = 100;
const MAX_ANIM_FRAME_DELAY_MS: u32 = 5_000;

// Teyvat Craft obsidian glass palette (`alpha >= 240` on pill & dial interiors)
const GLASS_BG: [u8; 4] = [26, 30, 40, 242];
const DIAL_BG: [u8; 4] = [20, 24, 34, 246];
const AMBER_RING: [u8; 4] = [232, 168, 56, 242];
const SPOT_BORDER: [u8; 4] = [211, 188, 142, 130];
pub(crate) const LOCKED_TARGET_GOLD: [u8; 4] = [252, 211, 77, 255];
pub(crate) const LOCKED_TARGET_DARK: [u8; 4] = [20, 24, 34, 255];

// ---------------------------------------------------------------------------
// Enums & Palettes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PositionMode {
    #[default]
    UnderMinimap,
    RightOfMinimap,
    TopCenter,
    BottomCenter,
    Custom,
}

impl PositionMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "right_of_minimap" => Self::RightOfMinimap,
            "top_center" => Self::TopCenter,
            "bottom_center" => Self::BottomCenter,
            "custom" => Self::Custom,
            _ => Self::UnderMinimap,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnderMinimap => "under_minimap",
            Self::RightOfMinimap => "right_of_minimap",
            Self::TopCenter => "top_center",
            Self::BottomCenter => "bottom_center",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GuideZoomMode {
    #[default]
    Cycle,
    Compact,
    Large,
}

impl GuideZoomMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "large" => Self::Large,
            _ => Self::Cycle,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cycle => "cycle",
            Self::Compact => "compact",
            Self::Large => "large",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HudPalette {
    #[default]
    Info,
    Success,
    Warning,
    LockOn,
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteColors {
    pub accent: [u8; 4],
    pub border: [u8; 4],
    pub badge_tint: [u8; 4],
    pub tag_bg: [u8; 4],
    pub tag_text: [u8; 4],
    pub title: [u8; 4],
    pub sub: [u8; 4],
}

impl HudPalette {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "success" => Self::Success,
            "warning" => Self::Warning,
            "lock_on" => Self::LockOn,
            "edit" => Self::Edit,
            _ => Self::Info,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::LockOn => "lock_on",
            Self::Edit => "edit",
        }
    }

    pub const fn colors(self) -> PaletteColors {
        match self {
            Self::Info => PaletteColors {
                accent: [211, 188, 142, 255],
                border: [211, 188, 142, 195],
                badge_tint: [211, 188, 142, 34],
                tag_bg: [43, 50, 68, 225],
                tag_text: [223, 196, 140, 255],
                title: [242, 236, 224, 255],
                sub: [184, 175, 158, 255],
            },
            Self::Success => PaletteColors {
                accent: [82, 196, 160, 255],
                border: [211, 188, 142, 200],
                badge_tint: [82, 196, 160, 40],
                tag_bg: [82, 196, 160, 48],
                tag_text: [167, 243, 208, 255],
                title: [242, 236, 224, 255],
                sub: [184, 175, 158, 255],
            },
            Self::Warning => PaletteColors {
                accent: [224, 171, 88, 255],
                border: [224, 171, 88, 210],
                badge_tint: [224, 171, 88, 44],
                tag_bg: [224, 171, 88, 52],
                tag_text: [246, 224, 180, 255],
                title: [242, 236, 224, 255],
                sub: [216, 196, 154, 255],
            },
            Self::LockOn => PaletteColors {
                accent: [45, 212, 191, 255],
                border: [211, 188, 142, 225],
                badge_tint: [45, 212, 191, 48],
                tag_bg: [45, 212, 191, 52],
                tag_text: [165, 243, 252, 255],
                title: [242, 236, 224, 255],
                sub: [184, 175, 158, 255],
            },
            Self::Edit => PaletteColors {
                accent: [223, 196, 140, 255],
                border: [223, 196, 140, 235],
                badge_tint: [211, 188, 142, 54],
                tag_bg: [211, 188, 142, 56],
                tag_text: [245, 231, 196, 255],
                title: [242, 236, 224, 255],
                sub: [211, 188, 142, 255],
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Angle Smoothers & Deadband Math
// ---------------------------------------------------------------------------

/// Name of the map site a pin's guide comes from, for the Guide card's loading / empty / error text.
/// Third-party pins are namespaced (`appsample:<id>`, `kongying:<id>`) and carry their own inline
/// guide; a bare number is an official pin fetched by `PinGuideFetcher` from HoYoLAB, or from
/// Miyoushe while that map is active.
/// The suggestion position to show, only while its pin is still the target.
fn guide_suggestion_for_target(
    raw: Option<&(String, usize, usize)>,
    guidance: &NavGuidance,
) -> Option<(usize, usize)> {
    let (pid, index, total) = raw?;
    let target = guidance.target.as_ref()?;
    (target.id == *pid).then_some((*index, *total))
}

pub fn guide_source_name(pin_id: &str, map_provider: &str, lang: &str) -> &'static str {
    if pin_id.starts_with("appsample:") {
        "AppSample"
    } else if pin_id.starts_with("kongying:") {
        "Kongying"
    } else if map_provider != "miyoushe" {
        "HoYoLAB"
    } else if gh_core::i18n::is_simplified_chinese_tag(lang) {
        "米游社"
    } else {
        "Miyoushe"
    }
}

#[inline]
pub(crate) fn wrap_deg_signed(deg: f64) -> f64 {
    ((deg + 180.0).rem_euclid(360.0)) - 180.0
}

/// Angular uncertainty caused by minimap position jitter at a given distance (`src/nav_hud.py`).
pub fn noise_deadband_deg(distance_m: Option<f64>, noise_m: f64) -> f64 {
    let Some(raw_d) = distance_m.filter(|d| d.is_finite()) else {
        return 2.0;
    };
    if !noise_m.is_finite() {
        return 2.0;
    }
    let d = raw_d.max(1.0);
    noise_m.atan2(d).to_degrees().clamp(1.2, 14.0)
}

/// Wrap-safe circular Exponential Moving Average smoother on `(sin θ, cos θ)`.
#[derive(Debug, Clone)]
pub struct CircularAngleSmoother {
    alpha: f64,
    deadband_deg: f64,
    sin: f64,
    cos: f64,
    value_deg: Option<f64>,
    target_deg: Option<f64>,
}

impl Default for CircularAngleSmoother {
    fn default() -> Self {
        Self::new(0.35, 1.5)
    }
}

impl CircularAngleSmoother {
    pub fn new(alpha: f64, deadband_deg: f64) -> Self {
        let a = if alpha.is_finite() {
            alpha.clamp(0.01, 1.0)
        } else {
            0.35
        };
        let db = if deadband_deg.is_finite() {
            deadband_deg.max(0.0)
        } else {
            1.5
        };
        Self {
            alpha: a,
            deadband_deg: db,
            sin: 0.0,
            cos: 1.0,
            value_deg: None,
            target_deg: None,
        }
    }

    pub const fn value(&self) -> Option<f64> {
        self.value_deg
    }

    pub const fn target(&self) -> Option<f64> {
        self.target_deg
    }

    pub fn reset(&mut self) {
        self.sin = 0.0;
        self.cos = 1.0;
        self.value_deg = None;
        self.target_deg = None;
    }

    pub fn set_target(&mut self, angle_deg: Option<f64>) {
        match angle_deg.filter(|a| a.is_finite()) {
            None => self.target_deg = None,
            Some(a) => self.target_deg = Some(wrap_deg_signed(a)),
        }
    }

    pub fn update(&mut self, angle_deg: Option<f64>) -> Option<f64> {
        self.set_target(angle_deg);
        self.step()
    }

    pub fn step(&mut self) -> Option<f64> {
        let Some(target) = self.target_deg else {
            return self.value_deg;
        };
        let rad = target.to_radians();
        let t_sin = rad.sin();
        let t_cos = rad.cos();

        let Some(cur) = self.value_deg else {
            self.sin = t_sin;
            self.cos = t_cos;
            self.value_deg = Some(target);
            return self.value_deg;
        };

        let diff = wrap_deg_signed(target - cur);
        if diff.abs() < self.deadband_deg {
            return self.value_deg;
        }

        let a = self.alpha;
        let mut ns = (1.0 - a) * self.sin + a * t_sin;
        let mut nc = (1.0 - a) * self.cos + a * t_cos;
        let mag = ns.hypot(nc);
        let dot = self.sin * t_sin + self.cos * t_cos;
        if mag < 1e-6 || diff.abs() > 179.0 || dot < -0.9998 {
            let step_rad = (cur + diff * a).to_radians();
            ns = step_rad.sin();
            nc = step_rad.cos();
        } else {
            ns /= mag;
            nc /= mag;
        }

        self.sin = ns;
        self.cos = nc;
        self.value_deg = Some(self.sin.atan2(self.cos).to_degrees());
        self.value_deg
    }
}

/// Wrap-safe critically-damped spring smoother for the HUD compass needle (`src/nav_hud.py`).
#[derive(Debug, Clone)]
pub struct SpringAngleSmoother {
    pub omega_far: f64,
    pub omega_near: f64,
    omega: f64,
    deadband: f64,
    value: Option<f64>,
    velocity: f64,
    goal: Option<f64>,
    last_ts_s: Option<f64>,
    origin: Instant,
}

impl Default for SpringAngleSmoother {
    fn default() -> Self {
        Self::new(14.0, 4.5)
    }
}

impl SpringAngleSmoother {
    pub const MAX_SPEED_DEG_S: f64 = 420.0;

    pub fn new(omega_far: f64, omega_near: f64) -> Self {
        let far = if omega_far.is_finite() {
            omega_far.max(0.1)
        } else {
            14.0
        };
        let near = if omega_near.is_finite() {
            omega_near.max(0.1)
        } else {
            4.5
        };
        Self {
            omega_far: far,
            omega_near: near,
            omega: far,
            deadband: 2.0,
            value: None,
            velocity: 0.0,
            goal: None,
            last_ts_s: None,
            origin: Instant::now(),
        }
    }

    pub fn value(&self) -> Option<f64> {
        self.value.map(wrap_deg_signed)
    }

    pub const fn goal(&self) -> Option<f64> {
        self.goal
    }

    pub const fn deadband(&self) -> f64 {
        self.deadband
    }

    pub const fn omega(&self) -> f64 {
        self.omega
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.velocity = 0.0;
        self.goal = None;
        self.last_ts_s = None;
    }

    pub fn set_distance(&mut self, distance_m: Option<f64>) {
        self.deadband = noise_deadband_deg(distance_m, POSITION_NOISE_M);
        let Some(d) = distance_m.filter(|v| v.is_finite()) else {
            self.omega = self.omega_far;
            return;
        };
        let k = ((d - 12.0) / 48.0).clamp(0.0, 1.0);
        self.omega = self.omega_near + (self.omega_far - self.omega_near) * k;
    }

    pub fn set_target(&mut self, angle_deg: Option<f64>) {
        const LOCK_ON_DEG: f64 = 12.0;
        const LOCK_ON_HOLD_DEADBAND_DEG: f64 = 3.0;
        let Some(a) = angle_deg.filter(|v| v.is_finite()) else {
            self.goal = None;
            return;
        };
        let target = wrap_deg_signed(a);
        let Some(prev_goal) = self.goal else {
            self.goal = Some(target);
            return;
        };
        let diff = wrap_deg_signed(target - prev_goal);
        let effective_deadband =
            if prev_goal.abs() <= LOCK_ON_DEG && target.abs() <= LOCK_ON_DEG {
                self.deadband.max(LOCK_ON_HOLD_DEADBAND_DEG)
            } else {
                self.deadband
            };
        if diff.abs() >= effective_deadband {
            self.goal = Some(target);
        }
    }

    pub fn step(&mut self) -> Option<f64> {
        let now_s = self.origin.elapsed().as_secs_f64();
        self.step_at(now_s)
    }

    pub fn step_at(&mut self, now_s: f64) -> Option<f64> {
        if !now_s.is_finite() || self.goal.is_none() {
            return self.value();
        }
        let raw_dt = match self.last_ts_s {
            Some(prev) => now_s - prev,
            None => 1.0 / 30.0,
        };
        self.last_ts_s = Some(now_s);
        if raw_dt <= 0.0 && self.value.is_some() {
            return self.value();
        }
        let dt = if raw_dt <= 0.0 {
            1.0 / 30.0
        } else {
            raw_dt.clamp(1e-3, 0.1)
        };
        self.integrate(dt)
    }

    pub fn step_with_dt(&mut self, dt_s: f64) -> Option<f64> {
        if !dt_s.is_finite() || self.goal.is_none() {
            return self.value();
        }
        if self.value.is_none() {
            self.value = self.goal;
            self.velocity = 0.0;
            return self.value();
        }
        if dt_s <= 0.0 {
            return self.value();
        }
        self.integrate(dt_s.clamp(1e-3, 0.1))
    }

    fn integrate(&mut self, dt: f64) -> Option<f64> {
        let goal = self.goal?;
        let Some(cur) = self.value else {
            self.value = Some(goal);
            self.velocity = 0.0;
            return self.value();
        };

        let err = wrap_deg_signed(goal - cur);
        if err.abs() < 0.05 && self.velocity.abs() < 0.5 {
            return self.value();
        }
        let w = self.omega;
        let accel = w * w * err - 2.0 * w * self.velocity;
        self.velocity = (self.velocity + accel * dt).clamp(-Self::MAX_SPEED_DEG_S, Self::MAX_SPEED_DEG_S);
        self.value = Some(cur + self.velocity * dt);
        self.value()
    }

    pub fn is_settled(&self) -> bool {
        match (self.goal, self.value()) {
            (Some(g), Some(v)) => wrap_deg_signed(g - v).abs() < 0.05 && self.velocity.abs() < 0.5,
            _ => true,
        }
    }
}

/// Frame-rate independent exponential smoother for distances (meters).
#[derive(Debug, Clone)]
pub struct ScalarSmoother {
    tau_s: f64,
    value: Option<f64>,
    last_target: Option<f64>,
    last_ts_s: Option<f64>,
    origin: Instant,
}

impl Default for ScalarSmoother {
    fn default() -> Self {
        Self::new(0.35)
    }
}

impl ScalarSmoother {
    pub fn new(tau_s: f64) -> Self {
        let tau = if tau_s.is_finite() {
            tau_s.max(1e-3)
        } else {
            0.35
        };
        Self {
            tau_s: tau,
            value: None,
            last_target: None,
            last_ts_s: None,
            origin: Instant::now(),
        }
    }

    pub const fn value(&self) -> Option<f64> {
        self.value
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.last_target = None;
        self.last_ts_s = None;
    }

    pub fn is_settled(&self) -> bool {
        match (self.last_target, self.value) {
            (Some(t), Some(v)) => (t - v).abs() < 0.05,
            _ => true,
        }
    }

    pub fn update(&mut self, target: Option<f64>) -> Option<f64> {
        let now_s = self.origin.elapsed().as_secs_f64();
        self.update_at(target, now_s)
    }

    pub fn update_at(&mut self, target: Option<f64>, now_s: f64) -> Option<f64> {
        let Some(t) = target.filter(|v| v.is_finite()) else {
            self.last_target = None;
            return self.value;
        };
        if !now_s.is_finite() {
            return self.value;
        }
        self.last_target = Some(t);
        match (self.value, self.last_ts_s) {
            (Some(cur), Some(prev)) if (t - cur).abs() <= 60.0 => {
                let dt = (now_s - prev).clamp(0.0, 0.5);
                let a = 1.0 - (-dt / self.tau_s).exp();
                self.value = Some(cur + (t - cur) * a);
            }
            _ => {
                self.value = Some(t);
            }
        }
        self.last_ts_s = Some(now_s);
        self.value
    }
}

/// Smooth cursor-hover auto-fade controller for the click-through Mini-HUD (distilled from
/// Blish-HUD MIT). Fades toward `faded_alpha` while the cursor hovers over the HUD rect and
/// restores toward `full_alpha` when leaving, staying opaque when suppressed (edit mode or
/// expanded guide card) or disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverFadeController {
    full_alpha: u8,
    faded_alpha: u8,
    step: u8,
    current_alpha: u8,
    enabled: bool,
}

impl Default for HoverFadeController {
    fn default() -> Self {
        Self::new(HOVER_FADE_FULL_ALPHA, HOVER_FADE_MIN_ALPHA, HOVER_FADE_STEP)
    }
}

impl HoverFadeController {
    pub fn new(full_alpha: u8, faded_alpha: u8, step: u8) -> Self {
        let min_a = faded_alpha.min(full_alpha);
        Self {
            full_alpha,
            faded_alpha: min_a,
            step: step.max(1),
            current_alpha: full_alpha,
            enabled: true,
        }
    }

    pub const fn current_alpha(&self) -> u8 {
        self.current_alpha
    }

    pub const fn full_alpha(&self) -> u8 {
        self.full_alpha
    }

    pub const fn faded_alpha(&self) -> u8 {
        self.faded_alpha
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn reset(&mut self) {
        self.current_alpha = self.full_alpha;
    }

    /// Advances alpha one render tick (`RENDER_TICK_MS = 16ms`).
    /// Returns `Some(new_alpha)` iff the alpha value changed.
    pub fn tick(&mut self, hovered: bool, suppressed: bool) -> Option<u8> {
        if suppressed || !self.enabled {
            if self.current_alpha != self.full_alpha {
                self.current_alpha = self.full_alpha;
                return Some(self.current_alpha);
            }
            return None;
        }
        let target = if hovered {
            self.faded_alpha
        } else {
            self.full_alpha
        };
        let next = if self.current_alpha > target {
            self.current_alpha.saturating_sub(self.step).max(target)
        } else if self.current_alpha < target {
            self.current_alpha.saturating_add(self.step).min(target)
        } else {
            return None;
        };
        if next == self.current_alpha {
            return None;
        }
        self.current_alpha = next;
        Some(next)
    }
}

#[inline]
fn point_in_rect(px: i32, py: i32, rect: RectI32) -> bool {
    rect.width > 0
        && rect.height > 0
        && px >= rect.x
        && px < rect.x.saturating_add(rect.width)
        && py >= rect.y
        && py < rect.y.saturating_add(rect.height)
}

// ---------------------------------------------------------------------------
// Geometry & Premultiplied Helpers
// ---------------------------------------------------------------------------

#[inline]
fn rotate_point(x: f32, y: f32, angle_deg_cw: f32) -> (f32, f32) {
    let rad = angle_deg_cw.to_radians();
    let c = rad.cos();
    let s = rad.sin();
    (x * c - y * s, x * s + y * c)
}

#[inline]
fn make_paint(rgba: [u8; 4]) -> Paint<'static> {
    let mut p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    p.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    p
}

fn build_polygon_path(pts: &[(f32, f32)]) -> Option<Path> {
    if pts.len() < 3 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for &(x, y) in &pts[1..] {
        pb.line_to(x, y);
    }
    pb.close();
    pb.finish()
}

fn build_circle_stroke_path(cx: f32, cy: f32, outer_r: f32, stroke_w: f32) -> Option<Path> {
    let r = (outer_r - stroke_w * 0.5).max(0.5);
    PathBuilder::from_circle(cx, cy, r)
}

/// Renders a crisp vector padlock glyph centered at `(cx, cy)` within a square of `size`.
pub(crate) fn draw_padlock_glyph(
    pm: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    color: [u8; 4],
    keyhole_color: [u8; 4],
    mask: Option<&Mask>,
) {
    if !size.is_finite() || size <= 0.0 || !cx.is_finite() || !cy.is_finite() {
        return;
    }
    let r_shackle = size * 0.24;
    let shackle_cy = cy - size * 0.16;
    let body_top = cy - size * 0.04;
    let mut shackle_pb = PathBuilder::new();
    shackle_pb.move_to(cx - r_shackle, body_top + size * 0.05);
    shackle_pb.line_to(cx - r_shackle, shackle_cy);
    shackle_pb.cubic_to(
        cx - r_shackle,
        shackle_cy - r_shackle * 1.33,
        cx + r_shackle,
        shackle_cy - r_shackle * 1.33,
        cx + r_shackle,
        shackle_cy,
    );
    shackle_pb.line_to(cx + r_shackle, body_top + size * 0.05);
    if let Some(shackle_path) = shackle_pb.finish() {
        let st = Stroke {
            width: (size * 0.145).max(1.3),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pm.stroke_path(
            &shackle_path,
            &make_paint(color),
            &st,
            Transform::identity(),
            mask,
        );
    }

    let body_w = size * 0.78;
    let body_h = size * 0.54;
    if let Some(body_path) = build_rounded_rect_path(
        cx - body_w * 0.5,
        body_top,
        body_w,
        body_h,
        (size * 0.14).max(1.2),
    ) {
        pm.fill_path(
            &body_path,
            &make_paint(color),
            FillRule::Winding,
            Transform::identity(),
            mask,
        );
    }

    let kh_cy = body_top + body_h * 0.43;
    let kh_r = (size * 0.095).max(0.95);
    let kh_paint = make_paint(keyhole_color);
    if let Some(dot) = PathBuilder::from_circle(cx, kh_cy, kh_r) {
        pm.fill_path(&dot, &kh_paint, FillRule::Winding, Transform::identity(), mask);
    }
    let mut slot_pb = PathBuilder::new();
    slot_pb.move_to(cx, kh_cy);
    slot_pb.line_to(cx, body_top + body_h * 0.78);
    if let Some(slot_path) = slot_pb.finish() {
        let st = Stroke {
            width: (size * 0.085).max(0.9),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pm.stroke_path(&slot_path, &kh_paint, &st, Transform::identity(), mask);
    }
}

fn rgba_image_to_premultiplied_pixmap_into(img: &RgbaImage, dst_pm: &mut Pixmap) -> bool {
    if img.width() != dst_pm.width() || img.height() != dst_pm.height() {
        return false;
    }
    let src = img.as_raw();
    let dst = dst_pm.pixels_mut();
    for (chunk, px) in src.as_chunks::<4>().0.iter().zip(dst.iter_mut()) {
        let a = chunk[3] as u16;
        let r = ((chunk[0] as u16 * a + 127) / 255) as u8;
        let g = ((chunk[1] as u16 * a + 127) / 255) as u8;
        let b = ((chunk[2] as u16 * a + 127) / 255) as u8;
        if let Some(c) = PremultipliedColorU8::from_rgba(r, g, b, chunk[3]) {
            *px = c;
        }
    }
    true
}

fn rgba_image_to_premultiplied_pixmap(img: &RgbaImage) -> Option<Pixmap> {
    let mut pm = Pixmap::new(img.width(), img.height())?;
    if rgba_image_to_premultiplied_pixmap_into(img, &mut pm) {
        Some(pm)
    } else {
        None
    }
}

fn decode_image_bytes(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
        return None;
    }
    if (w as u64).saturating_mul(h as u64) > MAX_DECODE_PIXELS {
        return None;
    }
    let mut reader2 = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader2.limits(decode_limits_for_dims(w, h, MAX_DECODE_PIXELS * 4));
    let dyn_img = reader2.decode().ok()?;
    Some(dyn_img.to_rgba8())
}

fn normalize_thumbnail_rgba(src: &RgbaImage) -> Option<Pixmap> {
    let (sw, sh) = (src.width(), src.height());
    if sw == 0 || sh == 0 {
        return None;
    }
    let (tw, th) = (THUMB_SIZE.0 * THUMB_OVERSAMPLE, THUMB_SIZE.1 * THUMB_OVERSAMPLE);
    // Aspect-preserving center-crop (ImageOps.fit equivalent)
    let target_ratio = tw as f64 / th as f64;
    let src_ratio = sw as f64 / sh as f64;
    let (cw, ch, cx, cy) = if src_ratio > target_ratio {
        let new_w = ((sh as f64 * target_ratio).round() as u32).clamp(1, sw);
        (new_w, sh, (sw - new_w) / 2, 0)
    } else {
        let new_h = ((sw as f64 / target_ratio).round() as u32).clamp(1, sh);
        (sw, new_h, 0, (sh - new_h) / 2)
    };
    let cropped = image::imageops::crop_imm(src, cx, cy, cw, ch).to_image();
    let fitted = image::imageops::resize(&cropped, tw, th, FilterType::Lanczos3);

    // Mask to rounded rectangle while preserving interior opacity
    let src_pm = rgba_image_to_premultiplied_pixmap(&fitted)?;
    let mut out = Pixmap::new(tw, th)?;
    let path = build_rounded_rect_path(
        0.0,
        0.0,
        tw as f32,
        th as f32,
        6.0 * THUMB_OVERSAMPLE as f32,
    )?;
    let mut mask = tiny_skia::Mask::new(tw, th)?;
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    out.draw_pixmap(
        0,
        0,
        src_pm.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        Some(&mask),
    );
    Some(out)
}

/// Area-averaging resize; the source stays premultiplied, which is what averaging needs.
fn resize_premultiplied(src: &Pixmap, w: u32, h: u32) -> Option<Pixmap> {
    let img = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(src.width(), src.height(), src.data())?;
    let out = image::imageops::resize(&img, w, h, FilterType::Triangle);
    Pixmap::from_vec(out.into_raw(), tiny_skia::IntSize::from_wh(w, h)?)
}

fn contain_guide_rgba(src: &RgbaImage) -> Option<RgbaImage> {
    let (sw, sh) = (src.width(), src.height());
    if sw == 0 || sh == 0 {
        return None;
    }
    let (mw, mh) = GUIDE_IMAGE_MAX;
    let scale = (mw as f64 / sw as f64).min(mh as f64 / sh as f64);
    let nw = ((sw as f64 * scale).round() as u32).clamp(1, mw);
    let nh = ((sh as f64 * scale).round() as u32).clamp(1, mh);
    if nw == sw && nh == sh {
        return Some(src.clone());
    }
    Some(image::imageops::resize(src, nw, nh, FilterType::Lanczos3))
}

fn fit_guide_max_dims(sw: u32, sh: u32) -> (u32, u32) {
    let (mw, mh) = GUIDE_IMAGE_MAX;
    let scale = (mw as f64 / sw.max(1) as f64)
        .min(mh as f64 / sh.max(1) as f64)
        .min(1.0);
    (
        ((sw.max(1) as f64 * scale).round() as u32).clamp(1, mw),
        ((sh.max(1) as f64 * scale).round() as u32).clamp(1, mh),
    )
}

fn write_rgba_to_premultiplied_pixmap(
    src: &RgbaImage,
    dst_w: u32,
    dst_h: u32,
    dst_pm: &mut Pixmap,
) -> bool {
    if src.width() == 0 || src.height() == 0 || dst_w == 0 || dst_h == 0 {
        return false;
    }
    if src.width() == dst_w && src.height() == dst_h {
        rgba_image_to_premultiplied_pixmap_into(src, dst_pm)
    } else {
        let scaled = image::imageops::resize(src, dst_w, dst_h, FilterType::Triangle);
        rgba_image_to_premultiplied_pixmap_into(&scaled, dst_pm)
    }
}

fn normalize_frame_delay_ms(delay: Delay) -> u32 {
    let (numer, denom) = delay.numer_denom_ms();
    let raw_ms = if denom == 0 {
        0
    } else {
        ((u64::from(numer) + u64::from(denom) / 2) / u64::from(denom))
            .min(u64::from(MAX_ANIM_FRAME_DELAY_MS)) as u32
    };
    if raw_ms <= MIN_ANIM_FRAME_DELAY_MS {
        DEFAULT_FAST_GIF_DELAY_MS
    } else {
        raw_ms.min(MAX_ANIM_FRAME_DELAY_MS)
    }
}

#[derive(Clone)]
struct SharedBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnimatedFormat {
    Gif,
    WebP,
}

#[derive(Clone)]
struct AnimatedGuide {
    format: AnimatedFormat,
    width: u32,
    height: u32,
    bytes: Arc<[u8]>,
    first_frame: Arc<Pixmap>,
    first_delay_ms: u32,
}

struct SendFrames(image::Frames<'static>);

// SAFETY: `SendFrames` is only constructed by `AnimatedGuide::open_frames` from
// `GifDecoder<Cursor<SharedBytes>>` and `WebPDecoder<Cursor<SharedBytes>>`.
// `assert_anim_decoders_send` below verifies at compile time that both underlying
// decoders (and `RgbaImage` / `Limits`) implement `Send`, and their frame iterators
// add no `!Send` fields and are accessed exclusively under `&mut self`.
unsafe impl Send for SendFrames {}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<GifDecoder<Cursor<SharedBytes>>>();
    assert_send::<WebPDecoder<Cursor<SharedBytes>>>();
    assert_send::<RgbaImage>();
    assert_send::<image::Limits>();
};

impl AnimatedGuide {
    fn nbytes(&self) -> usize {
        self.bytes
            .len()
            .saturating_add(self.first_frame.data().len())
    }

    fn open_frames(&self) -> Option<SendFrames> {
        if self.bytes.len() > MAX_GUIDE_ANIM_BYTES {
            return None;
        }
        let cur = Cursor::new(SharedBytes(Arc::clone(&self.bytes)));
        match self.format {
            AnimatedFormat::Gif => {
                let mut dec = GifDecoder::new(cur).ok()?;
                let (w, h) = dec.dimensions();
                if !check_anim_dims_and_size(w, h, self.bytes.len()) {
                    return None;
                }
                dec.set_limits(anim_decode_limits(w, h)).ok()?;
                Some(SendFrames(dec.into_frames()))
            }
            AnimatedFormat::WebP => {
                let mut dec = WebPDecoder::new(cur).ok()?;
                let (w, h) = dec.dimensions();
                if !check_anim_dims_and_size(w, h, self.bytes.len()) {
                    return None;
                }
                dec.set_limits(anim_decode_limits(w, h)).ok()?;
                Some(SendFrames(dec.into_frames()))
            }
        }
    }
}

struct StreamingAnimPlayer {
    gen_id: u64,
    anim: Arc<AnimatedGuide>,
    frames_iter: Option<SendFrames>,
    canvas: Pixmap,
    frame_index: usize,
    current_delay_ms: u32,
}

impl StreamingAnimPlayer {
    fn new(gen_id: u64, anim: Arc<AnimatedGuide>) -> Self {
        let canvas = (*anim.first_frame).clone();
        let current_delay_ms = anim.first_delay_ms;
        Self {
            gen_id,
            anim,
            frames_iter: None,
            canvas,
            frame_index: 0,
            current_delay_ms,
        }
    }

    fn reset_to_first(&mut self) -> (usize, u32) {
        self.frames_iter = None;
        if self.canvas.data().len() == self.anim.first_frame.data().len() {
            self.canvas
                .data_mut()
                .copy_from_slice(self.anim.first_frame.data());
        } else {
            self.canvas = (*self.anim.first_frame).clone();
        }
        self.frame_index = 0;
        self.current_delay_ms = self.anim.first_delay_ms;
        (0, self.current_delay_ms)
    }

    fn step_next(&mut self) -> (usize, u32) {
        if self.frames_iter.is_none() {
            let Some(mut iter) = self.anim.open_frames() else {
                return self.reset_to_first();
            };
            // Frame 0 is already displayed in `canvas`; skip it so next() yields frame 1.
            if iter.0.next().is_none() {
                return self.reset_to_first();
            }
            self.frames_iter = Some(iter);
        }

        let next_res = self.frames_iter.as_mut().and_then(|it| it.0.next());
        match next_res {
            Some(Ok(frame)) => {
                let delay_ms = normalize_frame_delay_ms(frame.delay());
                let (cw, ch) = (self.canvas.width(), self.canvas.height());
                if write_rgba_to_premultiplied_pixmap(frame.buffer(), cw, ch, &mut self.canvas) {
                    self.frame_index += 1;
                    self.current_delay_ms = delay_ms;
                    (self.frame_index, self.current_delay_ms)
                } else {
                    self.reset_to_first()
                }
            }
            None | Some(Err(_)) => self.reset_to_first(),
        }
    }

    fn seek_to(&mut self, target_index: usize) {
        let target_index = target_index.min(MAX_ANIM_SEEK_STEPS);
        if target_index == self.frame_index {
            return;
        }
        if target_index < self.frame_index {
            self.reset_to_first();
        }
        let mut steps = 0usize;
        while self.frame_index < target_index && steps < MAX_ANIM_SEEK_STEPS {
            steps += 1;
            let (idx, _) = self.step_next();
            if idx == 0 {
                break;
            }
        }
    }
}

#[derive(Clone)]
enum GuideMedia {
    Static(Arc<RgbaImage>),
    Animated(Arc<AnimatedGuide>),
}

impl GuideMedia {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Static(img) => (img.width(), img.height()),
            Self::Animated(anim) => (anim.width, anim.height),
        }
    }

    fn nbytes(&self) -> usize {
        match self {
            Self::Static(img) => img.as_raw().len(),
            Self::Animated(anim) => anim.nbytes(),
        }
    }

    fn is_animated(&self) -> bool {
        matches!(self, Self::Animated(_))
    }

    fn as_static(&self) -> Option<&RgbaImage> {
        match self {
            Self::Static(img) => Some(img.as_ref()),
            Self::Animated(_) => None,
        }
    }

    fn as_animated(&self) -> Option<&Arc<AnimatedGuide>> {
        match self {
            Self::Static(_) => None,
            Self::Animated(anim) => Some(anim),
        }
    }
}

struct DecodedGuideBundle {
    media: GuideMedia,
    thumb: Pixmap,
    bytes_hash: Option<u64>,
}

fn check_decode_dims(w: u32, h: u32) -> bool {
    w > 0
        && h > 0
        && w <= MAX_DECODE_DIM
        && h <= MAX_DECODE_DIM
        && (w as u64).saturating_mul(h as u64) <= MAX_DECODE_PIXELS
}

fn check_anim_dims_and_size(w: u32, h: u32, byte_len: usize) -> bool {
    check_decode_dims(w, h)
        && byte_len <= MAX_GUIDE_ANIM_BYTES
        && (w as u64).saturating_mul(h as u64) <= MAX_ANIM_FRAME_PIXELS
}

fn decode_static_guide_bundle(bytes: &[u8], bhash: Option<u64>) -> Option<DecodedGuideBundle> {
    let src = decode_image_bytes(bytes)?;
    let large = contain_guide_rgba(&src)?;
    let thumb = normalize_thumbnail_rgba(&src)?;
    Some(DecodedGuideBundle {
        media: GuideMedia::Static(Arc::new(large)),
        thumb,
        bytes_hash: bhash,
    })
}

fn build_animated_bundle_from_frames(
    raw_bytes: &[u8],
    shared: Arc<[u8]>,
    format: AnimatedFormat,
    bhash: Option<u64>,
    mut frames: image::Frames<'static>,
) -> Option<DecodedGuideBundle> {
    let f0 = frames.next()?.ok()?;
    // Probe only 1 more frame: single-frame files use the static pipeline.
    let Some(Ok(_f1)) = frames.next() else {
        drop(frames);
        drop(shared);
        return decode_static_guide_bundle(raw_bytes, bhash);
    };
    drop(frames);

    let thumb = normalize_thumbnail_rgba(f0.buffer())?;
    let first_delay_ms = normalize_frame_delay_ms(f0.delay());
    let (cw, ch) = fit_guide_max_dims(f0.buffer().width(), f0.buffer().height());
    let mut first_pm = Pixmap::new(cw, ch)?;
    if !write_rgba_to_premultiplied_pixmap(f0.buffer(), cw, ch, &mut first_pm) {
        return None;
    }
    let anim = AnimatedGuide {
        format,
        width: cw,
        height: ch,
        bytes: shared,
        first_frame: Arc::new(first_pm),
        first_delay_ms,
    };
    Some(DecodedGuideBundle {
        media: GuideMedia::Animated(Arc::new(anim)),
        thumb,
        bytes_hash: bhash,
    })
}

fn decode_guide_bundle(bytes: &[u8]) -> Option<DecodedGuideBundle> {
    if bytes.is_empty() {
        return None;
    }
    let bhash = Some(hash_bytes(bytes));
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let fmt = reader.format();

    match fmt {
        Some(ImageFormat::Gif) => {
            if bytes.len() > MAX_GUIDE_ANIM_BYTES {
                return None;
            }
            let probe = GifDecoder::new(Cursor::new(bytes)).ok()?;
            let (w, h) = probe.dimensions();
            if !check_anim_dims_and_size(w, h, bytes.len()) {
                return None;
            }
            drop(probe);
            let shared: Arc<[u8]> = Arc::from(bytes);
            let mut decoder =
                GifDecoder::new(Cursor::new(SharedBytes(Arc::clone(&shared)))).ok()?;
            decoder.set_limits(anim_decode_limits(w, h)).ok()?;
            build_animated_bundle_from_frames(
                bytes,
                shared,
                AnimatedFormat::Gif,
                bhash,
                decoder.into_frames(),
            )
        }
        Some(ImageFormat::WebP) => {
            if bytes.len() > MAX_GUIDE_ANIM_BYTES {
                return None;
            }
            let probe = WebPDecoder::new(Cursor::new(bytes)).ok()?;
            let (w, h) = probe.dimensions();
            if !probe.has_animation() {
                drop(probe);
                return decode_static_guide_bundle(bytes, bhash);
            }
            if !check_anim_dims_and_size(w, h, bytes.len()) {
                return None;
            }
            drop(probe);
            let shared: Arc<[u8]> = Arc::from(bytes);
            let mut decoder =
                WebPDecoder::new(Cursor::new(SharedBytes(Arc::clone(&shared)))).ok()?;
            decoder.set_limits(anim_decode_limits(w, h)).ok()?;
            build_animated_bundle_from_frames(
                bytes,
                shared,
                AnimatedFormat::WebP,
                bhash,
                decoder.into_frames(),
            )
        }
        _ => decode_static_guide_bundle(bytes, bhash),
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// Caches (LRU + Byte-Bounded Badge Cache)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BadgeKey {
    palette: HudPalette,
    bucket: i32,
    directional: bool,
    lock_on: bool,
    behind: bool,
    badge_px: u32,
}

struct BadgeEntry {
    pixmap: Arc<Pixmap>,
    nbytes: usize,
    seq: u64,
}

struct ByteBoundedBadgeLru {
    max_bytes: usize,
    total_bytes: usize,
    seq: u64,
    evictions: u64,
    map: HashMap<BadgeKey, BadgeEntry>,
}

impl ByteBoundedBadgeLru {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            seq: 0,
            evictions: 0,
            map: HashMap::new(),
        }
    }

    fn get(&mut self, key: &BadgeKey) -> Option<Arc<Pixmap>> {
        let entry = self.map.get_mut(key)?;
        self.seq += 1;
        entry.seq = self.seq;
        Some(Arc::clone(&entry.pixmap))
    }

    fn insert(&mut self, key: BadgeKey, pixmap: Pixmap) -> Arc<Pixmap> {
        let arc = Arc::new(pixmap);
        let nbytes = arc.data().len();

        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.nbytes);
        }

        // Oversized single-entry guard: never allow cache bytes to exceed max_bytes.
        if nbytes > self.max_bytes {
            let cleared = self.map.len() as u64;
            self.map.clear();
            self.total_bytes = 0;
            self.evictions += cleared;
            return arc;
        }

        while self.total_bytes + nbytes > self.max_bytes {
            if !self.evict_one() {
                break;
            }
        }

        self.seq += 1;
        let seq = self.seq;
        self.total_bytes += nbytes;
        self.map.insert(
            key,
            BadgeEntry {
                pixmap: Arc::clone(&arc),
                nbytes,
                seq,
            },
        );
        debug_assert!(self.total_bytes <= self.max_bytes);
        arc
    }

    fn evict_one(&mut self) -> bool {
        let Some(victim_key) = self
            .map
            .iter()
            .min_by_key(|(_, entry)| entry.seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        if let Some(removed) = self.map.remove(&victim_key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.nbytes);
            self.evictions += 1;
            return true;
        }
        false
    }

    fn clear(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn bytes(&self) -> usize {
        self.total_bytes
    }

    fn evictions(&self) -> u64 {
        self.evictions
    }
}

struct LruMap<K, V> {
    cap: usize,
    seq: u64,
    map: HashMap<K, (V, u64)>,
}

impl<K: Eq + Hash + Clone, V> LruMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            seq: 0,
            map: HashMap::new(),
        }
    }

    fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        let (v, s) = self.map.get_mut(key)?;
        self.seq += 1;
        *s = self.seq;
        Some(&*v)
    }

    fn peek<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.map.get(key).map(|(v, _)| v)
    }

    fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.map.remove(key).map(|(v, _)| v)
    }

    fn insert(&mut self, key: K, val: V) {
        self.map.remove(&key);
        while self.map.len() >= self.cap {
            if !self.evict_one() {
                break;
            }
        }
        self.seq += 1;
        let seq = self.seq;
        self.map.insert(key, (val, seq));
    }

    fn evict_oldest_kv(&mut self) -> Option<(K, V)> {
        let victim = self
            .map
            .iter()
            .min_by_key(|(_, (_, s))| *s)
            .map(|(k, _)| k.clone())?;
        self.map.remove(&victim).map(|(v, _)| (victim, v))
    }

    fn evict_one(&mut self) -> bool {
        self.evict_oldest_kv().is_some()
    }

    fn clear(&mut self) {
        self.map.clear();
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RadarKey {
    Base(HudPalette, u32),
    Dot(HudPalette, u32),
}

struct CachedThumb {
    pixmap: Arc<Pixmap>,
    gen_id: u64,
    bytes_hash: Option<u64>,
}

struct CachedGuide {
    media: GuideMedia,
    gen_id: u64,
    bytes_hash: Option<u64>,
    nbytes: usize,
}

/// Shared thread-safe image cache so `put_thumbnail`/`put_guide_image` can decode on
/// background threads without blocking `HudFonts` on the UI thread.
pub struct NavHudImageCache {
    thumbs: LruMap<String, CachedThumb>,
    guides: LruMap<String, CachedGuide>,
    guide_total_bytes: usize,
    next_gen_id: u64,
}

impl Default for NavHudImageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl NavHudImageCache {
    pub fn new() -> Self {
        Self {
            thumbs: LruMap::new(MAX_THUMB_CACHE_ENTRIES),
            guides: LruMap::new(MAX_GUIDE_CACHE_ENTRIES),
            guide_total_bytes: 0,
            next_gen_id: 1,
        }
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.guides.clear();
        self.guide_total_bytes = 0;
    }

    pub fn thumb_count(&self) -> usize {
        self.thumbs.len()
    }

    pub fn guide_count(&self) -> usize {
        self.guides.len()
    }

    pub fn guide_bytes(&self) -> usize {
        self.guide_total_bytes
    }

    fn alloc_gen_id(&mut self) -> u64 {
        let id = self.next_gen_id;
        self.next_gen_id += 1;
        id
    }

    fn has_thumb_hash(&mut self, key: &str, bytes_hash: u64) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        self.thumbs
            .get(clean)
            .is_some_and(|e| e.bytes_hash == Some(bytes_hash))
    }

    fn has_guide_hash(&mut self, key: &str, bytes_hash: u64) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        let guide_hit = self
            .guides
            .get(clean)
            .is_some_and(|e| e.bytes_hash == Some(bytes_hash));
        guide_hit && self.thumbs.get(clean).is_some()
    }

    fn put_decoded_thumbnail(
        &mut self,
        key: &str,
        pixmap: Pixmap,
        bytes_hash: Option<u64>,
    ) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        let gen_id = self.alloc_gen_id();
        self.thumbs.insert(
            clean.to_owned(),
            CachedThumb {
                pixmap: Arc::new(pixmap),
                gen_id,
                bytes_hash,
            },
        );
        true
    }

    pub fn put_thumbnail_bytes(&mut self, key: &str, bytes: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        let bhash = hash_bytes(bytes);
        if self.has_thumb_hash(clean, bhash) {
            return true;
        }
        let Some(src) = decode_image_bytes(bytes) else {
            return false;
        };
        self.put_thumbnail_image_inner(clean, &src, Some(bhash))
    }

    pub fn put_thumbnail_rgba(&mut self, key: &str, w: u32, h: u32, straight_rgba: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() || w == 0 || h == 0 {
            return false;
        }
        let Some(expected) = (w as usize).checked_mul(h as usize).and_then(|p| p.checked_mul(4))
        else {
            return false;
        };
        if straight_rgba.len() != expected {
            return false;
        }
        let Some(src) = RgbaImage::from_raw(w, h, straight_rgba.to_vec()) else {
            return false;
        };
        self.put_thumbnail_image_inner(clean, &src, None)
    }

    fn put_thumbnail_image_inner(
        &mut self,
        clean_key: &str,
        src: &RgbaImage,
        bytes_hash: Option<u64>,
    ) -> bool {
        let Some(pm) = normalize_thumbnail_rgba(src) else {
            return false;
        };
        self.put_decoded_thumbnail(clean_key, pm, bytes_hash)
    }

    fn insert_guide_media(
        &mut self,
        clean_key: &str,
        media: GuideMedia,
        bytes_hash: Option<u64>,
    ) -> u64 {
        if let Some(old) = self.guides.remove(clean_key) {
            self.guide_total_bytes = self.guide_total_bytes.saturating_sub(old.nbytes);
        }
        let nbytes = media.nbytes();
        while (self.guides.len() >= MAX_GUIDE_CACHE_ENTRIES
            || self.guide_total_bytes.saturating_add(nbytes) > MAX_GUIDE_CACHE_BYTES)
            && !self.guides.is_empty()
        {
            if let Some((_, evicted)) = self.guides.evict_oldest_kv() {
                self.guide_total_bytes = self.guide_total_bytes.saturating_sub(evicted.nbytes);
            } else {
                break;
            }
        }
        let gen_id = self.alloc_gen_id();
        self.guide_total_bytes = self.guide_total_bytes.saturating_add(nbytes);
        self.guides.insert(
            clean_key.to_owned(),
            CachedGuide {
                media,
                gen_id,
                bytes_hash,
                nbytes,
            },
        );
        gen_id
    }

    fn insert_guide_bundle(&mut self, key: &str, bundle: DecodedGuideBundle) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        let bhash = bundle.bytes_hash;
        self.insert_guide_media(clean, bundle.media, bhash);
        self.put_decoded_thumbnail(clean, bundle.thumb, bhash)
    }

    pub fn put_guide_bytes(&mut self, key: &str, bytes: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() {
            return false;
        }
        let bhash = hash_bytes(bytes);
        if self.has_guide_hash(clean, bhash) {
            return true;
        }
        let Some(bundle) = decode_guide_bundle(bytes) else {
            return false;
        };
        self.insert_guide_bundle(clean, bundle)
    }

    pub fn put_guide_rgba(&mut self, key: &str, w: u32, h: u32, straight_rgba: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() || w == 0 || h == 0 {
            return false;
        }
        let Some(expected) = (w as usize).checked_mul(h as usize).and_then(|p| p.checked_mul(4))
        else {
            return false;
        };
        if straight_rgba.len() != expected {
            return false;
        }
        let Some(src) = RgbaImage::from_raw(w, h, straight_rgba.to_vec()) else {
            return false;
        };
        self.put_guide_image_inner(clean, &src, None)
    }

    fn put_guide_image_inner(
        &mut self,
        clean_key: &str,
        src: &RgbaImage,
        bytes_hash: Option<u64>,
    ) -> bool {
        let Some(large) = contain_guide_rgba(src) else {
            return false;
        };
        self.insert_guide_media(clean_key, GuideMedia::Static(Arc::new(large)), bytes_hash);
        let _ = self.put_thumbnail_image_inner(clean_key, src, bytes_hash);
        true
    }

    fn get_thumb(&mut self, key: &str) -> Option<(Arc<Pixmap>, u64)> {
        let clean = key.trim();
        if clean.is_empty() {
            return None;
        }
        self.thumbs
            .get(clean)
            .map(|e| (Arc::clone(&e.pixmap), e.gen_id))
    }

    fn get_guide(&mut self, key: &str) -> Option<(GuideMedia, u64)> {
        let clean = key.trim();
        if clean.is_empty() {
            return None;
        }
        self.guides.get(clean).map(|e| (e.media.clone(), e.gen_id))
    }

    fn get_guide_anim(&self, key: &str) -> Option<(u64, Arc<AnimatedGuide>)> {
        let clean = key.trim();
        if clean.is_empty() {
            return None;
        }
        self.guides
            .peek(clean)
            .and_then(|e| e.media.as_animated().map(|anim| (e.gen_id, Arc::clone(anim))))
    }
}

// ---------------------------------------------------------------------------
// Renderer Types & Telemetry
// ---------------------------------------------------------------------------

pub type LabelResolver = Arc<dyn Fn(i32, Option<i32>, &str) -> Option<String> + Send + Sync>;

#[derive(Debug, Clone)]
pub struct NavRenderOptions<'a> {
    pub delta_deg: Option<f64>,
    pub lang: Option<&'a str>,
    pub scale: f32,
    pub hotkey_label: &'a str,
    pub hold_progress: f32,
    pub spot_image: Option<&'a [u8]>,
    pub distance_m: Option<f64>,
    pub guide_hotkey_label: &'a str,
    pub guide_open: bool,
    pub guide_zoomed: bool,
    pub guide_zoom_mode: GuideZoomMode,
    pub max_guide_w: Option<u32>,
    pub max_guide_h: Option<u32>,
    pub guide_status: &'a str,
    pub guide_frame_index: usize,
    /// `(index, total)` of the community guide suggestion shown for the target, if any.
    pub guide_suggestion: Option<(usize, usize)>,
    /// Display name of the "next guide suggestion" hotkey.
    pub guide_next_hotkey_label: &'a str,
    /// Active map provider id; decides which official map a bare numeric pin id is named after.
    pub map_provider: &'a str,
    pub flash_text: &'a str,
    pub flash_kind: HudPalette,
    pub edit_mode: bool,
    pub edit_hint: &'a str,
    /// Optional compact Video Follow-Play status & Alt+click control strip rendered below the card.
    pub video_follow: Option<&'a VideoFollowHudState>,
}

impl Default for NavRenderOptions<'_> {
    fn default() -> Self {
        Self {
            delta_deg: None,
            lang: None,
            scale: 1.0,
            hotkey_label: "Alt+F",
            hold_progress: 0.0,
            spot_image: None,
            distance_m: None,
            guide_hotkey_label: "",
            guide_open: false,
            guide_zoomed: false,
            guide_zoom_mode: GuideZoomMode::Cycle,
            max_guide_w: None,
            max_guide_h: None,
            guide_status: "",
            guide_frame_index: 0,
            guide_suggestion: None,
            guide_next_hotkey_label: "",
            map_provider: "",
            flash_text: "",
            flash_kind: HudPalette::Info,
            edit_mode: false,
            edit_hint: "",
            video_follow: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HudRenderMeta {
    pub expanded: bool,
    pub has_spot_card: bool,
    pub guide_open: bool,
    pub guide_zoomed: bool,
    pub video_seek_track: Option<GuideSeekTrack>,
    pub guide_animated: bool,
    pub guide_frame_index: usize,
    pub card_cache_hit: bool,
    pub badge_cache_hit: bool,
    pub badge_rect: [i32; 4],
    pub palette: HudPalette,
    pub lock_on: bool,
    pub behind: bool,
    pub radar: bool,
    pub radar_xy: Option<[i32; 2]>,
    pub angle_bucket: i32,
    pub lang: String,
    pub floor_tag: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HudRenderStats {
    pub badge_cache_bytes: usize,
    pub badge_cache_count: usize,
    pub max_badge_cache_bytes: usize,
    pub card_cache_count: usize,
    pub thumb_cache_count: usize,
    pub guide_cache_count: usize,
    pub radar_cache_count: usize,
    pub radar_cache_bytes: usize,
    pub card_builds: u64,
    pub badge_builds: u64,
    pub badge_evictions: u64,
    pub text_shape_calls: u64,
    pub last_frame_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CardKey {
    title_text: String,
    dist_int: Option<i32>,
    floor_tag: String,
    state: u8,
    expanded: bool,
    lang: String,
    scale_q: i32,
    subtitle_text: String,
    hold_q: u8,
    show_spot: bool,
    thumb_token: Option<(bool, u64)>,
    spot_desc: String,
    palette: HudPalette,
    target_locked: bool,
    show_guide: bool,
    guide_loading: bool,
    reserve_video_box: bool,
    guide_placeholder: String,
    guide_footer: String,
    eff_guide_zoomed: bool,
    max_guide_w: Option<u32>,
    max_guide_h: Option<u32>,
}

/// Interactive button actions exposed on the Alt-held Guide Video bar inside the Mini-HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideVideoControlAction {
    PlayPause,
    /// Seek bar position; `done` once the user has let go of the thumb.
    SeekTo { ms: u32, done: bool },
    /// Quick relative jump (e.g. `-5` or `+5` seconds), clamped to the pin's segment.
    SeekDelta { delta_secs: i32 },
    /// Cycles playback speed `1x -> 1.5x -> 2x -> 0.75x -> 1x`.
    CyclePlaybackRate,
    RestartTimestamp,
    ToggleMute,
    SwitchToImage,
    SwitchToVideo,
    OpenExternal,
    /// Hands-free Video Follow-Play controls on the Mini-HUD Follow-Play strip.
    FollowPlayTogglePause,
    FollowPlaySeekDelta { delta_secs: i32 },
}

/// Compact Video Follow-Play status strip rendered below the Mini-HUD while Follow-Play is active.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VideoFollowHudState {
    pub active: bool,
    pub paused: bool,
    pub cooldown_s: u8,
    pub distance_m: Option<f64>,
    pub is_underground: bool,
    pub tp_hint: String,
}

impl VideoFollowHudState {
    fn sig(&self) -> (bool, bool, u8, Option<i32>, bool, String) {
        (
            self.active,
            self.paused,
            self.cooldown_s,
            self.distance_m.map(|d| d.round() as i32),
            self.is_underground,
            self.tp_hint.clone(),
        )
    }
}

pub type GuideVideoActionCallback = Arc<dyn Fn(GuideVideoControlAction) + Send + Sync>;

/// Position the user asked for. Pictures from before the jump must not pull the thumb back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekHold {
    pub target_s: f64,
    /// `None` while the thumb is being dragged.
    pub until: Option<Instant>,
}

/// While pictures arrive, they set the pace: navigation updates wait this long for the next one
/// and are painted together with it, so they never hold a picture back.
const VIDEO_PACE: Duration = Duration::from_millis(60);
/// When the last pictures (~5 s) reached the app and the screen, for the `Alt+F12` report: it
/// tells a slow video from a slow HUD.
#[derive(Debug, Default)]
struct VideoPacing {
    arrived: VecDeque<Instant>,
    painted: VecDeque<Instant>,
}

impl VideoPacing {
    fn push(times: &mut VecDeque<Instant>) {
        if times.len() >= 150 {
            times.pop_front();
        }
        times.push_back(Instant::now());
    }

    /// `[median, p95, max]` milliseconds between two pictures.
    fn gaps_ms(times: &VecDeque<Instant>) -> Option<[u64; 3]> {
        let mut gaps: Vec<u64> = times
            .iter()
            .zip(times.iter().skip(1))
            .map(|(a, b)| b.saturating_duration_since(*a).as_millis() as u64)
            .collect();
        gaps.sort_unstable();
        let last = gaps.len().checked_sub(1)?;
        Some([gaps[last / 2], gaps[last * 95 / 100], gaps[last]])
    }
}

/// How long the thumb waits at the requested position for the browser to get there.
const SEEK_HOLD: Duration = Duration::from_millis(2500);
/// Positions sent to the browser while the thumb is dragged: at most one per interval.
const SCRUB_SEND_GAP: Duration = Duration::from_millis(120);

/// The seek bar as drawn: `x0..x0 + width` maps to the pin's part of the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuideSeekTrack {
    pub hit: RectI32,
    pub x0: i32,
    pub width: i32,
    /// Video time at the left end.
    pub from_ms: u32,
    pub duration_ms: u32,
}

impl GuideSeekTrack {
    /// Video position under window-local `x`. It stops just before the end, where players would
    /// close the video or start the next one.
    pub fn ms_at(&self, x: i32) -> u32 {
        let frac = (f64::from(x - self.x0) / f64::from(self.width)).clamp(0.0, 1.0);
        let ms = (frac * f64::from(self.duration_ms)).round() as u32;
        self.from_ms + ms.min(self.duration_ms.saturating_sub(500))
    }
}

/// Forwards drag positions in order: the newest one per `gap`, and the final one at once.
fn run_scrub_worker(
    rx: &mpsc::Receiver<(u32, bool)>,
    gap: Duration,
    mut send: impl FnMut(u32, bool),
) {
    let mut next = rx.recv().ok();
    while let Some((ms, done)) = next {
        send(ms, done);
        if done {
            return;
        }
        let gap_end = Instant::now() + gap;
        next = rx.recv().ok();
        while let Some((_, false)) = next
            && let Some(left) = gap_end.checked_duration_since(Instant::now())
            && let Ok(newer) = rx.recv_timeout(left)
        {
            next = Some(newer);
        }
    }
}

/// Runtime state and latest decoded frame for the opt-in in-game Pin Video Guide (`Alt+H`).
#[derive(Debug, Clone, Default)]
pub struct GuideVideoHudState {
    pub active: bool,
    pub available_on_pin: bool,
    pub session_id: u64,
    pub provider_label: String,
    pub loading: bool,
    pub ad_playing: bool,
    pub paused: bool,
    pub muted: bool,
    /// Playback speed scaled by 100 (`75`, `100`, `150`, `200`). `0` is treated as `100` (`1×`).
    pub playback_rate_x100: u16,
    pub current_time_s: f64,
    pub duration_s: f64,
    pub frame: Option<Arc<Pixmap>>,
    pub frame_seq: u64,
    /// Brief optimistic guard after clicking Pause/Mute so older in-flight frames do not
    /// flicker the button icon backward before the browser processes the command.
    pub control_override_until: Option<Instant>,
    pub seek_hold: Option<SeekHold>,
    /// The pin's part of a longer video, in seconds.
    pub segment_s: Option<(f64, f64)>,
}

impl GuideVideoHudState {
    /// Moves the thumb to `target_s` at once and keeps it there until the browser arrives.
    pub fn jump_to(&mut self, target_s: f64) {
        self.current_time_s = target_s;
        self.seek_hold = Some(SeekHold {
            target_s,
            until: Some(Instant::now() + SEEK_HOLD),
        });
    }

    /// Video time the seek bar covers: the pin's part, else the whole video. `None` until the
    /// length is known.
    fn bar_range_s(&self) -> Option<(f64, f64)> {
        if !self.duration_s.is_finite() || self.duration_s <= 0.1 {
            return None;
        }
        Some(match self.segment_s {
            Some((from, to)) if from < self.duration_s => (from, to.min(self.duration_s)),
            _ => (0.0, self.duration_s),
        })
    }

    fn take_browser_time(&mut self, t: f64, now: Instant) {
        if let Some(hold) = self.seek_hold {
            let arrived = hold.until.is_some() && (-0.75..=2.5).contains(&(t - hold.target_s));
            if !arrived && hold.until.is_none_or(|until| now < until) {
                return;
            }
            self.seek_hold = None;
        }
        self.current_time_s = t;
    }

    /// Effective playback speed scaled by 100 (treats uninitialized `0` as `100`).
    pub fn effective_rate_x100(&self) -> u16 {
        if self.playback_rate_x100 == 0 {
            100
        } else {
            self.playback_rate_x100.clamp(50, 250)
        }
    }

    /// Computes a clamped relative seek target in seconds without escaping the pin's own segment.
    pub fn clamped_seek_delta_target_s(&self, delta_secs: i32) -> f64 {
        let raw = (self.current_time_s + f64::from(delta_secs)).max(0.0);
        if let Some((from_s, to_s)) = self.bar_range_s() {
            let max_s = (to_s - 0.5).max(from_s);
            raw.clamp(from_s, max_s)
        } else if let Some((from_s, to_s)) = self.segment_s {
            if to_s.is_finite() && to_s > from_s {
                raw.clamp(from_s, (to_s - 0.5).max(from_s))
            } else {
                raw.max(from_s)
            }
        } else {
            raw
        }
    }

    fn sig(&self) -> (bool, bool, u64, u64, bool, bool, bool, bool, u16, i32, i32) {
        (
            self.active,
            self.available_on_pin,
            self.session_id,
            self.frame_seq,
            self.loading,
            self.ad_playing,
            self.paused,
            self.muted,
            self.effective_rate_x100(),
            self.current_time_s.floor() as i32,
            self.duration_s.floor() as i32,
        )
    }
}

/// Cycles guide video playback speed (`1× -> 1.5× -> 2× -> 0.75× -> 1×`).
pub const fn next_guide_video_rate_x100(cur: u16) -> u16 {
    match cur {
        0 | 100 => 150,
        150 => 200,
        200 => 75,
        _ => 100,
    }
}

/// Compact badge label for the guide video speed button.
pub const fn format_guide_video_rate_badge(rate_x100: u16) -> &'static str {
    match rate_x100 {
        75 => "0.75×",
        150 => "1.5×",
        200 => "2×",
        _ => "1×",
    }
}

fn format_mm_ss(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins:02}:{rem:02}")
}

fn premultiply_straight_rgba_to_pixmap(
    width: u32,
    height: u32,
    straight_rgba: &[u8],
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if straight_rgba.len() != expected {
        return None;
    }
    let mut pm = Pixmap::new(width, height)?;
    let dst = pm.data_mut();
    for (src, out) in straight_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = u16::from(src[3]);
        if a == 255 {
            out.copy_from_slice(src);
        } else {
            out[0] = ((u16::from(src[0]) * a + 127) / 255) as u8;
            out[1] = ((u16::from(src[1]) * a + 127) / 255) as u8;
            out[2] = ((u16::from(src[2]) * a + 127) / 255) as u8;
            out[3] = src[3];
        }
    }
    Some(pm)
}

struct CachedCard {
    pixmap: Arc<Pixmap>,
    badge_xy: [i32; 2],
    badge_px: u32,
    has_spot: bool,
    guide_rect: Option<[i32; 4]>,
}

#[inline]
const fn nav_state_code(state: NavState) -> u8 {
    match state {
        NavState::Tracking => 0,
        NavState::Arrived => 1,
        NavState::FloorMismatch => 2,
        NavState::Lost => 3,
        NavState::Idle => 4,
    }
}

// ---------------------------------------------------------------------------
// Floor Tag & Bilingual Text Formatting
// ---------------------------------------------------------------------------

/// Matches `\b(?:F_)?B(\d+)\b` (case-insensitive) without pulling in a regex crate.
fn floor_depth_rank(floor_id: Option<&str>, floor_name: &str, is_ug: bool) -> Option<i32> {
    if !is_ug {
        return Some(0);
    }
    for raw in [floor_name, floor_id.unwrap_or("")] {
        let txt = raw.trim();
        if txt.is_empty() {
            continue;
        }
        for tok in txt.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if tok.is_empty() {
                continue;
            }
            let lower = tok.to_ascii_lowercase();
            let rest = lower.strip_prefix("f_").unwrap_or(&lower);
            if let Some(digits) = rest.strip_prefix('b')
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit())
                && let Ok(n) = digits.parse::<i32>()
            {
                return Some(-n);
            }
        }
    }
    None
}

pub fn clean_floor_label(floor_id: Option<&str>, floor_name: &str) -> String {
    let name_clean = floor_name.trim();
    if !name_clean.is_empty() && !name_clean.chars().all(|c| c.is_numeric()) {
        return name_clean.to_owned();
    }
    if let Some(fid) = floor_id {
        let fid_clean = fid.trim();
        if !fid_clean.is_empty()
            && fid_clean != "0"
            && !fid_clean.chars().all(|c| c.is_numeric())
        {
            return fid_clean.to_owned();
        }
    }
    String::new()
}

pub fn format_floor_tag(guidance: &NavGuidance, lang: &str) -> String {
    if guidance.target.is_none() {
        return String::new();
    }
    if guidance.floor_mismatch {
        let p_rank = floor_depth_rank(
            guidance.player_floor_id.as_deref(),
            &guidance.player_floor_name,
            guidance.player_is_underground,
        );
        let t_rank = floor_depth_rank(
            guidance.target_floor_id.as_deref(),
            &guidance.target_floor_name,
            guidance.target_is_underground,
        );
        let arrow = if !guidance.player_is_underground && guidance.target_is_underground {
            "↓ "
        } else if guidance.player_is_underground && !guidance.target_is_underground {
            "↑ "
        } else if let (Some(pr), Some(tr)) = (p_rank, t_rank)
            && pr != tr
        {
            if tr < pr { "↓ " } else { "↑ " }
        } else {
            "↕ "
        };
        let tag = if guidance.target_is_underground {
            let mut lbl =
                clean_floor_label(guidance.target_floor_id.as_deref(), &guidance.target_floor_name);
            if lbl.is_empty() {
                lbl = t_lang("hud.floor.tag_underground", Some(lang), &[]);
            }
            format!("{arrow}{lbl}")
        } else {
            format!("{arrow}{}", t_lang("hud.floor.tag_surface", Some(lang), &[]))
        };
        if tag.chars().count() <= 12 {
            tag
        } else {
            let prefix: String = tag.chars().take(11).collect();
            format!("{prefix}…")
        }
    } else if guidance.target_is_underground {
        let mut raw_floor =
            clean_floor_label(guidance.target_floor_id.as_deref(), &guidance.target_floor_name);
        if raw_floor.is_empty() {
            raw_floor = t_lang("hud.floor.tag_underground", Some(lang), &[]);
        }
        if raw_floor.chars().count() <= 10 {
            raw_floor
        } else {
            let prefix: String = raw_floor.chars().take(9).collect();
            format!("{prefix}…")
        }
    } else {
        String::new()
    }
}

fn format_floor_human(
    floor_id: Option<&str>,
    floor_name: &str,
    is_ug: bool,
    lang: &str,
) -> String {
    if is_ug {
        let label = clean_floor_label(floor_id, floor_name);
        if !label.is_empty() {
            t_lang("hud.floor.underground", Some(lang), &[("floor", &label)])
        } else {
            t_lang("hud.floor.underground_generic", Some(lang), &[])
        }
    } else {
        t_lang("hud.floor.surface", Some(lang), &[])
    }
}

struct ResolvedTexts {
    title: String,
    subtitle: String,
    floor_tag: String,
    palette: HudPalette,
    expanded: bool,
    dist_int: Option<i32>,
    description: String,
}

fn resolve_texts_and_mode(
    guidance: &NavGuidance,
    lang: &str,
    hotkey_label: &str,
    guide_hotkey_label: &str,
    distance_m: Option<f64>,
    label_resolver: Option<&LabelResolver>,
) -> ResolvedTexts {
    let eff_dist = distance_m
        .or_else(|| guidance.distance_opt_m())
        .filter(|d| d.is_finite())
        .map(|d| d.max(0.0));
    let dist_int = eff_dist.map(|d| d.round().clamp(0.0, 999_999.0) as i32);
    let floor_tag = format_floor_tag(guidance, lang);

    let target_name = guidance
        .target
        .as_ref()
        .map(|target| {
            let localized = label_resolver.and_then(|resolver| {
                let lid = target.label_id.and_then(|v| i32::try_from(v).ok())?;
                resolver(target.map_id, Some(lid), lang)
            });
            // An unnamed route waypoint shows how to get there ("Glide") when the route says so.
            // It belongs in the title: the subtitle only opens closer than a waypoint is passed.
            let how = target.description.trim();
            if target.stop_kind.as_deref() == Some("waypoint")
                && gh_core::nav_controller::is_generic_waypoint_name(&target.name)
                && !how.is_empty()
                && !how.contains('\n')
                && how.chars().count() <= MAX_WAYPOINT_TITLE_CHARS
            {
                return how.to_owned();
            }
            gh_core::nav_controller::resolve_localized_pin_name(target, localized.as_deref(), lang)
        })
        .unwrap_or_default();

    let description = guidance
        .target
        .as_ref()
        .map(|t| t.description.clone())
        .unwrap_or_default();

    let mark_hint = if !hotkey_label.is_empty() {
        t_lang("hud.hint.mark_short", Some(lang), &[("hotkey", hotkey_label)])
    } else {
        String::new()
    };
    let guide_hint = if !guide_hotkey_label.is_empty() {
        t_lang(
            "hud.hint.guide_short",
            Some(lang),
            &[("hotkey", guide_hotkey_label)],
        )
    } else {
        String::new()
    };
    let action_hint = [mark_hint.as_str(), guide_hint.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" • ");

    if guidance.state == NavState::Lost {
        if guidance.is_route_mode {
            let sec = guidance.route_section_label.trim();
            let sec_lbl = if sec.is_empty() { "S1" } else { sec };
            return ResolvedTexts {
                title: t_lang("hud.route.ready_title", Some(lang), &[("sec", sec_lbl)]),
                subtitle: t_lang("hud.route.teleport_hint", Some(lang), &[]),
                floor_tag: String::new(),
                palette: HudPalette::Info,
                expanded: true,
                dist_int: None,
                description: String::new(),
            };
        }
        return ResolvedTexts {
            title: t_lang("hud.state.lost", Some(lang), &[]),
            subtitle: t_lang("hud.hint.open_map", Some(lang), &[]),
            floor_tag: String::new(),
            palette: HudPalette::Warning,
            expanded: true,
            dist_int: None,
            description: String::new(),
        };
    }

    if guidance.state == NavState::Idle || guidance.target.is_none() {
        if guidance.is_route_mode && guidance.route_target_map_id.is_some() {
            let map_name = if guidance.route_target_name.trim().is_empty() {
                format!("Map {}", guidance.route_target_map_id.unwrap_or(2))
            } else {
                guidance.route_target_name.trim().to_owned()
            };
            return ResolvedTexts {
                title: t_lang("hud.route.wrong_map_title", Some(lang), &[("map", &map_name)]),
                subtitle: t_lang("hud.route.wrong_map_hint", Some(lang), &[]),
                floor_tag: String::new(),
                palette: HudPalette::Warning,
                expanded: true,
                dist_int: None,
                description: String::new(),
            };
        }
        if guidance.is_route_mode
            && guidance.route_section_total > 0
            && guidance.route_section_done >= guidance.route_section_total
        {
            let sec = {
                let s = guidance.route_section_label.trim();
                if s.is_empty() { "S1" } else { s }
            };
            let done_str = guidance.route_section_done.to_string();
            let total_str = guidance.route_section_total.to_string();
            let subtitle = if guidance.route_section_count > 1 {
                t_lang("hud.route.switch_section_hint", Some(lang), &[])
            } else {
                String::new()
            };
            return ResolvedTexts {
                title: t_lang(
                    "hud.state.route_section_done",
                    Some(lang),
                    &[("sec", sec), ("done", &done_str), ("total", &total_str)],
                ),
                subtitle,
                floor_tag: String::new(),
                palette: HudPalette::Success,
                expanded: true,
                dist_int: None,
                description: String::new(),
            };
        }
        let sub_hint = guidance.route_target_name.trim().to_owned();
        return ResolvedTexts {
            title: t_lang("hud.target.none", Some(lang), &[]),
            expanded: !sub_hint.is_empty(),
            subtitle: sub_hint,
            floor_tag: String::new(),
            palette: HudPalette::Info,
            dist_int: None,
            description: String::new(),
        };
    }

    let meters_str = dist_int.unwrap_or(0).to_string();
    let dist_str = t_lang("hud.distance", Some(lang), &[("meters", &meters_str)]);
    let name_part = if target_name.is_empty() {
        t_lang("hud.title", Some(lang), &[])
    } else {
        target_name
    };
    let prefix = match (
        guidance.route_section_label.trim(),
        guidance.route_step,
        guidance.route_total,
    ) {
        (sec, Some(step), Some(total)) if !sec.is_empty() => format!("[{sec} #{step}/{total}] "),
        (_, Some(step), Some(total)) => format!("#{step}/{total} "),
        _ => String::new(),
    };
    let title = format!("{prefix}{name_part} • {dist_str}");
    let stop_kind_hint = match guidance.route_stop_kind.trim() {
        "waypoint" => t_lang("hud.route.waypoint_hint", Some(lang), &[]),
        "teleport" => t_lang("hud.route.teleport_hint", Some(lang), &[]),
        _ => String::new(),
    };

    match guidance.state {
        NavState::FloorMismatch => {
            let p_floor = format_floor_human(
                guidance.player_floor_id.as_deref(),
                &guidance.player_floor_name,
                guidance.player_is_underground,
                lang,
            );
            let t_floor = format_floor_human(
                guidance.target_floor_id.as_deref(),
                &guidance.target_floor_name,
                guidance.target_is_underground,
                lang,
            );
            let mut sub = t_lang(
                "hud.state.floor_mismatch",
                Some(lang),
                &[("player_floor", &p_floor), ("target_floor", &t_floor)],
            );
            if !guidance.route_target_name.is_empty() {
                sub = format!("{sub} • {}", guidance.route_target_name);
            } else if !guide_hint.is_empty() {
                sub = format!("{sub} • {guide_hint}");
            }
            ResolvedTexts {
                title,
                subtitle: sub,
                floor_tag,
                palette: HudPalette::Warning,
                expanded: true,
                dist_int,
                description,
            }
        }
        NavState::Arrived => {
            let arrived_str = t_lang("hud.state.arrived", Some(lang), &[]);
            let tail = if !stop_kind_hint.is_empty() {
                stop_kind_hint.as_str()
            } else {
                action_hint.as_str()
            };
            let sub = if !tail.is_empty() {
                format!("{arrived_str} • {tail}")
            } else {
                arrived_str
            };
            ResolvedTexts {
                title,
                subtitle: sub,
                floor_tag,
                palette: HudPalette::Success,
                expanded: true,
                dist_int,
                description,
            }
        }
        NavState::Tracking => {
            let force_route_tp = guidance.route_stop_kind.trim() == "teleport"
                || (guidance.is_route_mode && eff_dist.is_some_and(|d| d > 220.0));
            let expanded = force_route_tp || eff_dist.is_some_and(|d| d <= COMPACT_DIST_THRESHOLD_M);
            let sub = if force_route_tp {
                t_lang("hud.route.teleport_hint", Some(lang), &[])
            } else if expanded {
                if !stop_kind_hint.is_empty() {
                    stop_kind_hint
                } else if !action_hint.is_empty() {
                    action_hint
                } else {
                    t_lang("hud.hint.mark", Some(lang), &[("hotkey", hotkey_label)])
                }
            } else {
                String::new()
            };
            ResolvedTexts {
                title,
                subtitle: sub,
                floor_tag,
                palette: HudPalette::Info,
                expanded,
                dist_int,
                description,
            }
        }
        NavState::Lost | NavState::Idle => unreachable!(),
    }
}

// ---------------------------------------------------------------------------
// NavHudRenderer (2-Layer Pre-Baked Composition)
// ---------------------------------------------------------------------------

pub struct NavHudRenderer {
    fonts: HudFonts,
    badge_cache: ByteBoundedBadgeLru,
    radar_cache: LruMap<RadarKey, Arc<Pixmap>>,
    card_cache: LruMap<CardKey, CachedCard>,
    card_cache_bytes: usize,
    guide_resized_cache: LruMap<(u64, u32, u32), Arc<Pixmap>>,
    image_cache: Arc<Mutex<NavHudImageCache>>,
    anim_player: Option<StreamingAnimPlayer>,
    label_resolver: Option<LabelResolver>,
    last_render_meta: HudRenderMeta,
    last_video_hit_targets: Vec<(RectI32, GuideVideoControlAction)>,
    last_video_interactive_rect: Option<RectI32>,
    last_video_seek_track: Option<GuideSeekTrack>,
    card_builds: u64,
    badge_builds: u64,
    text_shape_calls: u64,
    last_frame_ns: u64,
}

impl Default for NavHudRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl NavHudRenderer {
    pub const BADGE_STEP_DEG: i32 = BADGE_STEP_DEG;
    pub const BADGE_COUNT: i32 = BADGE_COUNT;
    pub const MAX_BADGE_CACHE_BYTES: usize = MAX_BADGE_CACHE_BYTES;
    pub const MAX_CARD_CACHE_ENTRIES: usize = MAX_CARD_CACHE_ENTRIES;
    pub const MAX_CARD_CACHE_BYTES: usize = MAX_CARD_CACHE_BYTES;
    pub const MAX_THUMB_CACHE_ENTRIES: usize = MAX_THUMB_CACHE_ENTRIES;
    pub const MAX_GUIDE_CACHE_ENTRIES: usize = MAX_GUIDE_CACHE_ENTRIES;
    pub const THUMB_SIZE: (u32, u32) = THUMB_SIZE;
    pub const GUIDE_IMAGE_MAX: (u32, u32) = GUIDE_IMAGE_MAX;
    pub const LOCK_ON_DEG: f64 = LOCK_ON_DEG;
    pub const BEHIND_DEG: f64 = BEHIND_DEG;
    pub const COMPACT_DIST_THRESHOLD_M: f64 = COMPACT_DIST_THRESHOLD_M;
    pub const RADAR_RANGE_M: f64 = RADAR_RANGE_M;

    pub fn new() -> Self {
        Self::with_image_cache(Arc::new(Mutex::new(NavHudImageCache::new())))
    }

    pub fn with_image_cache(image_cache: Arc<Mutex<NavHudImageCache>>) -> Self {
        Self {
            fonts: HudFonts::new(),
            badge_cache: ByteBoundedBadgeLru::new(MAX_BADGE_CACHE_BYTES),
            radar_cache: LruMap::new(MAX_RADAR_CACHE_ENTRIES),
            card_cache: LruMap::new(MAX_CARD_CACHE_ENTRIES),
            card_cache_bytes: 0,
            guide_resized_cache: LruMap::new(MAX_GUIDE_CACHE_ENTRIES),
            image_cache,
            anim_player: None,
            label_resolver: None,
            last_render_meta: HudRenderMeta::default(),
            last_video_hit_targets: Vec::new(),
            last_video_interactive_rect: None,
            last_video_seek_track: None,
            card_builds: 0,
            badge_builds: 0,
            text_shape_calls: 0,
            last_frame_ns: 0,
        }
    }

    pub fn with_badge_cache_max_bytes(mut self, max_bytes: usize) -> Self {
        self.badge_cache = ByteBoundedBadgeLru::new(max_bytes.min(MAX_BADGE_CACHE_BYTES));
        self
    }

    pub fn image_cache_handle(&self) -> Arc<Mutex<NavHudImageCache>> {
        Arc::clone(&self.image_cache)
    }

    pub fn set_label_resolver(&mut self, resolver: Option<LabelResolver>) {
        self.label_resolver = resolver;
    }

    pub fn last_video_hit_targets(&self) -> &[(RectI32, GuideVideoControlAction)] {
        &self.last_video_hit_targets
    }

    pub fn last_video_interactive_rect(&self) -> Option<RectI32> {
        self.last_video_interactive_rect
    }

    fn insert_card_bounded(&mut self, key: CardKey, val: CachedCard) {
        if let Some(old) = self.card_cache.remove(&key) {
            self.card_cache_bytes = self.card_cache_bytes.saturating_sub(old.pixmap.data().len());
        }
        let add_bytes = val.pixmap.data().len();
        while !self.card_cache.is_empty()
            && (self.card_cache.len() >= self.card_cache.cap
                || self.card_cache_bytes.saturating_add(add_bytes) > MAX_CARD_CACHE_BYTES)
        {
            if let Some((_, evicted)) = self.card_cache.evict_oldest_kv() {
                self.card_cache_bytes =
                    self.card_cache_bytes.saturating_sub(evicted.pixmap.data().len());
            } else {
                break;
            }
        }
        self.card_cache_bytes = self.card_cache_bytes.saturating_add(add_bytes);
        self.card_cache.insert(key, val);
    }

    pub fn clear_caches(&mut self) {
        self.badge_cache.clear();
        self.radar_cache.clear();
        self.card_cache.clear();
        self.card_cache_bytes = 0;
        self.guide_resized_cache.clear();
        self.anim_player = None;
        self.image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .clear();
    }

    fn reset_anim_player(&mut self) {
        self.anim_player = None;
    }

    fn ensure_anim_player(&mut self, gen_id: u64, anim: &Arc<AnimatedGuide>) -> u32 {
        if self.anim_player.as_ref().is_none_or(|p| p.gen_id != gen_id) {
            self.anim_player = Some(StreamingAnimPlayer::new(gen_id, Arc::clone(anim)));
        }
        self.anim_player
            .as_ref()
            .map_or(anim.first_delay_ms, |p| p.current_delay_ms)
    }

    fn advance_anim_player(&mut self, gen_id: u64, anim: &Arc<AnimatedGuide>) -> (usize, u32) {
        if self.anim_player.as_ref().is_none_or(|p| p.gen_id != gen_id) {
            self.anim_player = Some(StreamingAnimPlayer::new(gen_id, Arc::clone(anim)));
            return (0, anim.first_delay_ms);
        }
        self.anim_player
            .as_mut()
            .map_or((0, anim.first_delay_ms), StreamingAnimPlayer::step_next)
    }

    pub fn put_thumbnail(&self, key: &str, bytes: &[u8]) -> bool {
        self.image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .put_thumbnail_bytes(key, bytes)
    }

    pub fn put_thumbnail_rgba(&self, key: &str, w: u32, h: u32, straight_rgba: &[u8]) -> bool {
        self.image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .put_thumbnail_rgba(key, w, h, straight_rgba)
    }

    pub fn put_guide_image(&self, key: &str, bytes: &[u8]) -> bool {
        self.image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .put_guide_bytes(key, bytes)
    }

    pub fn put_guide_image_rgba(&self, key: &str, w: u32, h: u32, straight_rgba: &[u8]) -> bool {
        self.image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .put_guide_rgba(key, w, h, straight_rgba)
    }

    pub fn last_meta(&self) -> &HudRenderMeta {
        &self.last_render_meta
    }

    pub fn stats(&self) -> HudRenderStats {
        let (thumb_cache_count, guide_cache_count) = {
            let guard = self
                .image_cache
                .lock()
                .expect("nav hud image cache lock poisoned");
            (guard.thumb_count(), guard.guide_count())
        };
        let radar_cache_bytes: usize = self
            .radar_cache
            .map
            .values()
            .map(|(pm, _)| pm.data().len())
            .sum();
        HudRenderStats {
            badge_cache_bytes: self.badge_cache.bytes(),
            badge_cache_count: self.badge_cache.len(),
            max_badge_cache_bytes: self.badge_cache.max_bytes,
            card_cache_count: self.card_cache.len(),
            thumb_cache_count,
            guide_cache_count,
            radar_cache_count: self.radar_cache.len(),
            radar_cache_bytes,
            card_builds: self.card_builds,
            badge_builds: self.badge_builds,
            badge_evictions: self.badge_cache.evictions(),
            text_shape_calls: self.text_shape_calls,
            last_frame_ns: self.last_frame_ns,
        }
    }

    pub fn quantize_angle_bucket(angle_deg: Option<f64>) -> i32 {
        let Some(a) = angle_deg.filter(|v| v.is_finite()) else {
            return -1;
        };
        let norm = a.rem_euclid(360.0);
        ((norm / BADGE_STEP_DEG as f64).round() as i32).rem_euclid(BADGE_COUNT)
    }

    fn build_compass_badge(
        palette: HudPalette,
        angle_bucket: i32,
        badge_px: u32,
        directional: bool,
        lock_on: bool,
        behind: bool,
    ) -> Option<Pixmap> {
        let eff_pal = if lock_on { HudPalette::LockOn } else { palette };
        let pal = eff_pal.colors();
        let sz = badge_px.max(24);
        let sz_f = sz as f32;
        let cx = sz_f * 0.5;
        let cy = sz_f * 0.5;
        let pad = 2.0f32;
        let r = (sz_f - pad * 2.0) * 0.5;

        let mut pm = Pixmap::new(sz, sz)?;

        // 1. Opaque-ish Midnight Slate dial base (`alpha = 244 >= 240`)
        if let Some(dial) = PathBuilder::from_circle(cx, cy, r) {
            pm.fill_path(&dial, &make_paint(DIAL_BG), FillRule::Winding, Transform::identity(), None);
        }

        // 2. Translucent accent dial glow via SourceOver
        let tint_color = if behind && !lock_on {
            [245, 158, 11, 46]
        } else {
            pal.badge_tint
        };
        let inner_r = (r - 1.5).max(1.0);
        if let Some(inner_disc) = PathBuilder::from_circle(cx, cy, inner_r) {
            pm.fill_path(
                &inner_disc,
                &make_paint(tint_color),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }

        // 3. Outer ring + cardinal ticks + forward 12-o'clock notch
        let ring_color = if behind && !lock_on {
            AMBER_RING
        } else {
            pal.accent
        };
        let ring_w = if lock_on { 2.4f32 } else { 1.8f32 };
        if let Some(ring) = build_circle_stroke_path(cx, cy, r, ring_w) {
            let stroke = Stroke {
                width: ring_w,
                ..Default::default()
            };
            pm.stroke_path(
                &ring,
                &make_paint(ring_color),
                &stroke,
                Transform::identity(),
                None,
            );
        }

        let tick_len = 3.0f32;
        let tick_stroke = Stroke {
            width: 1.2f32,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        let tick_paint = make_paint([148, 163, 184, 150]);
        for t_deg in [90.0f32, 180.0, 270.0] {
            let (ox, oy) = rotate_point(0.0, -(r - 1.2), t_deg);
            let (ix, iy) = rotate_point(0.0, -(r - 1.2 - tick_len), t_deg);
            let mut pb = PathBuilder::new();
            pb.move_to(cx + ox, cy + oy);
            pb.line_to(cx + ix, cy + iy);
            if let Some(p) = pb.finish() {
                pm.stroke_path(&p, &tick_paint, &tick_stroke, Transform::identity(), None);
            }
        }

        let top_y = pad + 0.5;
        if lock_on && directional {
            let notch_w = (r * 0.24).max(2.0);
            let notch_h = (r * 0.22).max(2.0);
            if let Some(notch) = build_polygon_path(&[
                (cx, top_y + notch_h),
                (cx - notch_w, top_y - 0.3),
                (cx + notch_w, top_y - 0.3),
            ]) {
                pm.fill_path(
                    &notch,
                    &make_paint([255, 255, 255, 255]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            if let Some(glow) = build_circle_stroke_path(cx, cy, (r - ring_w).max(1.0), 1.0) {
                pm.stroke_path(
                    &glow,
                    &make_paint([204, 251, 241, 120]),
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        } else {
            let notch_w = (r * 0.20).max(1.8);
            let notch_h = (r * 0.18).max(1.8);
            if let Some(notch) = build_polygon_path(&[
                (cx, top_y + notch_h),
                (cx - notch_w, top_y - 0.3),
                (cx + notch_w, top_y - 0.3),
            ]) {
                pm.fill_path(
                    &notch,
                    &make_paint([226, 232, 240, 200]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }

        // 4. Unified symmetrical Tinh Tú (Star Dart) OR non-directional status glyph
        if directional && angle_bucket >= 0 {
            let deg = (angle_bucket * BADGE_STEP_DEG) as f32;
            let style = if lock_on {
                crate::star_dart::StarDartStyle::HUD_LOCK_ON
            } else {
                crate::star_dart::StarDartStyle::HUD
            };
            crate::star_dart::draw_star_dart(
                &mut pm,
                cx,
                cy,
                r * 0.64,
                deg.to_radians(),
                style,
                Transform::identity(),
                None,
            );
        } else if eff_pal == HudPalette::Warning {
            let mut pb = PathBuilder::new();
            pb.move_to(cx, cy - r * 0.36);
            pb.line_to(cx, cy + r * 0.10);
            if let Some(p) = pb.finish() {
                pm.stroke_path(
                    &p,
                    &make_paint(pal.accent),
                    &Stroke {
                        width: 2.4,
                        line_cap: LineCap::Round,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            let dot_r = (r * 0.11).max(1.3);
            if let Some(dot) = PathBuilder::from_circle(cx, cy + r * 0.30, dot_r) {
                pm.fill_path(&dot, &make_paint(pal.accent), FillRule::Winding, Transform::identity(), None);
            }
        } else if eff_pal == HudPalette::Success {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - r * 0.34, cy + r * 0.02);
            pb.line_to(cx - r * 0.06, cy + r * 0.30);
            pb.line_to(cx + r * 0.38, cy - r * 0.28);
            if let Some(p) = pb.finish() {
                pm.stroke_path(
                    &p,
                    &make_paint(pal.accent),
                    &Stroke {
                        width: 2.4,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        } else {
            let dot_r = (r * 0.22).max(1.8);
            if let Some(dot) = PathBuilder::from_circle(cx, cy, dot_r) {
                pm.fill_path(&dot, &make_paint(pal.accent), FillRule::Winding, Transform::identity(), None);
            }
        }

        Some(pm)
    }

    pub fn get_compass_badge(
        &mut self,
        palette: HudPalette,
        angle_deg: Option<f64>,
        scale: f32,
        directional: bool,
        lock_on: bool,
        behind: bool,
    ) -> HudResult<(Arc<Pixmap>, bool, i32)> {
        if !scale.is_finite() {
            return Err(HudError::InvalidBuffer(format!(
                "badge scale must be finite, got {scale}"
            )));
        }
        let s = scale.clamp(RENDER_SCALE_MIN, RENDER_SCALE_MAX);
        let badge_px = (36.0 * s).round().max(24.0) as u32;
        let bucket = if directional {
            Self::quantize_angle_bucket(angle_deg)
        } else {
            -1
        };
        let eff_pal = if lock_on { HudPalette::LockOn } else { palette };
        let key = BadgeKey {
            palette: eff_pal,
            bucket,
            directional,
            lock_on,
            behind,
            badge_px,
        };

        if let Some(hit) = self.badge_cache.get(&key) {
            return Ok((hit, true, bucket));
        }

        let badge = Self::build_compass_badge(eff_pal, bucket, badge_px, directional, lock_on, behind)
            .ok_or_else(|| HudError::Render("failed to build compass badge pixmap".into()))?;
        self.badge_builds += 1;
        let arc = self.badge_cache.insert(key, badge);
        Ok((arc, false, bucket))
    }

    fn build_radar_base(palette: HudPalette, badge_px: u32) -> Option<Pixmap> {
        let pal = palette.colors();
        let sz = badge_px.max(24);
        let sz_f = sz as f32;
        let cx = sz_f * 0.5;
        let cy = sz_f * 0.5;
        let pad = 2.0f32;
        let r = (sz_f - pad * 2.0) * 0.5;

        let mut pm = Pixmap::new(sz, sz)?;
        if let Some(dial) = PathBuilder::from_circle(cx, cy, r) {
            pm.fill_path(&dial, &make_paint(DIAL_BG), FillRule::Winding, Transform::identity(), None);
        }
        let inner_r = (r - 1.5).max(1.0);
        if let Some(disc) = PathBuilder::from_circle(cx, cy, inner_r) {
            pm.fill_path(&disc, &make_paint(pal.badge_tint), FillRule::Winding, Transform::identity(), None);
        }
        if let Some(ring) = build_circle_stroke_path(cx, cy, r, 1.8) {
            pm.stroke_path(
                &ring,
                &make_paint(pal.accent),
                &Stroke {
                    width: 1.8,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
        for frac in [0.36f32, 0.70] {
            if let Some(rr) = PathBuilder::from_circle(cx, cy, r * frac) {
                pm.stroke_path(
                    &rr,
                    &make_paint([148, 163, 184, 110]),
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }
        let top_y = pad + 0.5;
        let notch_w = (r * 0.20).max(1.8);
        let notch_h = (r * 0.18).max(1.8);
        if let Some(notch) = build_polygon_path(&[
            (cx, top_y + notch_h),
            (cx - notch_w, top_y - 0.3),
            (cx + notch_w, top_y - 0.3),
        ]) {
            pm.fill_path(
                &notch,
                &make_paint([226, 232, 240, 200]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let pr = r * 0.20;
        if let Some(player) = build_polygon_path(&[
            (cx, cy - pr),
            (cx + pr * 0.78, cy + pr * 0.72),
            (cx, cy + pr * 0.30),
            (cx - pr * 0.78, cy + pr * 0.72),
        ]) {
            pm.fill_path(
                &player,
                &make_paint([226, 232, 240, 235]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        Some(pm)
    }

    fn build_radar_dot(palette: HudPalette, badge_px: u32) -> Option<Pixmap> {
        let pal = palette.colors();
        let dot_px = ((badge_px as f32 * 0.27).round() as u32).max(7);
        let mut pm = Pixmap::new(dot_px, dot_px)?;
        let c = dot_px as f32 * 0.5;
        if let Some(outer) = PathBuilder::from_circle(c, c, c - 0.25) {
            pm.fill_path(
                &outer,
                &make_paint([255, 255, 255, 255]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let inner_r = (c * 0.6).max(1.0);
        if let Some(inner) = PathBuilder::from_circle(c, c, inner_r) {
            pm.fill_path(&inner, &make_paint(pal.accent), FillRule::Winding, Transform::identity(), None);
        }
        Some(pm)
    }

    fn get_radar_parts(
        &mut self,
        palette: HudPalette,
        delta_deg: f64,
        distance_m: f64,
        scale: f32,
    ) -> HudResult<(Arc<Pixmap>, Arc<Pixmap>, [i32; 2])> {
        if !scale.is_finite() {
            return Err(HudError::InvalidBuffer(format!(
                "radar scale must be finite, got {scale}"
            )));
        }
        let s = scale.clamp(RENDER_SCALE_MIN, RENDER_SCALE_MAX);
        let badge_px = (36.0 * s).round().max(24.0) as u32;
        let base_key = RadarKey::Base(palette, badge_px);
        let dot_key = RadarKey::Dot(palette, badge_px);

        let base = if let Some(b) = self.radar_cache.get(&base_key) {
            Arc::clone(b)
        } else {
            let built = Arc::new(
                Self::build_radar_base(palette, badge_px)
                    .ok_or_else(|| HudError::Render("failed to build radar base".into()))?,
            );
            self.radar_cache.insert(base_key, Arc::clone(&built));
            built
        };

        let dot = if let Some(d) = self.radar_cache.get(&dot_key) {
            Arc::clone(d)
        } else {
            let built = Arc::new(
                Self::build_radar_dot(palette, badge_px)
                    .ok_or_else(|| HudError::Render("failed to build radar dot".into()))?,
            );
            self.radar_cache.insert(dot_key, Arc::clone(&built));
            built
        };

        let bp = badge_px as f64;
        let r = bp * 0.5 - (bp * 0.12).max(2.0);
        let safe_dist = if distance_m.is_finite() {
            distance_m.max(0.0)
        } else {
            0.0
        };
        let safe_delta = if delta_deg.is_finite() { delta_deg } else { 0.0 };
        let frac = (safe_dist / RADAR_RANGE_M).clamp(0.0, 1.0);
        let rr = r * (0.10 + 0.90 * frac);
        let rad = safe_delta.to_radians();
        let cx = bp * 0.5 + rad.sin() * rr;
        let cy = bp * 0.5 - rad.cos() * rr;
        let dw = dot.width() as i32;
        let dh = dot.height() as i32;
        let dx = ((cx - dw as f64 * 0.5).round() as i32).clamp(0, badge_px as i32 - dw);
        let dy = ((cy - dh as f64 * 0.5).round() as i32).clamp(0, badge_px as i32 - dh);
        Ok((base, dot, [dx, dy]))
    }

    pub fn get_radar_badge(
        &mut self,
        palette: HudPalette,
        delta_deg: f64,
        distance_m: f64,
        scale: f32,
    ) -> HudResult<(Pixmap, [i32; 2])> {
        let (base, dot, [dx, dy]) = self.get_radar_parts(palette, delta_deg, distance_m, scale)?;
        let mut frame = (*base).clone();
        frame.draw_pixmap(
            dx,
            dy,
            (*dot).as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        Ok((frame, [dx, dy]))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_static_card(
        &mut self,
        title_text: &str,
        subtitle_text: &str,
        floor_tag: &str,
        palette: HudPalette,
        target_locked: bool,
        expanded: bool,
        scale: f32,
        hold_progress: f32,
        show_spot_card: bool,
        spot_thumb: Option<&Pixmap>,
        spot_desc: &str,
        spot_large: bool,
        spot_media_large: Option<&GuideMedia>,
        spot_placeholder: &str,
        guide_loading: bool,
        reserve_video_box: bool,
        spot_footer: &str,
        guide_zoomed: bool,
        max_guide_w: Option<u32>,
        max_guide_h: Option<u32>,
        image_gen_id: Option<u64>,
    ) -> HudResult<CachedCard> {
        let s = scale.clamp(RENDER_SCALE_MIN, RENDER_SCALE_MAX);
        let pal = palette.colors();

        let title_px = (14.0 * s).round().max(10.0);
        let sub_px = (11.5 * s).round().max(10.0);
        let tag_px = (10.5 * s).round().max(9.0);
        let desc_px = (11.5 * s).round().max(10.0);
        let guide_line_h = (16.0 * s).round().max(12.0) as i32;

        let title_style = TextStyle::new(title_px, FontWeightRole::Bold, pal.title);
        let sub_style = TextStyle::new(sub_px, FontWeightRole::Regular, pal.sub);
        let tag_style = TextStyle::new(tag_px, FontWeightRole::Bold, pal.tag_text);
        let desc_style = TextStyle::new(desc_px, FontWeightRole::Regular, [226, 232, 240, 255])
            .with_line_height(guide_line_h as f32);
        let footer_style = TextStyle::new(sub_px, FontWeightRole::Regular, [148, 163, 184, 255]);

        let pad_x = (10.0 * s).round() as i32;
        let pad_y = if expanded {
            (8.0 * s).round() as i32
        } else {
            (6.0 * s).round() as i32
        };
        let badge_px = (36.0 * s).round().max(24.0) as i32;
        let gap_badge = (10.0 * s).round() as i32;
        let gap_tag = (8.0 * s).round() as i32;
        let max_text_w = if expanded && palette == HudPalette::Warning {
            (305.0 * s).round() as i32
        } else {
            (270.0 * s).round() as i32
        };
        let min_pill_w = (212.0 * s).round() as i32;

        // Measure floor tag pill
        let mut tag_w = 0i32;
        let mut tag_h = 0i32;
        let mut tag_metrics = Default::default();
        let tag_pad_x = (6.0 * s).round() as i32;
        let tag_pad_y = (2.0 * s).round() as i32;
        if !floor_tag.is_empty() {
            self.text_shape_calls += 1;
            tag_metrics =
                self.fonts
                    .measure_text(floor_tag, tag_style, None, Wrap::None, Ellipsize::None);
            let tw = tag_metrics.width.ceil() as i32;
            let th = (tag_metrics.visual_height.max(tag_px * 0.72)).ceil() as i32;
            tag_w = tw + tag_pad_x * 2;
            tag_h = ((18.0 * s).round() as i32).max(th + tag_pad_y * 2);
        }

        let lock_sz = (13.0 * s).round();
        let lock_w = (12.0 * s).round() as i32;
        let lock_gap = (5.0 * s).round() as i32;
        let lock_reserve = if target_locked { lock_w + lock_gap } else { 0 };

        let avail_title_w = ((110.0 * s).round() as i32).max(
            max_text_w
                - lock_reserve
                - if !floor_tag.is_empty() {
                    tag_w + gap_tag
                } else {
                    0
                },
        );
        self.text_shape_calls += 1;
        let clean_title = truncate_title_preserving_suffix(
            &mut self.fonts,
            title_text,
            title_style,
            avail_title_w as f32,
        );

        let clean_sub = if expanded && !subtitle_text.is_empty() {
            self.text_shape_calls += 1;
            self.fonts
                .truncate_line(subtitle_text, sub_style, max_text_w as f32)
        } else {
            String::new()
        };

        self.text_shape_calls += 1;
        let title_probe = if clean_title.is_empty() {
            "A"
        } else {
            clean_title.as_str()
        };
        let title_metrics =
            self.fonts
                .measure_text(title_probe, title_style, None, Wrap::None, Ellipsize::None);
        let title_w = if clean_title.is_empty() {
            0
        } else {
            title_metrics.width.ceil() as i32
        };
        let title_h = (title_metrics.visual_height.max(title_px * 0.72)).ceil() as i32;

        let (sub_w, sub_h, sub_metrics, line_gap) = if !clean_sub.is_empty() {
            self.text_shape_calls += 1;
            let sm = self.fonts.measure_text(
                &clean_sub,
                sub_style,
                None,
                Wrap::None,
                Ellipsize::None,
            );
            (
                sm.width.ceil() as i32,
                (sm.visual_height.max(sub_px * 0.72)).ceil() as i32,
                sm,
                (4.0 * s).round() as i32,
            )
        } else {
            (0, 0, Default::default(), 0)
        };

        let top_row_w = lock_reserve
            + title_w
            + if !floor_tag.is_empty() {
                gap_tag + tag_w
            } else {
                0
            };
        let text_block_w = top_row_w.max(sub_w);
        let text_block_h = title_h.max(tag_h) + line_gap + sub_h;

        let pill_w =
            min_pill_w.max(pad_x * 2 + badge_px + gap_badge + text_block_w + (4.0 * s).round() as i32);
        let mut pill_h = (badge_px + pad_y * 2).max(text_block_h + pad_y * 2);
        if expanded {
            pill_h = pill_h.max((62.0 * s).round() as i32);
        }

        let mut has_spot = show_spot_card && (spot_thumb.is_some() || !spot_desc.is_empty());
        let spot_gap = (6.0 * s).round() as i32;
        let mut spot_h = 0i32;
        let mut spot_lines: Vec<String> = Vec::new();
        let thumb_w = (THUMB_SIZE.0 as f32 * s).round() as i32;
        let thumb_h = (THUMB_SIZE.1 as f32 * s).round() as i32;
        let spot_pad_x = (10.0 * s).round() as i32;
        let spot_pad_y = (8.0 * s).round() as i32;
        let thumb_gap = (10.0 * s).round() as i32;

        let mut total_w = pill_w;
        let mut guide_pixmap: Option<Arc<Pixmap>> = None;
        let mut guide_img_layout: Option<(i32, i32)> = None;
        let mut guide_loading_box: Option<(i32, i32)> = None;
        let mut guide_lines: Vec<String> = Vec::new();
        let mut guide_footer_lines: Vec<String> = Vec::new();

        if spot_large {
            has_spot = true;
            let (max_gh, max_desc_lines) = if guide_zoomed {
                let w_cap = max_guide_w
                    .filter(|&w| w > 0)
                    .map(|w| w.min(MAX_GUIDE_DIM_CLAMP) as i32)
                    .unwrap_or_else(|| (760.0 * s).round() as i32);
                let h_cap = max_guide_h
                    .filter(|&h| h > 0)
                    .map(|h| h.min(MAX_GUIDE_DIM_CLAMP) as i32)
                    .unwrap_or_else(|| (520.0 * s).round() as i32);
                let zoom_w = ((620.0 * s).round() as i32)
                    .min(w_cap)
                    .max((312.0 * s).round() as i32);
                total_w = pill_w.max(zoom_w);
                let gh_cap = ((410.0 * s).round() as i32)
                    .min(h_cap);
                (gh_cap, 8usize)
            } else {
                total_w = pill_w.max((312.0 * s).round() as i32);
                ((196.0 * s).round() as i32, 5usize)
            };

            let inner_w = (total_w - spot_pad_x * 2).max(20);
            if let Some(media) = spot_media_large {
                let (sw, sh) = media.dimensions();
                let sw = sw.max(1);
                let sh = sh.max(1);
                let mut gw = inner_w;
                let mut gh = ((sh as f64) * (gw as f64 / sw as f64)).round() as i32;
                if gh > max_gh {
                    gh = max_gh;
                    gw = ((sw as f64) * (gh as f64 / sh as f64)).round() as i32;
                }
                let gw_u = gw.max(1) as u32;
                let gh_u = gh.max(1) as u32;
                guide_img_layout = Some((gw_u as i32, gh_u as i32));
                if let Some(src_large) = media.as_static() {
                    if let Some(cached) = image_gen_id
                        .and_then(|gid| self.guide_resized_cache.get(&(gid, gw_u, gh_u)))
                    {
                        guide_pixmap = Some(Arc::clone(cached));
                    } else {
                        let resized = if gw_u == sw && gh_u == sh {
                            src_large.clone()
                        } else {
                            image::imageops::resize(src_large, gw_u, gh_u, FilterType::Lanczos3)
                        };
                        if let Some(pm) = rgba_image_to_premultiplied_pixmap(&resized) {
                            let arc_pm = Arc::new(pm);
                            if let Some(gid) = image_gen_id {
                                self.guide_resized_cache
                                    .insert((gid, gw_u, gh_u), Arc::clone(&arc_pm));
                            }
                            guide_pixmap = Some(arc_pm);
                        }
                    }
                }
            }

            let body = if !spot_desc.is_empty() {
                spot_desc
            } else if !guide_loading {
                spot_placeholder
            } else {
                ""
            };
            if !body.is_empty() {
                self.text_shape_calls += 1;
                guide_lines = self
                    .fonts
                    .wrap_lines(body, desc_style, inner_w as f32, max_desc_lines);
            }
            if spot_media_large.is_none() && (guide_loading || reserve_video_box) {
                let ph_h = (((inner_w as f32) * 9.0 / 16.0).round() as i32)
                    .clamp((84.0 * s).round() as i32, max_gh);
                guide_loading_box = Some((inner_w, ph_h));
            }
            if !spot_footer.is_empty() {
                for raw_line in spot_footer.split('\n').take(2) {
                    let trimmed = raw_line.trim();
                    if !trimmed.is_empty() {
                        self.text_shape_calls += 1;
                        guide_footer_lines.push(
                            self.fonts.truncate_line(trimmed, sub_style, inner_w as f32),
                        );
                    }
                }
            }

            let reserved_img_dim = guide_pixmap
                .as_ref()
                .map(|gp| (gp.width() as i32, gp.height() as i32))
                .or(guide_loading_box)
                .or_else(|| {
                    if spot_media_large.is_some_and(GuideMedia::is_animated) {
                        guide_img_layout
                    } else {
                        None
                    }
                });

            let mut content_h = 0i32;
            if let Some((_, gh_i)) = reserved_img_dim {
                content_h += gh_i;
            }
            if !guide_lines.is_empty() {
                if reserved_img_dim.is_some() {
                    content_h += (8.0 * s).round() as i32;
                }
                content_h += (guide_lines.len() as i32) * guide_line_h;
            }
            if !guide_footer_lines.is_empty() {
                content_h +=
                    (8.0 * s).round() as i32 + (guide_footer_lines.len() as i32) * guide_line_h;
            }
            spot_h = ((40.0 * s).round() as i32).max(content_h + spot_pad_y * 2);
        } else if has_spot {
            total_w = pill_w.max((272.0 * s).round() as i32);
            let desc_avail_w = ((110.0 * s).round() as i32).max(
                total_w
                    - spot_pad_x * 2
                    - if spot_thumb.is_some() {
                        thumb_w + thumb_gap
                    } else {
                        0
                    },
            );
            if !spot_desc.is_empty() {
                self.text_shape_calls += 1;
                spot_lines = self
                    .fonts
                    .wrap_lines(spot_desc, desc_style, desc_avail_w as f32, 2);
            }
            let desc_h = (spot_lines.len() as i32) * guide_line_h
                + if spot_lines.len() > 1 {
                    (2.0 * s).round() as i32
                } else {
                    0
                };
            let content_h = desc_h.max(if spot_thumb.is_some() { thumb_h } else { 0 });
            spot_h = content_h + spot_pad_y * 2;
        }

        let total_h = (pill_h + if has_spot { spot_gap + spot_h } else { 0 })
            .clamp(1, MAX_GUIDE_DIM_CLAMP as i32);
        let total_w = total_w.clamp(1, MAX_GUIDE_DIM_CLAMP as i32);

        let mut pixmap = Pixmap::new(total_w as u32, total_h as u32).ok_or_else(|| {
            HudError::Render(format!(
                "failed to allocate card pixmap {total_w}x{total_h}"
            ))
        })?;

        let pill_radius = if !expanded {
            pill_h as f32 * 0.5
        } else {
            (14.0 * s).round()
        };
        let highlight_locked_pill =
            target_locked && !matches!(palette, HudPalette::Warning | HudPalette::Edit);
        let border_w = if highlight_locked_pill {
            (1.9 * s).max(1.3)
        } else {
            (1.5 * s).max(1.0)
        };
        let pill_border_color = if highlight_locked_pill {
            [252, 211, 77, 245]
        } else {
            pal.border
        };
        let pill_inner_color = if highlight_locked_pill {
            [252, 211, 77, 96]
        } else {
            [211, 188, 142, 46]
        };
        if let Some(pill_path) = build_rounded_rect_path(
            0.75,
            0.75,
            total_w as f32 - 1.5,
            pill_h as f32 - 1.5,
            pill_radius,
        ) {
            pixmap.fill_path(
                &pill_path,
                &make_paint(GLASS_BG),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            pixmap.stroke_path(
                &pill_path,
                &make_paint(pill_border_color),
                &Stroke {
                    width: border_w,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
            if let Some(inner_pill) = build_rounded_rect_path(
                3.0,
                3.0,
                (total_w as f32 - 6.0).max(4.0),
                (pill_h as f32 - 6.0).max(4.0),
                (pill_radius - 2.0).max(2.0),
            ) {
                pixmap.stroke_path(
                    &inner_pill,
                    &make_paint(pill_inner_color),
                    &Stroke {
                        width: (0.9 * s).max(0.7),
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }

        if has_spot {
            let sy0 = (pill_h + spot_gap) as f32 + 0.5;
            let sh = (total_h as f32 - 1.0 - sy0).max(2.0);
            let spot_radius = (12.0 * s).round();
            if let Some(spot_path) =
                build_rounded_rect_path(0.75, sy0, total_w as f32 - 1.5, sh, spot_radius)
            {
                pixmap.fill_path(
                    &spot_path,
                    &make_paint(GLASS_BG),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                pixmap.stroke_path(
                    &spot_path,
                    &make_paint(SPOT_BORDER),
                    &Stroke {
                        width: (1.2 * s).max(1.0),
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
                if let Some(inner_spot) = build_rounded_rect_path(
                    3.0,
                    sy0 + 2.25,
                    (total_w as f32 - 6.0).max(4.0),
                    (sh - 4.5).max(4.0),
                    (spot_radius - 2.0).max(2.0),
                ) {
                    pixmap.stroke_path(
                        &inner_spot,
                        &make_paint([211, 188, 142, 42]),
                        &Stroke {
                            width: (0.9 * s).max(0.7),
                            ..Default::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }
            }
        }

        // Floor tag pill
        let text_x = pad_x + badge_px + gap_badge;
        let text_top = (pill_h - text_block_h) / 2;
        let tag_x = text_x + lock_reserve + title_w + gap_tag;
        let tag_y = text_top + ((title_h.max(tag_h) - tag_h) / 2).max(0);
        if !floor_tag.is_empty()
            && let Some(tag_path) = build_rounded_rect_path(
                tag_x as f32,
                tag_y as f32,
                tag_w as f32,
                tag_h as f32,
                tag_h as f32 * 0.5,
            )
        {
            pixmap.fill_path(
                &tag_path,
                &make_paint(pal.tag_bg),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            pixmap.stroke_path(
                &tag_path,
                &make_paint(pal.border),
                &Stroke {
                    width: (1.0 * s).max(1.0),
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }

        // Hold progress bar
        if hold_progress > 0.0 && hold_progress < 1.0 {
            let bar_margin = (14.0 * s).round();
            let bar_h = (2.5 * s).round().max(1.5);
            let bar_y0 = pill_h as f32 - bar_h - (2.0 * s).round().max(1.5);
            let full_bar_w = (total_w as f32 - bar_margin * 2.0).max(5.0);
            let fill_w = (full_bar_w * hold_progress).max(2.0);
            if let Some(track) =
                build_rounded_rect_path(bar_margin, bar_y0, full_bar_w, bar_h, bar_h * 0.5)
            {
                pixmap.fill_path(
                    &track,
                    &make_paint([148, 163, 184, 70]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            if let Some(fill) =
                build_rounded_rect_path(bar_margin, bar_y0, fill_w, bar_h, bar_h * 0.5)
            {
                pixmap.fill_path(
                    &fill,
                    &make_paint(pal.accent),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }

        // Composite Guide / Spot images BEFORE text
        let mut guide_rect: Option<[i32; 4]> = None;
        if spot_large {
            let spot_top = pill_h + spot_gap;
            let mut cur_y = spot_top + spot_pad_y;
            if let Some(gp) = &guide_pixmap {
                let gx = (total_w - gp.width() as i32) / 2;
                let gw_i = gp.width() as i32;
                let gh_i = gp.height() as i32;
                pixmap.draw_pixmap(
                    gx,
                    cur_y,
                    Pixmap::as_ref(gp),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                guide_rect = Some([gx, cur_y, gw_i, gh_i]);
                cur_y += gh_i + (8.0 * s).round() as i32;
            } else if let Some((bw_i, bh_i)) = guide_loading_box {
                let bx_i = (total_w - bw_i) / 2;
                let bx = bx_i as f32;
                let by = cur_y as f32;
                guide_rect = Some([bx_i, cur_y, bw_i, bh_i]);
                let r_box = (8.0 * s).clamp(5.0, 12.0);
                if let Some(p_box) = build_rounded_rect_path(bx, by, bw_i as f32, bh_i as f32, r_box) {
                    pixmap.fill_path(
                        &p_box,
                        &make_paint([21, 25, 35, 238]),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    let stroke = Stroke {
                        width: (1.0 * s).clamp(1.0, 2.0),
                        ..Default::default()
                    };
                    pixmap.stroke_path(
                        &p_box,
                        &make_paint([211, 188, 142, 72]),
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
                if !spot_placeholder.is_empty() {
                    let mut pm_mut = pixmap.as_mut();
                    let ph_w = (bw_i as f32 - 20.0 * s).max(40.0);
                    let ph_x = bx + (bw_i as f32 - ph_w) * 0.5;
                    let ph_y = by + (bh_i as f32 - guide_line_h as f32) * 0.5;
                    self.fonts.draw_text(
                        &mut pm_mut,
                        spot_placeholder,
                        ph_x,
                        ph_y,
                        Some(ph_w),
                        TextAlign::Center,
                        Wrap::Word,
                        Ellipsize::None,
                        sub_style,
                        TextEffect::None,
                    );
                }
                cur_y += bh_i + (8.0 * s).round() as i32;
            } else if spot_media_large.is_some_and(GuideMedia::is_animated)
                && let Some((gw_i, gh_i)) = guide_img_layout
            {
                let gx = (total_w - gw_i) / 2;
                guide_rect = Some([gx, cur_y, gw_i, gh_i]);
                cur_y += gh_i + (8.0 * s).round() as i32;
            }
            let mut pm_mut = pixmap.as_mut();
            for line in &guide_lines {
                let lm = self.fonts.measure_text(
                    line,
                    desc_style,
                    None,
                    Wrap::None,
                    Ellipsize::None,
                );
                self.fonts.draw_text(
                    &mut pm_mut,
                    line,
                    spot_pad_x as f32,
                    cur_y as f32 - lm.visual_top_offset,
                    None,
                    TextAlign::Left,
                    Wrap::None,
                    Ellipsize::None,
                    desc_style,
                    TextEffect::None,
                );
                cur_y += guide_line_h;
            }
            if !guide_footer_lines.is_empty() {
                if !guide_lines.is_empty() {
                    cur_y += (8.0 * s).round() as i32;
                }
                for fline in &guide_footer_lines {
                    let fm = self.fonts.measure_text(
                        fline,
                        footer_style,
                        None,
                        Wrap::None,
                        Ellipsize::None,
                    );
                    self.fonts.draw_text(
                        &mut pm_mut,
                        fline,
                        spot_pad_x as f32,
                        cur_y as f32 - fm.visual_top_offset,
                        None,
                        TextAlign::Left,
                        Wrap::None,
                        Ellipsize::None,
                        footer_style,
                        TextEffect::None,
                    );
                    cur_y += guide_line_h;
                }
            }
        } else if has_spot {
            let spot_top = pill_h + spot_gap;
            let mut cur_x = spot_pad_x;
            if let Some(thumb) = spot_thumb {
                let thumb_y = spot_top + (spot_h - thumb_h) / 2;
                let (tw, th) = (thumb_w.max(1) as u32, thumb_h.max(1) as u32);
                // Kept between builds: the card is redrawn at every metre walked.
                let cached = image_gen_id
                    .and_then(|gid| self.guide_resized_cache.get(&(gid, tw, th)).map(Arc::clone));
                let fitted = cached.or_else(|| {
                    let pm = Arc::new(resize_premultiplied(thumb, tw, th)?);
                    if let Some(gid) = image_gen_id {
                        self.guide_resized_cache.insert((gid, tw, th), Arc::clone(&pm));
                    }
                    Some(pm)
                });
                if let Some(fitted) = fitted {
                    pixmap.draw_pixmap(
                        cur_x,
                        thumb_y,
                        (*fitted).as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
                cur_x += thumb_w + thumb_gap;
            }
            if !spot_lines.is_empty() {
                let block_h = (spot_lines.len() as i32) * guide_line_h;
                let desc_y = spot_top + spot_pad_y.max((spot_h - block_h) / 2);
                let mut pm_mut = pixmap.as_mut();
                for (idx, line) in spot_lines.iter().enumerate() {
                    let lm = self.fonts.measure_text(
                        line,
                        desc_style,
                        None,
                        Wrap::None,
                        Ellipsize::None,
                    );
                    self.fonts.draw_text(
                        &mut pm_mut,
                        line,
                        cur_x as f32,
                        (desc_y + (idx as i32) * guide_line_h) as f32 - lm.visual_top_offset,
                        None,
                        TextAlign::Left,
                        Wrap::None,
                        Ellipsize::None,
                        desc_style,
                        TextEffect::None,
                    );
                }
            }
        }

        let title_y = text_top + ((title_h.max(tag_h) - title_h) / 2).max(0);
        if target_locked {
            draw_padlock_glyph(
                &mut pixmap,
                text_x as f32 + lock_w as f32 * 0.5,
                title_y as f32 + title_h as f32 * 0.5,
                lock_sz,
                LOCKED_TARGET_GOLD,
                LOCKED_TARGET_DARK,
                None,
            );
        }

        // Pill text overlay (drawn last on Layer 1)
        let mut pm_mut = pixmap.as_mut();
        if !clean_title.is_empty() {
            self.fonts.draw_text(
                &mut pm_mut,
                &clean_title,
                (text_x + lock_reserve) as f32,
                title_y as f32 - title_metrics.visual_top_offset,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                title_style,
                TextEffect::None,
            );
        }
        if !floor_tag.is_empty() {
            let tw_actual = tag_metrics.width;
            let th_actual = tag_metrics.visual_height.max(tag_px * 0.72);
            let tx = tag_x as f32 + (tag_w as f32 - tw_actual) * 0.5;
            let ty = tag_y as f32 + (tag_h as f32 - th_actual) * 0.5 - tag_metrics.visual_top_offset;
            self.fonts.draw_text(
                &mut pm_mut,
                floor_tag,
                tx,
                ty,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                tag_style,
                TextEffect::None,
            );
        }
        if !clean_sub.is_empty() {
            let sub_y = text_top + title_h.max(tag_h) + line_gap;
            self.fonts.draw_text(
                &mut pm_mut,
                &clean_sub,
                text_x as f32,
                sub_y as f32 - sub_metrics.visual_top_offset,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                sub_style,
                TextEffect::None,
            );
        }

        let badge_xy = [pad_x, (pill_h - badge_px) / 2];
        self.card_builds += 1;
        Ok(CachedCard {
            pixmap: Arc::new(pixmap),
            badge_xy,
            badge_px: badge_px as u32,
            has_spot,
            guide_rect,
        })
    }

    pub fn render(&mut self, guidance: &NavGuidance, opts: &NavRenderOptions<'_>) -> HudResult<Pixmap> {
        let mut buf = Vec::new();
        let (w, h) = self.render_into(guidance, opts, &mut buf)?;
        let mut pm = Pixmap::new(w, h)
            .ok_or_else(|| HudError::Render(format!("failed to allocate output pixmap {w}x{h}")))?;
        pm.data_mut().copy_from_slice(&buf);
        Ok(pm)
    }

    pub fn render_into(
        &mut self,
        guidance: &NavGuidance,
        opts: &NavRenderOptions<'_>,
        out_pm_rgba: &mut Vec<u8>,
    ) -> HudResult<(u32, u32)> {
        self.render_into_with_video(guidance, opts, None, out_pm_rgba)
    }

    #[allow(clippy::too_many_lines)]
    pub fn render_into_with_video(
        &mut self,
        guidance: &NavGuidance,
        opts: &NavRenderOptions<'_>,
        guide_video: Option<&GuideVideoHudState>,
        out_pm_rgba: &mut Vec<u8>,
    ) -> HudResult<(u32, u32)> {
        let t_start = Instant::now();
        self.last_video_hit_targets.clear();
        self.last_video_interactive_rect = None;
        self.last_video_seek_track = None;
        if !opts.scale.is_finite() {
            return Err(HudError::InvalidBuffer(format!(
                "HUD scale must be finite, got {}",
                opts.scale
            )));
        }

        let eff_lang = opts
            .lang
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(get_language);

        let eff_delta = opts
            .delta_deg
            .or(guidance.delta_deg)
            .filter(|d| d.is_finite());
        let eff_dist = opts
            .distance_m
            .or_else(|| guidance.distance_opt_m())
            .filter(|d| d.is_finite())
            .map(|d| d.max(0.0));

        let s = opts.scale.clamp(RENDER_SCALE_MIN, RENDER_SCALE_MAX);
        let scale_q = (s * 100.0).round() as i32;
        let scale_f = scale_q as f32 / 100.0;

        let hold_clamped = if opts.hold_progress.is_finite() {
            opts.hold_progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hold_q = (hold_clamped * 20.0).round() as u8;

        let resolved = resolve_texts_and_mode(
            guidance,
            &eff_lang,
            opts.hotkey_label,
            opts.guide_hotkey_label,
            eff_dist,
            self.label_resolver.as_ref(),
        );

        let base_state_palette = resolved.palette;
        let mut title_text = resolved.title;
        let mut subtitle_text = resolved.subtitle;
        let floor_tag = resolved.floor_tag;
        let mut palette = resolved.palette;
        let mut expanded = resolved.expanded;
        let dist_int = resolved.dist_int;
        let spot_desc = resolved.description;

        if !opts.flash_text.is_empty() {
            subtitle_text = opts.flash_text.to_owned();
            expanded = true;
            palette = opts.flash_kind;
        }
        if opts.edit_mode {
            subtitle_text = if !opts.edit_hint.is_empty() {
                opts.edit_hint.to_owned()
            } else {
                t_lang("hud.edit.hint", Some(&eff_lang), &[("size", ""), ("hotkey", "")])
            };
            expanded = true;
            palette = HudPalette::Edit;
            if guidance.target.is_none() {
                title_text = t_lang("hud.edit.title", Some(&eff_lang), &[]);
            }
        }

        let target = guidance.target.as_ref();
        let has_target =
            target.is_some() && !matches!(guidance.state, NavState::Lost | NavState::Idle);
        let target_locked = guidance.is_single_pin_locked && !opts.edit_mode && has_target;
        let show_guide = opts.guide_open && has_target;
        let show_spot = guidance.show_spot_card && target.is_some() && !show_guide;

        let mut spot_thumb: Option<Arc<Pixmap>> = None;
        let mut guide_media: Option<GuideMedia> = None;
        let mut thumb_token: Option<(bool, u64)> = None;

        if let Some(t) = target {
            if show_spot {
                let img_key = if !t.image_url.is_empty() {
                    t.image_url.clone()
                } else {
                    format!("pin:{}", t.id)
                };
                let mut cache = self
                    .image_cache
                    .lock()
                    .expect("nav hud image cache lock poisoned");
                if let Some(bytes) = opts.spot_image {
                    cache.put_thumbnail_bytes(&img_key, bytes);
                }
                if let Some((pm, gen_id)) = cache.get_thumb(&img_key) {
                    spot_thumb = Some(pm);
                    thumb_token = Some((false, gen_id));
                }
            } else if show_guide && !t.image_url.is_empty() {
                let mut cache = self
                    .image_cache
                    .lock()
                    .expect("nav hud image cache lock poisoned");
                if let Some((media, gen_id)) = cache.get_guide(&t.image_url) {
                    guide_media = Some(media);
                    thumb_token = Some((true, gen_id));
                }
            }
        }

        let mut guide_placeholder = String::new();
        let mut guide_footer = String::new();
        let mut guide_loading = false;
        let video_active = show_guide && guide_video.is_some_and(|v| v.active);
        let video_available = show_guide && guide_video.is_some_and(|v| v.available_on_pin);
        let reserve_video_box = video_active;
        let eff_guide_zoomed = show_guide && opts.guide_zoomed;
        if show_guide && let Some(t) = target {
            guide_loading = guide_media.is_none()
                && !t.image_url.is_empty()
                && (opts.guide_status == "loading" || opts.guide_status.is_empty());
            if t.description.is_empty() && guide_media.is_none() && !video_active {
                let source = [("source", guide_source_name(&t.id, opts.map_provider, &eff_lang))];
                if opts.guide_status == "error" {
                    guide_placeholder = t_lang("hud.guide.image_failed", Some(&eff_lang), &source);
                } else if guide_loading {
                    guide_placeholder = t_lang("hud.guide.loading", Some(&eff_lang), &source);
                } else {
                    guide_placeholder = t_lang("hud.guide.empty", Some(&eff_lang), &source);
                }
            }
            if video_active {
                let next_hk = if opts.guide_next_hotkey_label.is_empty() {
                    "Alt+N"
                } else {
                    opts.guide_next_hotkey_label
                };
                let guide_hk = if opts.guide_hotkey_label.is_empty() {
                    "Alt+H"
                } else {
                    opts.guide_hotkey_label
                };
                guide_footer = t_lang(
                    "hud.guide.video_hint",
                    Some(&eff_lang),
                    &[("next", next_hk), ("hotkey", guide_hk)],
                );
            } else {
                if !opts.guide_hotkey_label.is_empty() {
                    guide_footer =
                        if opts.guide_zoom_mode == GuideZoomMode::Cycle && !eff_guide_zoomed {
                            t_lang(
                                "hud.guide.zoom_hint",
                                Some(&eff_lang),
                                &[("hotkey", opts.guide_hotkey_label)],
                            )
                        } else {
                            t_lang(
                                "hud.guide.close_hint",
                                Some(&eff_lang),
                                &[("hotkey", opts.guide_hotkey_label)],
                            )
                        };
                }
                // Several community suggestions: render suggestion tip and Alt+H hint on separate
                // lines so long tips never truncate the close/zoom hotkey hint.
                if let Some((index, total)) = opts.guide_suggestion
                    && total > 1
                    && !opts.guide_next_hotkey_label.is_empty()
                {
                    let hint = t_lang(
                        "hud.guide.suggestion_hint",
                        Some(&eff_lang),
                        &[
                            ("index", &index.to_string()),
                            ("total", &total.to_string()),
                            ("hotkey", opts.guide_next_hotkey_label),
                        ],
                    );
                    guide_footer = if guide_footer.is_empty() {
                        hint
                    } else {
                        format!("{hint}\n{guide_footer}")
                    };
                }
            }
        }

        let san_guide_w = opts
            .max_guide_w
            .filter(|&w| w > 0)
            .map(|w| w.min(MAX_GUIDE_DIM_CLAMP));
        let san_guide_h = opts
            .max_guide_h
            .filter(|&h| h > 0)
            .map(|h| h.min(MAX_GUIDE_DIM_CLAMP));
        let spot_desc_eff = if show_spot || show_guide {
            spot_desc.clone()
        } else {
            String::new()
        };

        let card_key = CardKey {
            title_text: title_text.clone(),
            dist_int,
            floor_tag: floor_tag.clone(),
            state: nav_state_code(guidance.state),
            expanded,
            lang: eff_lang.clone(),
            scale_q,
            subtitle_text: subtitle_text.clone(),
            hold_q,
            show_spot,
            thumb_token,
            spot_desc: spot_desc_eff.clone(),
            palette,
            target_locked,
            show_guide,
            guide_loading,
            reserve_video_box,
            guide_placeholder: guide_placeholder.clone(),
            guide_footer: guide_footer.clone(),
            eff_guide_zoomed,
            max_guide_w: san_guide_w,
            max_guide_h: san_guide_h,
        };

        let image_gen_id = thumb_token.map(|(_, gid)| gid);
        let (base_card, badge_xy, badge_px, has_spot, guide_rect, card_hit) =
            if let Some(hit) = self.card_cache.get(&card_key) {
                (
                    Arc::clone(&hit.pixmap),
                    hit.badge_xy,
                    hit.badge_px,
                    hit.has_spot,
                    hit.guide_rect,
                    true,
                )
            } else {
                let built = self.build_static_card(
                    &title_text,
                    &subtitle_text,
                    &floor_tag,
                    palette,
                    target_locked,
                    expanded,
                    scale_f,
                    hold_q as f32 / 20.0,
                    show_spot,
                    spot_thumb.as_deref(),
                    &spot_desc_eff,
                    show_guide,
                    guide_media.as_ref(),
                    &guide_placeholder,
                    guide_loading,
                    reserve_video_box,
                    &guide_footer,
                    eff_guide_zoomed,
                    san_guide_w,
                    san_guide_h,
                    image_gen_id,
                )?;
                let res = (
                    Arc::clone(&built.pixmap),
                    built.badge_xy,
                    built.badge_px,
                    built.has_spot,
                    built.guide_rect,
                    false,
                );
                self.insert_card_bounded(card_key, built);
                res
            };

        let radar = matches!(guidance.state, NavState::Tracking | NavState::Arrived)
            && eff_delta.is_some()
            && eff_dist.is_some_and(|d| d <= RADAR_RANGE_M);
        let badge_pal = if opts.edit_mode {
            HudPalette::Edit
        } else {
            base_state_palette
        };

        let w = base_card.width();
        let base_h = base_card.height();
        let vf_strip = opts.video_follow.filter(|vf| vf.active && !opts.edit_mode);
        let (vf_gap, vf_strip_h) = if vf_strip.is_some() {
            (
                (4.0 * scale_f).round().max(3.0) as u32,
                (26.0 * scale_f).round().max(22.0) as u32,
            )
        } else {
            (0, 0)
        };
        let h = base_h.saturating_add(vf_gap).saturating_add(vf_strip_h);
        out_pm_rgba.clear();
        out_pm_rgba.resize((w as usize) * (h as usize) * 4, 0);
        let base_len = base_card.data().len();
        out_pm_rgba[..base_len].copy_from_slice(base_card.data());
        let mut frame = PixmapMut::from_bytes(out_pm_rgba, w, h)
            .ok_or_else(|| HudError::InvalidBuffer("failed to wrap output RGBA buffer".into()))?;

        let mut lock_on = false;
        let mut behind = false;
        let mut angle_bucket = -1i32;
        let mut badge_hit = true;
        let mut radar_xy = None;

        if radar {
            let (rbase, rdot, [dx, dy]) = self.get_radar_parts(
                badge_pal,
                eff_delta.unwrap_or(0.0),
                eff_dist.unwrap_or(0.0),
                scale_f,
            )?;
            frame.draw_pixmap(
                badge_xy[0],
                badge_xy[1],
                (*rbase).as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            frame.draw_pixmap(
                badge_xy[0] + dx,
                badge_xy[1] + dy,
                (*rdot).as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            radar_xy = Some([dx, dy]);
        } else {
            let directional = matches!(
                guidance.state,
                NavState::Tracking | NavState::FloorMismatch | NavState::Arrived | NavState::Idle
            ) && eff_delta.is_some();
            lock_on = directional
                && !opts.edit_mode
                && guidance.state == NavState::Tracking
                && eff_delta.is_some_and(|d| d.abs() <= LOCK_ON_DEG);
            behind = directional
                && !opts.edit_mode
                && matches!(guidance.state, NavState::Tracking | NavState::FloorMismatch)
                && eff_delta.is_some_and(|d| d.abs() > BEHIND_DEG);
            let (badge, hit, bucket) = self.get_compass_badge(
                badge_pal,
                eff_delta,
                scale_f,
                directional,
                lock_on,
                behind,
            )?;
            badge_hit = hit;
            angle_bucket = bucket;
            frame.draw_pixmap(
                badge_xy[0],
                badge_xy[1],
                (*badge).as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }

        let mut eff_guide_animated = false;
        let mut eff_guide_frame_index = 0usize;
        let video_has_live_frame =
            video_active && guide_video.is_some_and(|v| v.frame.is_some());
        if show_guide
            && !video_has_live_frame
            && let Some([gx, gy, gw, gh]) = guide_rect
            && let Some(GuideMedia::Animated(anim)) = &guide_media
            && let Some((_, gid)) = thumb_token
        {
            self.ensure_anim_player(gid, anim);
            if let Some(player) = self.anim_player.as_mut() {
                if player.frame_index != opts.guide_frame_index {
                    player.seek_to(opts.guide_frame_index);
                }
                let canvas = &player.canvas;
                let gw_u = gw.max(1) as u32;
                let gh_u = gh.max(1) as u32;
                let cw = canvas.width().max(1);
                let ch = canvas.height().max(1);
                if cw == gw_u && ch == gh_u {
                    frame.draw_pixmap(
                        gx,
                        gy,
                        canvas.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                } else {
                    let paint = PixmapPaint {
                        quality: FilterQuality::Bilinear,
                        ..Default::default()
                    };
                    let sx = gw_u as f32 / cw as f32;
                    let sy = gh_u as f32 / ch as f32;
                    frame.draw_pixmap(
                        0,
                        0,
                        canvas.as_ref(),
                        &paint,
                        Transform::from_scale(sx, sy).post_translate(gx as f32, gy as f32),
                        None,
                    );
                }
                eff_guide_animated = true;
                eff_guide_frame_index = player.frame_index;
            }
        }

        if show_guide
            && let Some(vstate) = guide_video
            && (video_active || video_available)
        {
            self.draw_guide_video_overlay(
                &mut frame,
                guide_rect,
                vstate,
                scale_f,
                &eff_lang,
            );
        }

        if let Some(vf) = vf_strip {
            self.draw_video_follow_strip(
                &mut frame,
                w,
                base_h.saturating_add(vf_gap),
                vf_strip_h,
                vf,
                scale_f,
            );
        }

        self.last_frame_ns = t_start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.last_render_meta = HudRenderMeta {
            expanded,
            has_spot_card: has_spot,
            guide_open: show_guide,
            guide_zoomed: eff_guide_zoomed,
            video_seek_track: self.last_video_seek_track,
            guide_animated: eff_guide_animated,
            guide_frame_index: eff_guide_frame_index,
            card_cache_hit: card_hit,
            badge_cache_hit: badge_hit,
            badge_rect: [badge_xy[0], badge_xy[1], badge_px as i32, badge_px as i32],
            palette: if lock_on { HudPalette::LockOn } else { palette },
            lock_on,
            behind,
            radar,
            radar_xy,
            angle_bucket,
            lang: eff_lang,
            floor_tag,
            title: title_text,
            subtitle: subtitle_text,
        };

        Ok((w, h))
    }

    fn draw_video_follow_strip(
        &mut self,
        frame: &mut PixmapMut<'_>,
        card_w: u32,
        strip_y: u32,
        strip_h: u32,
        vf: &VideoFollowHudState,
        scale: f32,
    ) {
        let wf = card_w as f32;
        let yf = strip_y as f32;
        let hf = strip_h as f32;
        let radius = (8.0 * scale).clamp(6.0, 11.0);
        let accent = if vf.cooldown_s > 0 {
            [245, 217, 155, 248]
        } else if vf.paused {
            [251, 191, 36, 250]
        } else {
            [244, 114, 182, 250]
        };

        if let Some(bg) = build_rounded_rect_path(0.75, yf + 0.5, wf - 1.5, hf - 1.0, radius) {
            frame.fill_path(
                &bg,
                &make_paint([13, 17, 27, 224]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            frame.stroke_path(
                &bg,
                &make_paint([accent[0], accent[1], accent[2], 185]),
                &Stroke {
                    width: (1.1 * scale).max(1.0),
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }

        // Right-aligned hands-free buttons: [⏸/▶] [-5] [+5] (clickable while holding Alt).
        let pad_x = (6.0 * scale).round();
        let btn_gap = (3.0 * scale).round().max(2.0);
        let btn_h = (hf - 6.0 * scale).max(14.0);
        let btn_y = yf + (hf - btn_h) * 0.5;
        let btn_w = (22.0 * scale).round().max(18.0);
        let btn_r = (4.5 * scale).max(3.5);
        let btn_font = (9.5 * scale).clamp(8.5, 13.0);

        let buttons: [(&str, GuideVideoControlAction); 3] = [
            (
                if vf.paused { "▶" } else { "⏸" },
                GuideVideoControlAction::FollowPlayTogglePause,
            ),
            ("-5", GuideVideoControlAction::FollowPlaySeekDelta { delta_secs: -5 }),
            ("+5", GuideVideoControlAction::FollowPlaySeekDelta { delta_secs: 5 }),
        ];
        let total_btns_w = btn_w * 3.0 + btn_gap * 2.0;
        let mut bx = (wf - pad_x - total_btns_w).max(pad_x);
        for (lbl, act) in buttons {
            if let Some(bp) = build_rounded_rect_path(bx, btn_y, btn_w, btn_h, btn_r) {
                frame.fill_path(
                    &bp,
                    &make_paint([26, 33, 50, 235]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                frame.stroke_path(
                    &bp,
                    &make_paint([accent[0], accent[1], accent[2], 125]),
                    &Stroke {
                        width: (0.85 * scale).max(0.75),
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            let bstyle = TextStyle::new(btn_font, FontWeightRole::Bold, [238, 242, 250, 250])
                .with_line_height(btn_h);
            let bm = self
                .fonts
                .measure_text(lbl, bstyle, None, Wrap::None, Ellipsize::None);
            let ty = btn_y + (btn_h - bm.visual_height.max(btn_font * 0.72)) * 0.5
                - bm.visual_top_offset;
            let _ = self.fonts.draw_text(
                frame,
                lbl,
                bx,
                ty,
                Some(btn_w),
                TextAlign::Center,
                Wrap::None,
                Ellipsize::None,
                bstyle,
                TextEffect::None,
            );
            self.last_video_hit_targets.push((
                RectI32 {
                    x: bx.floor() as i32,
                    y: btn_y.floor() as i32,
                    width: btn_w.ceil() as i32,
                    height: btn_h.ceil() as i32,
                },
                act,
            ));
            bx += btn_w + btn_gap;
        }

        // Left status indicator dot + distance/state/underground/TP hint.
        let dot_r = (3.4 * scale).max(2.6);
        let dot_cx = pad_x + dot_r + 2.0 * scale;
        let dot_cy = yf + hf * 0.5;
        if let Some(dot) = PathBuilder::from_circle(dot_cx, dot_cy, dot_r) {
            frame.fill_path(
                &dot,
                &make_paint(accent),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let base_lbl = if vf.cooldown_s > 0 {
            format!("⏳ {}s", vf.cooldown_s)
        } else if vf.paused {
            match vf.distance_m {
                Some(d) => format!("⏸ {}m", d.round() as i32),
                None => "⏸".to_owned(),
            }
        } else {
            match vf.distance_m {
                Some(d) => format!("▶ {}m", d.round() as i32),
                None => "▶".to_owned(),
            }
        };
        let status_lbl = if !vf.tp_hint.is_empty() {
            format!("{base_lbl} ↗ {}", vf.tp_hint)
        } else if vf.is_underground {
            format!("{base_lbl} · UG")
        } else {
            base_lbl
        };
        let text_x = dot_cx + dot_r + 5.0 * scale;
        let text_max_w = (wf - pad_x - total_btns_w - 6.0 * scale - text_x).max(24.0);
        let fs = (10.5 * scale).clamp(9.5, 14.0);
        let tstyle = TextStyle::new(fs, FontWeightRole::Bold, accent).with_line_height(hf);
        let tm = self.fonts.measure_text(
            &status_lbl,
            tstyle,
            Some(text_max_w),
            Wrap::None,
            Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(1)),
        );
        let ty = yf + (hf - tm.visual_height.max(fs * 0.72)) * 0.5 - tm.visual_top_offset;
        let _ = self.fonts.draw_text(
            frame,
            &status_lbl,
            text_x,
            ty,
            Some(text_max_w),
            TextAlign::Left,
            Wrap::None,
            Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(1)),
            tstyle,
            TextEffect::None,
        );

        // Merge strip bounds into interactive rect so Alt+click works even when Guide Video is closed.
        let strip_rect = RectI32 {
            x: 0,
            y: strip_y as i32,
            width: card_w as i32,
            height: strip_h as i32,
        };
        self.last_video_interactive_rect = Some(match self.last_video_interactive_rect {
            Some(prev) => {
                let x0 = prev.x.min(strip_rect.x);
                let y0 = prev.y.min(strip_rect.y);
                let x1 = (prev.x + prev.width).max(strip_rect.x + strip_rect.width);
                let y1 = (prev.y + prev.height).max(strip_rect.y + strip_rect.height);
                RectI32 {
                    x: x0,
                    y: y0,
                    width: (x1 - x0).max(1),
                    height: (y1 - y0).max(1),
                }
            }
            None => strip_rect,
        });
    }

    fn draw_guide_video_overlay(
        &mut self,
        frame: &mut PixmapMut<'_>,
        guide_rect: Option<[i32; 4]>,
        video: &GuideVideoHudState,
        s: f32,
        lang: &str,
    ) {
        let fw = frame.width() as i32;
        let fh = frame.height() as i32;
        let btn_px = (10.5 * s).round().clamp(9.0, 16.0);
        let gold_style = TextStyle::new(btn_px, FontWeightRole::Bold, [245, 231, 196, 255]);
        let muted_style = TextStyle::new(
            (10.0 * s).round().clamp(8.5, 14.0),
            FontWeightRole::Regular,
            [196, 190, 178, 255],
        );

        if !video.active {
            if !video.available_on_pin {
                return;
            }
            let lbl = t_lang("hud.guide.video_btn_video", Some(lang), &[]);
            let lm = self
                .fonts
                .measure_text(&lbl, gold_style, None, Wrap::None, Ellipsize::None);
            let pad_x = (8.0 * s).round().max(5.0) as i32;
            let pill_h = (22.0 * s).round().clamp(18.0, 32.0) as i32;
            let pill_w = (lm.width.ceil() as i32 + pad_x * 2).max((58.0 * s).round() as i32);
            let margin = (6.0 * s).round().max(4.0) as i32;
            let (px, py) = if let Some([gx, gy, gw, gh]) = guide_rect {
                (
                    (gx + gw - pill_w - margin).clamp(0, (fw - pill_w).max(0)),
                    (gy + gh - pill_h - margin).clamp(0, (fh - pill_h).max(0)),
                )
            } else {
                (
                    (fw - pill_w - margin * 2).max(0),
                    (fh - pill_h - margin * 2).max(0),
                )
            };
            if let Some(p) = build_rounded_rect_path(
                px as f32 + 0.5,
                py as f32 + 0.5,
                (pill_w - 1).max(2) as f32,
                (pill_h - 1).max(2) as f32,
                (pill_h as f32 * 0.45).min(10.0),
            ) {
                frame.fill_path(
                    &p,
                    &make_paint([18, 22, 32, 234]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                frame.stroke_path(
                    &p,
                    &make_paint([223, 196, 140, 225]),
                    &Stroke {
                        width: (1.1 * s).max(1.0),
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            let th = lm.visual_height.max(btn_px * 0.72);
            let tx = px as f32 + (pill_w as f32 - lm.width) * 0.5;
            let ty = py as f32 + (pill_h as f32 - th) * 0.5 - lm.visual_top_offset;
            self.fonts.draw_text(
                frame,
                &lbl,
                tx,
                ty,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                gold_style,
                TextEffect::None,
            );
            let r = RectI32 {
                x: px,
                y: py,
                width: pill_w,
                height: pill_h,
            };
            self.last_video_hit_targets
                .push((r, GuideVideoControlAction::SwitchToVideo));
            self.last_video_interactive_rect = Some(r);
            return;
        }

        let Some([gx, gy, gw, gh]) = guide_rect else {
            return;
        };
        if gw < 60 || gh < 48 {
            return;
        }

        // 1. Live decoded video frame (letterboxed inside guide_rect). While loading/buffering,
        // keep the official image guide underneath visible so there is zero black flicker.
        if let Some(vpm) = video.frame.as_ref() {
            if let Some(bg) = build_rounded_rect_path(
                gx as f32,
                gy as f32,
                gw as f32,
                gh as f32,
                (6.0 * s).clamp(3.0, 10.0),
            ) {
                frame.fill_path(
                    &bg,
                    &make_paint([14, 17, 24, 248]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            let vw = vpm.width().max(1) as f32;
            let vh = vpm.height().max(1) as f32;
            let fit = (gw as f32 / vw).min(gh as f32 / vh);
            let dw = (vw * fit).max(1.0);
            let dh = (vh * fit).max(1.0);
            let dx = gx as f32 + (gw as f32 - dw) * 0.5;
            let dy = gy as f32 + (gh as f32 - dh) * 0.5;
            let paint = PixmapPaint {
                quality: FilterQuality::Bilinear,
                ..Default::default()
            };
            frame.draw_pixmap(
                0,
                0,
                Pixmap::as_ref(vpm),
                &paint,
                Transform::from_scale(dw / vw, dh / vh).post_translate(dx, dy),
                None,
            );
        }

        // 2. Top-left compact provider / loading / ad status pill.
        let prov = if video.provider_label.trim().is_empty() {
            "Video"
        } else {
            video.provider_label.trim()
        };
        let (pill_text, pill_color) = if video.ad_playing {
            (
                format!("{prov} · {}", t_lang("hud.guide.video_ad", Some(lang), &[])),
                [246, 224, 180, 255],
            )
        } else if video.loading || video.frame.is_none() {
            (
                format!(
                    "{prov} · {}",
                    t_lang("hud.guide.video_loading", Some(lang), &[])
                ),
                [232, 236, 244, 255],
            )
        } else {
            (prov.to_owned(), [223, 196, 140, 240])
        };
        let badge_style = TextStyle::new(
            (10.0 * s).round().clamp(8.5, 14.0),
            FontWeightRole::Bold,
            pill_color,
        );
        let bm = self
            .fonts
            .measure_text(&pill_text, badge_style, None, Wrap::None, Ellipsize::None);
        let bp_pad = (6.0 * s).round().max(4.0) as i32;
        let bp_h = (18.0 * s).round().clamp(15.0, 26.0) as i32;
        let bp_w = (bm.width.ceil() as i32 + bp_pad * 2 + (8.0 * s).round() as i32)
            .min((gw - bp_pad * 2).max(24));
        let bp_x = gx + bp_pad;
        let bp_y = gy + bp_pad;
        if let Some(p) = build_rounded_rect_path(
            bp_x as f32,
            bp_y as f32,
            bp_w as f32,
            bp_h as f32,
            (bp_h as f32 * 0.45).min(8.0),
        ) {
            frame.fill_path(
                &p,
                &make_paint([14, 17, 24, 205]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            frame.stroke_path(
                &p,
                &make_paint([211, 188, 142, 115]),
                &Stroke {
                    width: 1.0,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
        // Tiny play dot inside provider pill.
        let tri_cx = bp_x as f32 + (7.0 * s).max(5.0);
        let tri_cy = bp_y as f32 + bp_h as f32 * 0.5;
        let tri_r = (3.2 * s).clamp(2.5, 5.0);
        if let Some(tri) = build_polygon_path(&[
            (tri_cx - tri_r * 0.5, tri_cy - tri_r),
            (tri_cx + tri_r, tri_cy),
            (tri_cx - tri_r * 0.5, tri_cy + tri_r),
        ]) {
            frame.fill_path(
                &tri,
                &make_paint(pill_color),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let bth = bm.visual_height.max(10.0 * s * 0.72);
        let max_pill_text_w = (bp_w as f32 - 16.0 * s).max(16.0);
        let pill_display = self
            .fonts
            .truncate_line(&pill_text, badge_style, max_pill_text_w);
        self.fonts.draw_text(
            frame,
            &pill_display,
            bp_x as f32 + (13.0 * s).max(9.0),
            bp_y as f32 + (bp_h as f32 - bth) * 0.5 - bm.visual_top_offset,
            None,
            TextAlign::Left,
            Wrap::None,
            Ellipsize::None,
            badge_style,
            TextEffect::None,
        );

        // 3. Bottom interactive control bar (clickable while holding Alt in-game): a seek bar over
        // the whole width, the buttons below it.
        let seek_h = (15.0 * s).round().clamp(13.0, 24.0) as i32;
        let btn_row_h = (24.0 * s).round().clamp(20.0, 38.0) as i32;
        let bar_h = seek_h + btn_row_h;
        let bar_x = gx;
        let bar_w = gw;
        let bar_y = gy + gh - bar_h;
        if let Some(bar_bg) = build_rounded_rect_path(
            bar_x as f32,
            bar_y as f32,
            bar_w as f32,
            bar_h as f32,
            (4.0 * s).clamp(2.0, 6.0),
        ) {
            frame.fill_path(
                &bar_bg,
                &make_paint([14, 17, 24, 224]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let bar_range = video.bar_range_s();
        let dragging = video.seek_hold.is_some_and(|h| h.until.is_none());
        let thumb_r = (4.6 * s).clamp(4.0, 8.0) * if dragging { 1.3 } else { 1.0 };
        let track_h = (3.0 * s).clamp(2.5, 5.0);
        let track_inset = (9.0 * s).clamp(8.0, 14.0);
        let track_x0 = bar_x as f32 + track_inset;
        let track_w = (bar_w as f32 - track_inset * 2.0).max(1.0);
        let track_cy = bar_y as f32 + seek_h as f32 * 0.5 + 0.5;
        let mut fill_rounded = |x: f32, y: f32, w: f32, h: f32, color: [u8; 4]| {
            if let Some(p) = build_rounded_rect_path(x, y, w, h, h * 0.5) {
                frame.fill_path(
                    &p,
                    &make_paint(color),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        };
        let track_y = track_cy - track_h * 0.5;
        fill_rounded(track_x0, track_y, track_w, track_h, [211, 188, 142, 72]);
        if let Some((from_s, to_s)) = bar_range.filter(|_| !video.ad_playing) {
            let frac = ((video.current_time_s - from_s) / (to_s - from_s)).clamp(0.0, 1.0) as f32;
            let thumb_x = track_x0 + track_w * frac;
            fill_rounded(track_x0, track_y, (track_w * frac).max(track_h), track_h, [223, 196, 140, 245]);
            for (r, color) in [(thumb_r + 1.2, [14, 17, 24, 255]), (thumb_r, [245, 231, 196, 255])] {
                fill_rounded(thumb_x - r, track_cy - r, r * 2.0, r * 2.0, color);
            }
            self.last_video_seek_track = Some(GuideSeekTrack {
                hit: RectI32 {
                    x: bar_x,
                    y: bar_y,
                    width: bar_w,
                    height: seek_h,
                },
                x0: track_x0.round() as i32,
                width: (track_w.round() as i32).max(1),
                from_ms: (from_s * 1000.0) as u32,
                duration_ms: ((to_s - from_s) * 1000.0) as u32,
            });
        }

        let pad = (4.0 * s).round().max(3.0) as i32;
        let gap = (3.0 * s).round().max(2.0) as i32;
        let btn_h = (btn_row_h - pad).max(14);
        let btn_y = bar_y + seek_h;
        let btn_r = (4.0 * s).clamp(3.0, 6.0);

        let draw_btn_box = |pm: &mut PixmapMut<'_>, x: i32, y: i32, w: i32, h: i32, gold: bool| {
            if let Some(p) = build_rounded_rect_path(
                x as f32 + 0.5,
                y as f32 + 0.5,
                (w - 1).max(2) as f32,
                (h - 1).max(2) as f32,
                btn_r,
            ) {
                pm.fill_path(
                    &p,
                    &make_paint(if gold {
                        [46, 42, 32, 232]
                    } else {
                        [32, 38, 52, 224]
                    }),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                pm.stroke_path(
                    &p,
                    &make_paint(if gold {
                        [223, 196, 140, 210]
                    } else {
                        [211, 188, 142, 92]
                    }),
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        };

        let mut cursor_x = bar_x + pad;

        // Button 1: Play / Pause (vector glyph)
        let sq_w = btn_h.max((20.0 * s).round() as i32);
        draw_btn_box(frame, cursor_x, btn_y, sq_w, btn_h, false);
        let cx = cursor_x as f32 + sq_w as f32 * 0.5;
        let cy = btn_y as f32 + btn_h as f32 * 0.5;
        let gr = (btn_h as f32 * 0.28).max(3.0);
        if video.paused {
            if let Some(tri) = build_polygon_path(&[
                (cx - gr * 0.65, cy - gr),
                (cx + gr * 0.95, cy),
                (cx - gr * 0.65, cy + gr),
            ]) {
                frame.fill_path(
                    &tri,
                    &make_paint([245, 231, 196, 255]),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        } else {
            let bw = (gr * 0.55).max(1.8);
            let bh = gr * 1.9;
            for ox in [-gr * 0.55, gr * 0.55] {
                if let Some(bar) =
                    build_rounded_rect_path(cx + ox - bw * 0.5, cy - bh * 0.5, bw, bh, 0.8)
                {
                    frame.fill_path(
                        &bar,
                        &make_paint([245, 231, 196, 255]),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            }
        }
        self.last_video_hit_targets.push((
            RectI32 {
                x: cursor_x,
                y: btn_y,
                width: sq_w,
                height: btn_h,
            },
            GuideVideoControlAction::PlayPause,
        ));
        cursor_x += sq_w + gap;

        // Buttons 1b & 1c: Quick seek -5s / +5s
        let jump_px = (9.5 * s).clamp(8.5, 16.0);
        let jump_style = TextStyle {
            size_px: jump_px,
            color: [226, 232, 240, 245],
            ..gold_style
        };
        for (lbl, delta_secs) in [("-5", -5), ("+5", 5)] {
            let jm = self
                .fonts
                .measure_text(lbl, jump_style, None, Wrap::None, Ellipsize::None);
            let jw = (jm.width.ceil() as i32 + (7.0 * s).round() as i32).max(sq_w);
            draw_btn_box(frame, cursor_x, btn_y, jw, btn_h, false);
            let th = jm.visual_height.max(jump_px * 0.72);
            self.fonts.draw_text(
                frame,
                lbl,
                cursor_x as f32 + (jw as f32 - jm.width) * 0.5,
                btn_y as f32 + (btn_h as f32 - th) * 0.5 - jm.visual_top_offset,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                jump_style,
                TextEffect::None,
            );
            self.last_video_hit_targets.push((
                RectI32 {
                    x: cursor_x,
                    y: btn_y,
                    width: jw,
                    height: btn_h,
                },
                GuideVideoControlAction::SeekDelta { delta_secs },
            ));
            cursor_x += jw + gap;
        }

        // Button 2: Restart at pin ?t= (vector rewind loop)
        draw_btn_box(frame, cursor_x, btn_y, sq_w, btn_h, false);
        let rcx = cursor_x as f32 + sq_w as f32 * 0.5;
        let rcy = btn_y as f32 + btn_h as f32 * 0.5;
        let rr = (btn_h as f32 * 0.27).max(3.0);
        let mut arc_pb = PathBuilder::new();
        for step in 0..=14 {
            let ang = (-40.0f32 + step as f32 * 20.0).to_radians();
            let ax = rcx + rr * ang.cos();
            let ay = rcy + rr * ang.sin();
            if step == 0 {
                arc_pb.move_to(ax, ay);
            } else {
                arc_pb.line_to(ax, ay);
            }
        }
        if let Some(arc_p) = arc_pb.finish() {
            frame.stroke_path(
                &arc_p,
                &make_paint([226, 232, 240, 245]),
                &Stroke {
                    width: (1.4 * s).clamp(1.2, 2.2),
                    line_cap: LineCap::Round,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
        let ah_x = rcx + rr * (-40.0f32).to_radians().cos();
        let ah_y = rcy + rr * (-40.0f32).to_radians().sin();
        if let Some(ah) = build_polygon_path(&[
            (ah_x + 0.5, ah_y - 2.6),
            (ah_x - 3.2, ah_y - 0.6),
            (ah_x + 1.4, ah_y + 1.8),
        ]) {
            frame.fill_path(
                &ah,
                &make_paint([226, 232, 240, 245]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        self.last_video_hit_targets.push((
            RectI32 {
                x: cursor_x,
                y: btn_y,
                width: sq_w,
                height: btn_h,
            },
            GuideVideoControlAction::RestartTimestamp,
        ));
        cursor_x += sq_w + gap;

        // Button 3: Mute / Unmute (vector speaker)
        draw_btn_box(frame, cursor_x, btn_y, sq_w, btn_h, false);
        let scx = cursor_x as f32 + sq_w as f32 * 0.44;
        let scy = btn_y as f32 + btn_h as f32 * 0.5;
        let sr = (btn_h as f32 * 0.26).max(3.0);
        let spk_col = if video.muted {
            [232, 168, 92, 245]
        } else {
            [110, 231, 183, 255]
        };
        if let Some(cone) = build_polygon_path(&[
            (scx - sr * 1.0, scy - sr * 0.48),
            (scx - sr * 0.35, scy - sr * 0.48),
            (scx + sr * 0.35, scy - sr * 1.05),
            (scx + sr * 0.35, scy + sr * 1.05),
            (scx - sr * 0.35, scy + sr * 0.48),
            (scx - sr * 1.0, scy + sr * 0.48),
        ]) {
            frame.fill_path(
                &cone,
                &make_paint(spk_col),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        let mut spk_pb = PathBuilder::new();
        if video.muted {
            spk_pb.move_to(scx + sr * 0.72, scy - sr * 0.55);
            spk_pb.line_to(scx + sr * 1.48, scy + sr * 0.55);
            spk_pb.move_to(scx + sr * 1.48, scy - sr * 0.55);
            spk_pb.line_to(scx + sr * 0.72, scy + sr * 0.55);
        } else {
            spk_pb.move_to(scx + sr * 0.85, scy - sr * 0.55);
            spk_pb.quad_to(scx + sr * 1.35, scy, scx + sr * 0.85, scy + sr * 0.55);
        }
        if let Some(sp) = spk_pb.finish() {
            frame.stroke_path(
                &sp,
                &make_paint(spk_col),
                &Stroke {
                    width: (1.3 * s).clamp(1.1, 2.0),
                    line_cap: LineCap::Round,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
        self.last_video_hit_targets.push((
            RectI32 {
                x: cursor_x,
                y: btn_y,
                width: sq_w,
                height: btn_h,
            },
            GuideVideoControlAction::ToggleMute,
        ));
        cursor_x += sq_w + gap;

        // Right-aligned buttons: [Open External ↗] then [Images]
        let mut right_x = bar_x + bar_w - pad;

        // Button Right 1: Open in Browser (vector diagonal arrow)
        right_x -= sq_w;
        if right_x > cursor_x {
            draw_btn_box(frame, right_x, btn_y, sq_w, btn_h, false);
            let ecx = right_x as f32 + sq_w as f32 * 0.5;
            let ecy = btn_y as f32 + btn_h as f32 * 0.5;
            let er = (btn_h as f32 * 0.25).max(3.0);
            let mut ext_pb = PathBuilder::new();
            ext_pb.move_to(ecx - er * 0.8, ecy + er * 0.8);
            ext_pb.line_to(ecx + er * 0.8, ecy - er * 0.8);
            ext_pb.move_to(ecx - er * 0.1, ecy - er * 0.8);
            ext_pb.line_to(ecx + er * 0.8, ecy - er * 0.8);
            ext_pb.line_to(ecx + er * 0.8, ecy + er * 0.1);
            if let Some(ep) = ext_pb.finish() {
                frame.stroke_path(
                    &ep,
                    &make_paint([226, 232, 240, 245]),
                    &Stroke {
                        width: (1.4 * s).clamp(1.2, 2.2),
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            self.last_video_hit_targets.push((
                RectI32 {
                    x: right_x,
                    y: btn_y,
                    width: sq_w,
                    height: btn_h,
                },
                GuideVideoControlAction::OpenExternal,
            ));
            right_x -= gap;
        }

        // Button Right 2: Switch to Official Image Guide
        let img_lbl = t_lang("hud.guide.video_btn_image", Some(lang), &[]);
        let im = self
            .fonts
            .measure_text(&img_lbl, gold_style, None, Wrap::None, Ellipsize::None);
        let img_bw = (im.width.ceil() as i32 + (10.0 * s).round() as i32).max(sq_w);
        right_x -= img_bw;
        if right_x > cursor_x {
            draw_btn_box(frame, right_x, btn_y, img_bw, btn_h, true);
            let th = im.visual_height.max(btn_px * 0.72);
            self.fonts.draw_text(
                frame,
                &img_lbl,
                right_x as f32 + (img_bw as f32 - im.width) * 0.5,
                btn_y as f32 + (btn_h as f32 - th) * 0.5 - im.visual_top_offset,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                gold_style,
                TextEffect::None,
            );
            self.last_video_hit_targets.push((
                RectI32 {
                    x: right_x,
                    y: btn_y,
                    width: img_bw,
                    height: btn_h,
                },
                GuideVideoControlAction::SwitchToImage,
            ));
            right_x -= gap;
        }

        // Button Right 3: Playback speed badge (0.75× / 1× / 1.5× / 2×)
        let eff_rate = video.effective_rate_x100();
        let rate_lbl = format_guide_video_rate_badge(eff_rate);
        let rate_is_non_default = eff_rate != 100;
        let rate_style = if rate_is_non_default {
            gold_style
        } else {
            TextStyle {
                size_px: btn_px,
                color: [226, 232, 240, 245],
                ..gold_style
            }
        };
        let rm = self
            .fonts
            .measure_text(rate_lbl, rate_style, None, Wrap::None, Ellipsize::None);
        let rate_bw = (rm.width.ceil() as i32 + (8.0 * s).round() as i32).max(sq_w);
        right_x -= rate_bw;
        if right_x > cursor_x {
            draw_btn_box(frame, right_x, btn_y, rate_bw, btn_h, rate_is_non_default);
            let th = rm.visual_height.max(btn_px * 0.72);
            self.fonts.draw_text(
                frame,
                rate_lbl,
                right_x as f32 + (rate_bw as f32 - rm.width) * 0.5,
                btn_y as f32 + (btn_h as f32 - th) * 0.5 - rm.visual_top_offset,
                None,
                TextAlign::Left,
                Wrap::None,
                Ellipsize::None,
                rate_style,
                TextEffect::None,
            );
            self.last_video_hit_targets.push((
                RectI32 {
                    x: right_x,
                    y: btn_y,
                    width: rate_bw,
                    height: btn_h,
                },
                GuideVideoControlAction::CyclePlaybackRate,
            ));
            right_x -= gap;
        }

        // Middle time readout (if space remains)
        let avail_time_w = right_x - cursor_x - gap;
        if avail_time_w >= (34.0 * s).round() as i32 {
            let time_txt = if let Some((from_s, to_s)) = bar_range {
                format!(
                    "{} / {}",
                    format_mm_ss((video.current_time_s - from_s).min(to_s - from_s)),
                    format_mm_ss(to_s - from_s)
                )
            } else if video.current_time_s > 0.0 {
                format_mm_ss(video.current_time_s)
            } else {
                String::new()
            };
            if !time_txt.is_empty() {
                let tm = self
                    .fonts
                    .measure_text(&time_txt, muted_style, None, Wrap::None, Ellipsize::None);
                if tm.width.ceil() as i32 <= avail_time_w {
                    let th = tm.visual_height.max(10.0 * s * 0.72);
                    self.fonts.draw_text(
                        frame,
                        &time_txt,
                        cursor_x as f32 + (avail_time_w as f32 - tm.width) * 0.5,
                        btn_y as f32 + (btn_h as f32 - th) * 0.5 - tm.visual_top_offset,
                        None,
                        TextAlign::Left,
                        Wrap::None,
                        Ellipsize::None,
                        muted_style,
                        TextEffect::None,
                    );
                }
            }
        }

        self.last_video_interactive_rect = Some(RectI32 {
            x: bar_x,
            y: bar_y,
            width: bar_w,
            height: bar_h,
        });
    }
}

// ---------------------------------------------------------------------------
// Positioning & Normalization Pure Functions
// ---------------------------------------------------------------------------

pub fn norm_position_mode(mode: Option<&str>) -> PositionMode {
    mode.map(PositionMode::from_str_lossy).unwrap_or_default()
}

pub fn norm_guide_zoom_mode(mode: Option<&str>) -> GuideZoomMode {
    mode.map(GuideZoomMode::from_str_lossy).unwrap_or_default()
}

pub fn norm_custom_pos(pos: Option<[f64; 2]>) -> Option<[f64; 2]> {
    let [fx, fy] = pos?;
    if !fx.is_finite() || !fy.is_finite() {
        return None;
    }
    Some([fx.clamp(0.0, 0.98), fy.clamp(0.0, 0.98)])
}

pub fn compute_hud_position(
    hud_w: i32,
    hud_h: i32,
    window_rect: Option<RectI32>,
    position_mode: PositionMode,
    gamepad_mode: bool,
    work_area: Option<(i32, i32, i32, i32)>,
    custom_pos: Option<[f64; 2]>,
) -> (i32, i32) {
    let hw = hud_w.max(1);
    let hh = hud_h.max(1);

    let (win_left, win_top, win_w, win_h) = match window_rect {
        Some(r) if r.width > 200 && r.height > 200 => (r.x, r.y, r.width, r.height),
        _ => {
            let (sw, sh) = WindowFinder::get_screen_dimensions();
            (0, 0, if sw > 0 { sw } else { 1920 }, if sh > 0 { sh } else { 1080 })
        }
    };

    let (wa_left, wa_top, wa_right, wa_bottom) = match work_area {
        Some((l, t, r, b)) if r > l && b > t => (l, t, r, b),
        _ => crate::layered::query_monitor_work_area(win_left + win_w / 2, win_top + win_h / 2),
    };

    let cpos = norm_custom_pos(custom_pos);
    let mode = if position_mode == PositionMode::Custom && cpos.is_none() {
        PositionMode::UnderMinimap
    } else {
        position_mode
    };

    let (raw_x, raw_y) = match mode {
        PositionMode::TopCenter => (
            win_left as f64 + (win_w - hw) as f64 * 0.5,
            win_top as f64 + (win_h as f64 * 0.028).round().max(18.0),
        ),
        PositionMode::BottomCenter => (
            win_left as f64 + (win_w - hw) as f64 * 0.5,
            win_top as f64 + (win_h as f64) * 0.80 - hh as f64,
        ),
        PositionMode::Custom => {
            let [fx, fy] = cpos.expect("checked above");
            (
                win_left as f64 + fx * win_w as f64,
                win_top as f64 + fy * win_h as f64,
            )
        }
        PositionMode::RightOfMinimap | PositionMode::UnderMinimap => {
            if let Ok(layout) = compute_ui_layout(win_w as u32, win_h as u32, gamepad_mode) {
                let mm = layout.minimap_rect;
                let gap = (10.0 * layout.scale_ui).round().max(8.0);
                if mode == PositionMode::RightOfMinimap {
                    (
                        win_left as f64 + (mm.x + mm.width) as f64 + gap,
                        win_top as f64 + mm.y as f64 + (mm.height as f64 * 0.08).round().max(0.0),
                    )
                } else {
                    let mm_cx = win_left as f64 + mm.x as f64 + mm.width as f64 * 0.5;
                    (
                        mm_cx - hw as f64 * 0.5,
                        win_top as f64 + (mm.y + mm.height) as f64 + gap,
                    )
                }
            } else {
                (win_left as f64 + 16.0, win_top as f64 + 16.0)
            }
        }
    };

    let margin = 8;
    let min_x = wa_left + margin;
    let max_x = (wa_right - hw - margin).max(min_x);
    let min_y = wa_top + margin;
    let max_y = (wa_bottom - hh - margin).max(min_y);

    let clamped_x = (raw_x.round() as i32).clamp(min_x, max_x);
    let clamped_y = (raw_y.round() as i32).clamp(min_y, max_y);
    (clamped_x, clamped_y)
}

pub fn finish_drag_to_custom(
    hud_rect: RectI32,
    win_rect: Option<RectI32>,
    screen_dims: (i32, i32),
) -> Option<[f64; 2]> {
    let (wl, wt, ww, wh) = match win_rect {
        Some(r) if r.width > 200 && r.height > 200 => (r.x, r.y, r.width, r.height),
        _ => (0, 0, screen_dims.0.max(1), screen_dims.1.max(1)),
    };
    let fx = (hud_rect.x - wl) as f64 / ww.max(1) as f64;
    let fy = (hud_rect.y - wt) as f64 / wh.max(1) as f64;
    norm_custom_pos(Some([fx, fy]))
}

// ---------------------------------------------------------------------------
// NavMiniHud (Win32 Layered Window Host Wrapper)
// ---------------------------------------------------------------------------

pub type PositionChangedCallback = Arc<dyn Fn(PositionMode, Option<[f64; 2]>) + Send + Sync>;
pub type ScaleChangedCallback = Arc<dyn Fn(f64) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct NavHudConfig {
    pub position_mode: PositionMode,
    pub custom_pos: Option<[f64; 2]>,
    /// Player's own size on top of the window scale (`0.8..=2.0`).
    pub user_scale: f64,
    pub gamepad_mode: bool,
    pub lang: Option<String>,
    pub hotkey_label: String,
    pub guide_hotkey_label: String,
    pub layout_hotkey_label: String,
    pub capture_visible: bool,
    pub guide_zoom_mode: GuideZoomMode,
    pub screen_offset: (i32, i32),
}

impl Default for NavHudConfig {
    fn default() -> Self {
        Self {
            position_mode: PositionMode::UnderMinimap,
            custom_pos: None,
            user_scale: 1.0,
            gamepad_mode: false,
            lang: None,
            hotkey_label: "Alt+F".to_owned(),
            guide_hotkey_label: String::new(),
            layout_hotkey_label: String::new(),
            capture_visible: false,
            guide_zoom_mode: GuideZoomMode::Cycle,
            screen_offset: (0, 0),
        }
    }
}

#[derive(Debug, Clone)]
struct FlashState {
    text: String,
    kind: HudPalette,
    expires_at: Instant,
}

/// The latest [`NavMiniHud::flash`] call (no flash for a clear). It stays after the window lets
/// the flash expire, so off-screen rendering can time the flash on its own clock.
#[derive(Debug, Clone, Default)]
struct FlashRequest {
    seq: u64,
    flash: Option<(String, HudPalette, f64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VisualKey {
    Radar(i32, i32),
    Needle(i32),
}

#[derive(Debug, Clone, PartialEq)]
struct UploadedSig {
    state_version: u64,
    visual_key: VisualKey,
    dist_round: Option<i32>,
    win_rect: Option<RectI32>,
    work_area: Option<(i32, i32, i32, i32)>,
    pos_mode: PositionMode,
    custom_pos: Option<[f64; 2]>,
    gamepad_mode: bool,
    dragging: bool,
    guide_open: bool,
    guide_zoomed: bool,
    guide_zoom_mode: GuideZoomMode,
    guide_frame_index: usize,
    guide_video_sig: (bool, bool, u64, u64, bool, bool, bool, bool, u16, i32, i32),
    video_follow_sig: (bool, bool, u8, Option<i32>, bool, String),
}

struct NavHudShared {
    position_mode: PositionMode,
    custom_pos: Option<[f64; 2]>,
    user_scale: f64,
    gamepad_mode: bool,
    lang: Option<String>,
    hotkey_label: String,
    guide_hotkey_label: String,
    layout_hotkey_label: String,
    window_rect: Option<RectI32>,
    work_area: Option<(i32, i32, i32, i32)>,
    guidance: Option<NavGuidance>,
    hold_progress: f32,
    spot_image: Option<Arc<Vec<u8>>>,
    user_enabled: bool,
    want_visible: bool,
    state_version: u64,
    force_invalidate: bool,
    guide_open: bool,
    guide_zoomed: bool,
    guide_zoom_mode: GuideZoomMode,
    guide_status: String,
    /// `(pin_id, index, total)` of the community guide suggestion currently shown.
    guide_suggestion: Option<(String, usize, usize)>,
    guide_next_hotkey_label: String,
    map_provider: String,
    guide_video: GuideVideoHudState,
    video_follow: VideoFollowHudState,
    on_guide_video_action: Option<GuideVideoActionCallback>,
    flash: Option<FlashState>,
    flash_request: FlashRequest,
    edit_mode: bool,
    edit_started: Instant,
    auto_fade_enabled: bool,
    closed: bool,
    on_position_changed: Option<PositionChangedCallback>,
    on_scale_changed: Option<ScaleChangedCallback>,
    label_resolver: Option<LabelResolver>,
    resolver_version: u64,
    last_render_meta: HudRenderMeta,
    render_stats: HudRenderStats,
    render_seq: u64,
    video_pacing: VideoPacing,
    hide_ack_seq: u64,
}

/// Distance and arrow angle for one HUD frame at `now_s`, smoothed the same way by the window and
/// by off-screen rendering. Returns `(distance_m, delta_deg)`.
fn smooth_hud_motion(
    smoother: &mut SpringAngleSmoother,
    distance_smoother: &mut ScalarSmoother,
    guidance: &NavGuidance,
    now_s: f64,
) -> (Option<f64>, Option<f64>) {
    let raw_dist = guidance.distance_opt_m();
    let dist = if raw_dist.is_none() {
        None
    } else {
        distance_smoother.update_at(raw_dist, now_s)
    };
    let delta = if guidance.delta_deg.is_some()
        && matches!(
            guidance.state,
            NavState::Tracking | NavState::FloorMismatch | NavState::Arrived | NavState::Idle
        ) {
        smoother.set_distance(dist);
        smoother.set_target(guidance.delta_deg);
        smoother.step_at(now_s)
    } else {
        smoother.reset();
        None
    };
    (dist, delta)
}

fn edit_hint_text(lang: Option<&str>, user_scale: f64, layout_hotkey: &str) -> String {
    let size = format!("{:.0}%", user_scale * 100.0);
    t_lang("hud.edit.hint", lang, &[("size", &size), ("hotkey", layout_hotkey)])
}

/// HUD scale and guide-image limits `(scale, max_w, max_h)` for the game window, or for `screen`
/// (width, height) when the window is unknown or tiny.
fn hud_scale_and_guide_limits(
    win_rect: Option<RectI32>,
    screen: (i32, i32),
    user_scale: f64,
) -> (f32, u32, u32) {
    let (sw, sh) = screen;
    let win_w = match win_rect {
        Some(r) if r.width > 200 => r.width,
        _ => {
            if sw > 0 {
                sw
            } else {
                1920
            }
        }
    };
    let win_h = match win_rect {
        Some(r) if r.height > 200 => r.height,
        _ => {
            if sh > 0 {
                sh
            } else {
                1080
            }
        }
    };
    let scale = crate::layered::compute_dpi_scale(win_h, 1080.0, 0.85, 1.6)
        * clamp_nav_hud_scale(user_scale) as f32;
    let max_guide_w = ((win_w as f64 * 0.70) as u32).max(340);
    // The pill, notes and hints around the picture need up to `GUIDE_TEXT_H`; an enlarged card
    // shrinks the picture so all of it still fits in the window.
    const GUIDE_TEXT_H: f64 = 285.0;
    const GUIDE_PICTURE_MIN_H: f64 = 120.0;
    let around_picture = GUIDE_TEXT_H * f64::from(scale);
    let max_guide_h = (win_h as f64 * 0.60)
        .min(win_h as f64 - around_picture)
        .max(GUIDE_PICTURE_MIN_H) as u32;
    (scale, max_guide_w, max_guide_h)
}

/// An overlay frame (Mini-HUD or Radar) drawn without its window: premultiplied RGBA placed at
/// `(x, y)` in the coordinates of the game window rectangle the overlay was given.
#[derive(Debug, Clone, PartialEq)]
pub struct HudOffscreenFrame {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// Whole-HUD opacity, as the window shows it when the cursor is not over it.
    pub alpha: u8,
    /// The flash line drawn in this frame, if any.
    pub flash: Option<String>,
    /// Which flash call `flash` came from, so the same line shown twice in a row can be told
    /// apart.
    pub flash_id: Option<u64>,
}

/// What the Mini-HUD shows, copied out of its shared state for one off-screen frame.
struct OffscreenInputs {
    visible: bool,
    guidance: Option<NavGuidance>,
    win_rect: Option<RectI32>,
    work_area: Option<(i32, i32, i32, i32)>,
    pos_mode: PositionMode,
    custom_pos: Option<[f64; 2]>,
    user_scale: f64,
    gamepad_mode: bool,
    lang: Option<String>,
    hotkey_label: String,
    guide_label: String,
    layout_label: String,
    hold_progress: f32,
    spot_image: Option<Arc<Vec<u8>>>,
    flash_request: FlashRequest,
    guide_open: bool,
    guide_zoomed: bool,
    guide_zoom_mode: GuideZoomMode,
    guide_status: String,
    guide_suggestion: Option<(String, usize, usize)>,
    guide_next_label: String,
    map_provider: String,
    edit_mode: bool,
    video_follow: VideoFollowHudState,
    label_resolver: (Option<LabelResolver>, u64),
}

/// Draws the Mini-HUD on a caller's clock instead of the window's timer, so `gh-sim` can burn it
/// into replayed video. A flash lasts its own duration on that clock: a replay that runs slower or
/// faster than the game still shows it for as long as the game did. Get one from
/// [`NavMiniHud::offscreen`].
pub struct NavHudOffscreen {
    renderer: NavHudRenderer,
    smoother: SpringAngleSmoother,
    distance_smoother: ScalarSmoother,
    /// Clock time the springs were last stepped to.
    last_motion_s: Option<f64>,
    last_target_id: Option<String>,
    applied_resolver_version: u64,
    seen_flash_seq: u64,
    /// The flash being shown: text, palette, and the clock time it ends.
    flash: Option<(String, HudPalette, f64)>,
    frame_pm_rgba: Vec<u8>,
}

/// Longest spring step the off-screen HUD takes in one go.
const OFFSCREEN_MOTION_STEP_S: f64 = 1.0 / 60.0;
/// Most time the off-screen HUD steps through after a gap (the springs clamp longer steps).
const OFFSCREEN_MOTION_CATCH_UP_S: f64 = 0.25;

impl NavHudOffscreen {
    /// The compass needle angle drawn last, in degrees; `None` when no needle showed.
    pub fn needle_deg(&self) -> Option<f64> {
        self.smoother.value()
    }

    fn new(image_cache: Arc<Mutex<NavHudImageCache>>) -> Self {
        Self {
            renderer: NavHudRenderer::with_image_cache(image_cache),
            smoother: SpringAngleSmoother::default(),
            distance_smoother: ScalarSmoother::default(),
            last_motion_s: None,
            last_target_id: None,
            applied_resolver_version: 0,
            seen_flash_seq: 0,
            flash: None,
            frame_pm_rgba: Vec::new(),
        }
    }

    /// Follows the HUD's flash on this clock: a new flash call starts (or clears) the flash at
    /// `now_s`, and the flash then ends after its own duration.
    fn track_flash(&mut self, request: &FlashRequest, now_s: f64) -> Option<(String, HudPalette)> {
        if request.seq != self.seen_flash_seq {
            self.seen_flash_seq = request.seq;
            self.flash = request
                .flash
                .as_ref()
                .map(|(text, kind, dur_s)| (text.clone(), *kind, now_s + dur_s));
        }
        if self.flash.as_ref().is_some_and(|(_, _, until)| now_s >= *until) {
            self.flash = None;
        }
        self.flash.as_ref().map(|(text, kind, _)| (text.clone(), *kind))
    }

    fn render(
        &mut self,
        s: OffscreenInputs,
        now_s: f64,
        screen: (i32, i32),
    ) -> Option<HudOffscreenFrame> {
        let (resolver, resolver_version) = s.label_resolver;
        if resolver_version != self.applied_resolver_version {
            self.renderer.set_label_resolver(resolver);
            self.applied_resolver_version = resolver_version;
        }
        let flash = self.track_flash(&s.flash_request, now_s);

        if !s.edit_mode && (!s.visible || s.guidance.is_none()) {
            return None;
        }
        let guidance = match s.guidance {
            Some(g) if s.visible || !s.edit_mode => g,
            _ => NavGuidance::default(),
        };

        let mut guide_zoomed = s.guide_zoomed;
        let target_id = guidance.target.as_ref().map(|t| t.id.clone());
        if target_id != self.last_target_id {
            self.distance_smoother.reset();
            self.last_target_id = target_id;
            guide_zoomed = false;
        }

        // The window steps its springs at least every RENDER_TICK_MS; one long step per slower
        // caller frame makes the needle lurch in uneven jumps, so step in short pieces instead.
        let mut t = self
            .last_motion_s
            .map_or(now_s, |prev| prev.max(now_s - OFFSCREEN_MOTION_CATCH_UP_S));
        let (smoothed_dist, smoothed_delta) = loop {
            t = (t + OFFSCREEN_MOTION_STEP_S).min(now_s);
            let motion = smooth_hud_motion(
                &mut self.smoother,
                &mut self.distance_smoother,
                &guidance,
                t,
            );
            if t >= now_s {
                break motion;
            }
        };
        self.last_motion_s = Some(now_s);
        let (scale, max_guide_w, max_guide_h) = hud_scale_and_guide_limits(s.win_rect, screen, s.user_scale);
        let edit_hint = if s.edit_mode {
            edit_hint_text(s.lang.as_deref(), s.user_scale, &s.layout_label)
        } else {
            String::new()
        };

        let opts = NavRenderOptions {
            delta_deg: smoothed_delta,
            lang: s.lang.as_deref(),
            scale,
            hotkey_label: &s.hotkey_label,
            hold_progress: s.hold_progress,
            spot_image: s.spot_image.as_deref().map(|v| v.as_slice()),
            distance_m: smoothed_dist,
            guide_hotkey_label: &s.guide_label,
            guide_open: s.guide_open,
            guide_zoomed,
            guide_zoom_mode: s.guide_zoom_mode,
            max_guide_w: Some(max_guide_w),
            max_guide_h: Some(max_guide_h),
            guide_status: &s.guide_status,
            guide_frame_index: 0,
            guide_suggestion: guide_suggestion_for_target(s.guide_suggestion.as_ref(), &guidance),
            guide_next_hotkey_label: &s.guide_next_label,
            map_provider: &s.map_provider,
            flash_text: flash.as_ref().map(|(text, _)| text.as_str()).unwrap_or(""),
            flash_kind: flash.as_ref().map(|(_, kind)| *kind).unwrap_or(HudPalette::Info),
            edit_mode: s.edit_mode,
            edit_hint: &edit_hint,
            video_follow: s.video_follow.active.then_some(&s.video_follow),
        };
        let (w, h) = self
            .renderer
            .render_into(&guidance, &opts, &mut self.frame_pm_rgba)
            .ok()?;
        let (x, y) = compute_hud_position(
            w as i32,
            h as i32,
            s.win_rect,
            s.pos_mode,
            s.gamepad_mode,
            s.work_area,
            s.custom_pos,
        );
        Some(HudOffscreenFrame {
            x,
            y,
            width: w,
            height: h,
            rgba: self.frame_pm_rgba.clone(),
            alpha: HOVER_FADE_FULL_ALPHA,
            flash_id: flash.as_ref().map(|_| self.seen_flash_seq),
            flash: flash.map(|(text, _)| text),
        })
    }
}

struct CachedNavSnapshot {
    want_visible: bool,
    guidance: Option<NavGuidance>,
    window_rect: Option<RectI32>,
    work_area: Option<(i32, i32, i32, i32)>,
    position_mode: PositionMode,
    custom_pos: Option<[f64; 2]>,
    user_scale: f64,
    gamepad_mode: bool,
    lang: Option<String>,
    hotkey_label: String,
    guide_label: String,
    layout_label: String,
    hold_progress: f32,
    spot_image: Option<Arc<Vec<u8>>>,
    state_version: u64,
    flash: Option<FlashState>,
    guide_open: bool,
    guide_zoomed: bool,
    guide_zoom_mode: GuideZoomMode,
    guide_status: String,
    guide_suggestion: Option<(String, usize, usize)>,
    guide_next_label: String,
    map_provider: String,
    guide_video: GuideVideoHudState,
    video_follow: VideoFollowHudState,
    edit_mode: bool,
}

/// A seek bar drag in progress; dropping it ends its worker thread.
struct ScrubDrag {
    track: GuideSeekTrack,
    session_id: u64,
    ms: u32,
    tx: mpsc::Sender<(u32, bool)>,
}

struct NavHandler {
    shared: Arc<Mutex<NavHudShared>>,
    render_cv: Arc<Condvar>,
    update_coalescer: Arc<UiCoalescer>,
    renderer: NavHudRenderer,
    smoother: SpringAngleSmoother,
    distance_smoother: ScalarSmoother,
    last_target_id: Option<String>,
    render_timer_interval_ms: u32,
    cached_snap: Option<CachedNavSnapshot>,
    cached_state_ver: u64,
    last_uploaded_sig: Option<UploadedSig>,
    applied_resolver_version: u64,
    anim_guide_gen: Option<u64>,
    anim_frame_index: usize,
    anim_next_due: Instant,
    anim_timer_active: bool,
    video_hit_targets: Vec<(RectI32, GuideVideoControlAction)>,
    video_seek_track: Option<GuideSeekTrack>,
    scrub: Option<ScrubDrag>,
    video_paint_pending: Arc<AtomicBool>,
    last_video_paint: Option<Instant>,
    frame_pm_rgba: Vec<u8>,
    origin: Instant,
    user_scale_unsaved: bool,
    /// `(start_w, start_h, start_scale)` captured on the first `on_sizing` event of a drag.
    resize_anchor: Option<(i32, i32, f64)>,
    last_presented_size: Option<(i32, i32)>,
}

impl NavHandler {
    fn set_render_timer(&mut self, ctx: &LayeredWindowCtx<'_>, interval_ms: u32) {
        if self.render_timer_interval_ms == interval_ms {
            return;
        }
        if interval_ms == 0 {
            ctx.kill_timer(TIMER_RENDER);
        } else {
            ctx.set_timer(TIMER_RENDER, interval_ms);
        }
        self.render_timer_interval_ms = interval_ms;
    }

    /// Milliseconds left in which the next video picture is expected to paint everything.
    fn video_pace_left_ms(&self) -> Option<u32> {
        let left = VIDEO_PACE.checked_sub(self.last_video_paint?.elapsed())?;
        Some(left.as_millis() as u32 + 1)
    }

    fn handle_coalesced_update(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        if let Some(wait_ms) = self.video_pace_left_ms() {
            ctx.set_timer(TIMER_ID_COALESCE_FLUSH, wait_ms);
            return;
        }
        match self.update_coalescer.begin_paint() {
            CoalesceAction::DeferMs(ms) => {
                ctx.set_timer(TIMER_ID_COALESCE_FLUSH, ms);
            }
            CoalesceAction::Paint => {
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.render_tick(ctx, true);
            }
        }
    }

    fn clear_video_controls(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        ctx.set_interactive_rect(None);
        self.video_hit_targets.clear();
        self.video_seek_track = None;
        if self.scrub.take().is_some() {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.guide_video.seek_hold = None;
        }
    }

    fn begin_scrub(&mut self, ctx: &mut LayeredWindowCtx<'_>, track: GuideSeekTrack, x: i32) -> bool {
        let (session_id, cb) = {
            let g = self.shared.lock().expect("nav hud shared lock poisoned");
            (g.guide_video.session_id, g.on_guide_video_action.clone())
        };
        let Some(cb) = cb else {
            return false;
        };
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("GH_GuideVideoScrub".to_owned())
            .spawn(move || {
                run_scrub_worker(&rx, SCRUB_SEND_GAP, |ms, done| {
                    cb(GuideVideoControlAction::SeekTo { ms, done });
                });
            });
        if worker.is_err() {
            return false;
        }
        self.scrub = Some(ScrubDrag {
            track,
            session_id,
            ms: u32::MAX,
            tx,
        });
        self.scrub_to(ctx, x);
        true
    }

    fn scrub_to(&mut self, ctx: &mut LayeredWindowCtx<'_>, x: i32) {
        let Some(scrub) = self.scrub.as_mut() else {
            return;
        };
        let ms = scrub.track.ms_at(x);
        if ms == scrub.ms {
            return;
        }
        scrub.ms = ms;
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.guide_video.session_id == scrub.session_id {
                let target_s = f64::from(ms) / 1000.0;
                g.guide_video.current_time_s = target_s;
                g.guide_video.seek_hold = Some(SeekHold {
                    target_s,
                    until: None,
                });
                g.state_version += 1;
            }
        }
        let _ = scrub.tx.send((ms, false));
        self.render_tick(ctx, true);
    }

    fn stop_guide_anim(&mut self, ctx: &LayeredWindowCtx<'_>) {
        if self.anim_timer_active {
            ctx.kill_timer(TIMER_GUIDE_ANIM);
            self.anim_timer_active = false;
        }
        self.anim_guide_gen = None;
        self.anim_frame_index = 0;
        self.renderer.reset_anim_player();
    }

    fn arm_guide_anim_timer(&mut self, ctx: &LayeredWindowCtx<'_>, delay_ms: u32) {
        let clamped = delay_ms.clamp(10, MAX_ANIM_FRAME_DELAY_MS);
        ctx.set_timer(TIMER_GUIDE_ANIM, clamped);
        self.anim_timer_active = true;
    }

    fn sync_guide_anim(
        &mut self,
        ctx: &LayeredWindowCtx<'_>,
        now: Instant,
        guide_open: bool,
        guidance: &NavGuidance,
    ) -> usize {
        let anim_opt = if guide_open
            && let Some(target) = guidance.target.as_ref()
            && !matches!(guidance.state, NavState::Lost | NavState::Idle)
            && !target.image_url.is_empty()
        {
            let cache = self
                .renderer
                .image_cache
                .lock()
                .expect("nav hud image cache lock poisoned");
            cache.get_guide_anim(&target.image_url)
        } else {
            None
        };

        let Some((gid, anim)) = anim_opt else {
            self.stop_guide_anim(ctx);
            return 0;
        };

        if self.anim_guide_gen != Some(gid) {
            let first_delay_ms = self.renderer.ensure_anim_player(gid, &anim);
            self.anim_guide_gen = Some(gid);
            self.anim_frame_index = 0;
            self.anim_next_due = now + std::time::Duration::from_millis(u64::from(first_delay_ms));
            self.arm_guide_anim_timer(ctx, first_delay_ms);
            return 0;
        }

        let tolerance = std::time::Duration::from_millis(2);
        if now + tolerance >= self.anim_next_due {
            let overdue = now.saturating_duration_since(self.anim_next_due);
            if overdue > std::time::Duration::from_millis(300) {
                let (idx, d) = self.renderer.advance_anim_player(gid, &anim);
                self.anim_frame_index = idx;
                self.anim_next_due = now + std::time::Duration::from_millis(u64::from(d));
            } else {
                let mut next_delay_ms = anim.first_delay_ms;
                let mut steps = 0usize;
                while now + tolerance >= self.anim_next_due && steps < 2 {
                    let (idx, d) = self.renderer.advance_anim_player(gid, &anim);
                    self.anim_frame_index = idx;
                    next_delay_ms = d;
                    self.anim_next_due += std::time::Duration::from_millis(u64::from(d));
                    steps += 1;
                }
                if now + tolerance >= self.anim_next_due {
                    self.anim_next_due =
                        now + std::time::Duration::from_millis(u64::from(next_delay_ms));
                }
            }
            let remain_ms = self
                .anim_next_due
                .saturating_duration_since(now)
                .as_millis()
                .min(u128::from(MAX_ANIM_FRAME_DELAY_MS)) as u32;
            self.arm_guide_anim_timer(ctx, remain_ms);
        } else if !self.anim_timer_active {
            let remain_ms = self
                .anim_next_due
                .saturating_duration_since(now)
                .as_millis()
                .min(u128::from(MAX_ANIM_FRAME_DELAY_MS)) as u32;
            self.arm_guide_anim_timer(ctx, remain_ms);
        }

        self.anim_frame_index
    }

    fn flush_user_scale(&mut self, ctx: &LayeredWindowCtx<'_>) {
        ctx.kill_timer(TIMER_USER_SCALE_PERSIST);
        if !std::mem::take(&mut self.user_scale_unsaved) {
            return;
        }
        let (scale, cb) = {
            let g = self.shared.lock().expect("nav hud shared lock poisoned");
            (g.user_scale, g.on_scale_changed.clone())
        };
        if let Some(cb) = cb {
            let _ = thread::Builder::new()
                .name("GH_NavHudScaleCb".to_owned())
                .spawn(move || cb(scale));
        }
    }

    fn render_tick(&mut self, ctx: &mut LayeredWindowCtx<'_>, force: bool) {
        let now = Instant::now();
        let now_s = self.origin.elapsed().as_secs_f64();

        let (force_inv, resolver_update, refreshed) = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if let Some(fl) = &g.flash
                && now >= fl.expires_at
            {
                g.flash = None;
                g.state_version += 1;
            }
            if g.edit_mode && g.edit_started.elapsed().as_secs_f64() > EDIT_TIMEOUT_S {
                g.edit_mode = false;
                g.state_version += 1;
            }
            let force_inv = g.force_invalidate;
            g.force_invalidate = false;
            let res_upd = if g.resolver_version != self.applied_resolver_version {
                Some((g.label_resolver.clone(), g.resolver_version))
            } else {
                None
            };
            let need_snap = self.cached_snap.is_none() || g.state_version != self.cached_state_ver;
            let refreshed = if need_snap {
                Some(CachedNavSnapshot {
                    want_visible: g.want_visible && g.user_enabled,
                    guidance: g.guidance.clone(),
                    window_rect: g.window_rect,
                    work_area: g.work_area,
                    position_mode: g.position_mode,
                    custom_pos: g.custom_pos,
                    user_scale: g.user_scale,
                    gamepad_mode: g.gamepad_mode,
                    lang: g.lang.clone(),
                    hotkey_label: g.hotkey_label.clone(),
                    guide_label: g.guide_hotkey_label.clone(),
                    layout_label: g.layout_hotkey_label.clone(),
                    hold_progress: g.hold_progress,
                    spot_image: g.spot_image.clone(),
                    state_version: g.state_version,
                    flash: g.flash.clone(),
                    guide_open: g.guide_open,
                    guide_zoomed: g.guide_zoomed,
                    guide_zoom_mode: g.guide_zoom_mode,
                    guide_status: g.guide_status.clone(),
                    guide_suggestion: g.guide_suggestion.clone(),
                    guide_next_label: g.guide_next_hotkey_label.clone(),
                    map_provider: g.map_provider.clone(),
                    guide_video: g.guide_video.clone(),
                    video_follow: g.video_follow.clone(),
                    edit_mode: g.edit_mode,
                })
            } else {
                None
            };
            (force_inv, res_upd, refreshed)
        };

        if let Some((res, ver)) = resolver_update {
            self.renderer.set_label_resolver(res);
            self.applied_resolver_version = ver;
        }
        if let Some(next_snap) = refreshed {
            self.cached_state_ver = next_snap.state_version;
            self.cached_snap = Some(next_snap);
        }

        let mut snap = self.cached_snap.take().expect("cached_snap initialized");
        self.render_tick_with_snap(ctx, force, force_inv, &mut snap, now, now_s);
        self.cached_snap = Some(snap);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tick_with_snap(
        &mut self,
        ctx: &mut LayeredWindowCtx<'_>,
        force: bool,
        force_inv: bool,
        snap: &mut CachedNavSnapshot,
        now: Instant,
        now_s: f64,
    ) {
        if ctx.is_edit_mode() != snap.edit_mode {
            ctx.set_edit_mode(snap.edit_mode);
        }
        ctx.set_hover_fade_suppressed(snap.guide_open);

        if !snap.edit_mode && (!snap.want_visible || snap.guidance.is_none()) {
            self.clear_video_controls(ctx);
            if ctx.is_visible() {
                ctx.hide();
                self.last_uploaded_sig = None;
            }
            self.stop_guide_anim(ctx);
            self.set_render_timer(ctx, 0);
            return;
        }

        let fallback_guidance;
        let guidance: &NavGuidance = match snap.guidance.as_ref() {
            Some(g) if snap.want_visible || !snap.edit_mode => g,
            _ => {
                fallback_guidance = NavGuidance::default();
                &fallback_guidance
            }
        };

        let target_changed = guidance.target.as_ref().map(|t| t.id.as_str())
            != self.last_target_id.as_deref();
        if target_changed {
            self.distance_smoother.reset();
            self.last_target_id = guidance.target.as_ref().map(|t| t.id.clone());
            self.stop_guide_anim(ctx);
            if snap.guide_zoomed {
                let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
                g.guide_zoomed = false;
                g.state_version += 1;
                snap.state_version = g.state_version;
                snap.guide_zoomed = false;
                self.cached_state_ver = g.state_version;
            }
        }

        let (smoothed_dist, smoothed_delta) = smooth_hud_motion(
            &mut self.smoother,
            &mut self.distance_smoother,
            guidance,
            now_s,
        );

        let radar = smoothed_delta.is_some()
            && smoothed_dist.is_some_and(|d| d <= RADAR_RANGE_M)
            && matches!(guidance.state, NavState::Tracking | NavState::Arrived);
        let visual_key = if radar {
            VisualKey::Radar(
                smoothed_delta.unwrap_or(0.0).round() as i32,
                (smoothed_dist.unwrap_or(0.0) * 2.0).round() as i32,
            )
        } else {
            VisualKey::Needle(NavHudRenderer::quantize_angle_bucket(smoothed_delta))
        };

        let (scale, max_guide_w, max_guide_h) =
            hud_scale_and_guide_limits(
                snap.window_rect,
                WindowFinder::get_screen_dimensions(),
                snap.user_scale,
            );

        let guide_frame_index = self.sync_guide_anim(ctx, now, snap.guide_open, guidance);

        let sig = UploadedSig {
            state_version: snap.state_version,
            visual_key,
            dist_round: smoothed_dist.map(|d| d.round() as i32),
            win_rect: snap.window_rect,
            work_area: snap.work_area,
            pos_mode: snap.position_mode,
            custom_pos: snap.custom_pos,
            gamepad_mode: snap.gamepad_mode,
            dragging: ctx.is_dragging(),
            guide_open: snap.guide_open,
            guide_zoomed: snap.guide_zoomed,
            guide_zoom_mode: snap.guide_zoom_mode,
            guide_frame_index,
            guide_video_sig: snap.guide_video.sig(),
            video_follow_sig: snap.video_follow.sig(),
        };

        let smoothers_settled = self.smoother.is_settled()
            && (guidance.distance_opt_m().is_none() || self.distance_smoother.is_settled());
        // Host `TIMER_ID_HOVER_FADE` handles cursor hover-fade independently; `TIMER_RENDER`
        // stops completely once smoothers settle (zero idle render wakeups).
        let desired_timer_ms = if smoothers_settled && snap.flash.is_none() && !snap.edit_mode {
            0
        } else {
            RENDER_TICK_MS
        };

        if !force && !force_inv && ctx.is_visible() && self.last_uploaded_sig.as_ref() == Some(&sig)
        {
            self.set_render_timer(ctx, desired_timer_ms);
            return;
        }

        let edit_hint = if snap.edit_mode {
            edit_hint_text(snap.lang.as_deref(), snap.user_scale, &snap.layout_label)
        } else {
            String::new()
        };

        let opts = NavRenderOptions {
            delta_deg: smoothed_delta,
            lang: snap.lang.as_deref(),
            scale,
            hotkey_label: &snap.hotkey_label,
            hold_progress: snap.hold_progress,
            spot_image: snap.spot_image.as_deref().map(|v| v.as_slice()),
            distance_m: smoothed_dist,
            guide_hotkey_label: &snap.guide_label,
            guide_open: snap.guide_open,
            guide_zoomed: snap.guide_zoomed,
            guide_zoom_mode: snap.guide_zoom_mode,
            max_guide_w: Some(max_guide_w),
            max_guide_h: Some(max_guide_h),
            guide_status: &snap.guide_status,
            guide_frame_index,
            guide_suggestion: guide_suggestion_for_target(snap.guide_suggestion.as_ref(), guidance),
            guide_next_hotkey_label: &snap.guide_next_label,
            map_provider: &snap.map_provider,
            flash_text: snap.flash.as_ref().map(|f| f.text.as_str()).unwrap_or(""),
            flash_kind: snap.flash.as_ref().map(|f| f.kind).unwrap_or(HudPalette::Info),
            edit_mode: snap.edit_mode,
            edit_hint: &edit_hint,
            video_follow: snap.video_follow.active.then_some(&snap.video_follow),
        };

        let video_arg = if snap.guide_open
            && (snap.guide_video.active || snap.guide_video.available_on_pin)
        {
            Some(&snap.guide_video)
        } else {
            None
        };
        let Ok((w, h)) = self.renderer.render_into_with_video(
            guidance,
            &opts,
            video_arg,
            &mut self.frame_pm_rgba,
        ) else {
            self.set_render_timer(ctx, desired_timer_ms);
            return;
        };
        if snap.edit_mode {
            self.clear_video_controls(ctx);
        } else {
            self.video_hit_targets = self.renderer.last_video_hit_targets().to_vec();
            self.video_seek_track = self.renderer.last_meta().video_seek_track;
            ctx.set_interactive_rect(self.renderer.last_video_interactive_rect());
        }
        let (x, y) = compute_hud_position(
            w as i32,
            h as i32,
            snap.window_rect,
            snap.position_mode,
            snap.gamepad_mode,
            snap.work_area,
            snap.custom_pos,
        );
        let still_allowed = {
            let g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.edit_mode || (g.want_visible && g.user_enabled)
        };
        if !still_allowed {
            self.clear_video_controls(ctx);
            if ctx.is_visible() {
                ctx.hide();
                self.last_uploaded_sig = None;
            }
            self.stop_guide_anim(ctx);
            self.set_render_timer(ctx, 0);
            return;
        }
        if ctx
            .present_premultiplied_rgba(
                x,
                y,
                w as i32,
                h as i32,
                &self.frame_pm_rgba,
                HOVER_FADE_FULL_ALPHA,
                ctx.is_dragging(),
            )
            .is_ok()
        {
            self.last_uploaded_sig = Some(sig);
            self.last_presented_size = Some((w as i32, h as i32));
            let meta = self.renderer.last_meta().clone();
            let stats = self.renderer.stats();
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.last_render_meta = meta;
            g.render_stats = stats;
            g.render_seq = g.render_seq.wrapping_add(1);
            drop(g);
            self.render_cv.notify_all();
        }
        self.set_render_timer(ctx, desired_timer_ms);
    }
}

impl LayeredHandler for NavHandler {
    fn on_app_message(
        &mut self,
        ctx: &mut LayeredWindowCtx<'_>,
        msg: u32,
        _wparam: usize,
        _lparam: isize,
    ) -> Option<isize> {
        match msg {
            WM_APP_UPDATE => {
                self.handle_coalesced_update(ctx);
                Some(0)
            }
            WM_APP_VIDEO => {
                self.video_paint_pending.store(false, Ordering::Release);
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.update_coalescer.consume_immediate();
                self.last_video_paint = Some(Instant::now());
                self.render_tick(ctx, true);
                let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
                VideoPacing::push(&mut g.video_pacing.painted);
                Some(0)
            }
            WM_APP_EDIT => {
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.update_coalescer.consume_immediate();
                let edit = self
                    .shared
                    .lock()
                    .expect("nav hud shared lock poisoned")
                    .edit_mode;
                ctx.set_edit_mode(edit);
                self.render_tick(ctx, true);
                let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
                g.render_seq = g.render_seq.wrapping_add(1);
                drop(g);
                self.render_cv.notify_all();
                Some(0)
            }
            WM_APP_HIDE => {
                if ctx.is_edit_mode() {
                    let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
                    g.hide_ack_seq = g.hide_ack_seq.wrapping_add(1);
                    g.render_seq = g.render_seq.wrapping_add(1);
                    drop(g);
                    self.render_cv.notify_all();
                    return Some(0);
                }
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.update_coalescer.consume_immediate();
                self.set_render_timer(ctx, 0);
                self.stop_guide_anim(ctx);
                self.clear_video_controls(ctx);
                if ctx.is_visible() {
                    ctx.hide();
                }
                self.last_uploaded_sig = None;
                self.cached_snap = None;
                let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
                g.hide_ack_seq = g.hide_ack_seq.wrapping_add(1);
                g.render_seq = g.render_seq.wrapping_add(1);
                drop(g);
                self.render_cv.notify_all();
                Some(0)
            }
            WM_APP_CLOSE => {
                ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
                self.set_render_timer(ctx, 0);
                self.stop_guide_anim(ctx);
                // Post asynchronously so the host finishes releasing `&mut self` before destroying.
                let _ = ctx.post_message(crate::layered::WM_APP_HOST_CLOSE, 0, 0);
                Some(0)
            }
            _ => None,
        }
    }

    fn on_timer(&mut self, ctx: &mut LayeredWindowCtx<'_>, timer_id: usize) {
        if timer_id == TIMER_ID_COALESCE_FLUSH {
            ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
            self.handle_coalesced_update(ctx);
        } else if timer_id == TIMER_RENDER || timer_id == TIMER_GUIDE_ANIM {
            if self.video_pace_left_ms().is_none() {
                self.render_tick(ctx, false);
            }
        } else if timer_id == TIMER_USER_SCALE_PERSIST {
            self.flush_user_scale(ctx);
        }
    }

    /// Edit mode only: the wheel resizes the Mini-HUD together with its cards.
    fn on_wheel(&mut self, ctx: &mut LayeredWindowCtx<'_>, delta: i16, _ctrl_held: bool) {
        if delta == 0 {
            return;
        }
        let raw = (f64::from(delta) / 120.0).clamp(-3.0, 3.0);
        let notches = if raw.abs() < 0.25 { 0.25_f64.copysign(raw) } else { raw };
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.edit_started = Instant::now();
            let next = clamp_nav_hud_scale(g.user_scale + notches * USER_SCALE_WHEEL_STEP);
            if next == g.user_scale {
                return;
            }
            g.user_scale = next;
            g.state_version += 1;
        }
        self.user_scale_unsaved = true;
        ctx.set_timer(TIMER_USER_SCALE_PERSIST, USER_SCALE_PERSIST_DEBOUNCE_MS);
        self.render_tick(ctx, true);
    }

    fn on_moving(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        let _ = ctx.present_position(window_rect.x, window_rect.y, HOVER_FADE_FULL_ALPHA);
    }

    /// Edit mode only: dragging an edge or corner resizes the Mini-HUD (and its guide PNG)
    /// smoothly like the live Radar map, anchored to the drag's starting size and scale.
    fn on_sizing(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        if window_rect.width <= 0 || window_rect.height <= 0 {
            return;
        }
        let (start_w, start_h, start_scale) = *self.resize_anchor.get_or_insert_with(|| {
            let cur_scale = self
                .shared
                .lock()
                .expect("nav hud shared lock poisoned")
                .user_scale;
            let (pw, ph) = self
                .last_presented_size
                .unwrap_or((window_rect.width, window_rect.height));
            (pw.max(1), ph.max(1), cur_scale)
        });
        let rw = f64::from(window_rect.width) / f64::from(start_w);
        let rh = f64::from(window_rect.height) / f64::from(start_h);
        // Pick whichever axis moved further from 1.0 so edge and corner drags both feel natural.
        let ratio = if (rw - 1.0).abs() >= (rh - 1.0).abs() {
            rw
        } else {
            rh
        };
        let next = clamp_nav_hud_scale(start_scale * ratio);
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.edit_started = Instant::now();
            if (next - g.user_scale).abs() < f64::EPSILON {
                false
            } else {
                g.user_scale = next;
                g.state_version += 1;
                true
            }
        };
        if !changed {
            return;
        }
        self.user_scale_unsaved = true;
        ctx.set_timer(TIMER_USER_SCALE_PERSIST, USER_SCALE_PERSIST_DEBOUNCE_MS);
        self.render_tick(ctx, true);
    }

    fn on_drag_end(&mut self, ctx: &mut LayeredWindowCtx<'_>, window_rect: RectI32) {
        if self.resize_anchor.take().is_some() {
            self.flush_user_scale(ctx);
            self.render_tick(ctx, true);
            return;
        }
        // Resizable hosts report offset-free rects on both Windows and Linux.
        let screen_dims = WindowFinder::get_screen_dimensions();
        let (win_rect, cb) = {
            let g = self.shared.lock().expect("nav hud shared lock poisoned");
            (g.window_rect, g.on_position_changed.clone())
        };
        let pos = finish_drag_to_custom(window_rect, win_rect, screen_dims);
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.position_mode = PositionMode::Custom;
            g.custom_pos = pos;
            g.state_version += 1;
        }
        if let Some(cb) = cb {
            let _ = thread::Builder::new()
                .name("GH_NavHudPosCb".to_owned())
                .spawn(move || cb(PositionMode::Custom, pos));
        }
        self.render_tick(ctx, true);
    }

    fn on_client_click(&mut self, ctx: &mut LayeredWindowCtx<'_>, x: i32, y: i32) -> bool {
        if let Some(track) = self.video_seek_track.filter(|t| point_in_rect(x, y, t.hit)) {
            return self.begin_scrub(ctx, track, x);
        }
        let hit_action = self
            .video_hit_targets
            .iter()
            .find(|(r, _)| point_in_rect(x, y, *r))
            .map(|(_, act)| *act);
        let Some(action) = hit_action else {
            return false;
        };
        let cb = self
            .shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .on_guide_video_action
            .clone();
        if let Some(cb) = cb {
            let _ = thread::Builder::new()
                .name("GH_GuideVideoBtnCb".to_owned())
                .spawn(move || cb(action));
        }
        false
    }

    fn on_client_drag(&mut self, ctx: &mut LayeredWindowCtx<'_>, x: i32, _y: i32) {
        self.scrub_to(ctx, x);
    }

    fn on_client_drag_end(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        let Some(scrub) = self.scrub.take() else {
            return;
        };
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.guide_video.session_id == scrub.session_id {
                g.guide_video.jump_to(f64::from(scrub.ms) / 1000.0);
                g.state_version += 1;
            }
        }
        let _ = scrub.tx.send((scrub.ms, true));
        self.render_tick(ctx, true);
    }

    fn on_destroy(&mut self, ctx: &mut LayeredWindowCtx<'_>) {
        ctx.kill_timer(TIMER_ID_COALESCE_FLUSH);
        self.clear_video_controls(ctx);
        self.flush_user_scale(ctx);
        self.set_render_timer(ctx, 0);
        self.cached_snap = None;
        self.stop_guide_anim(ctx);
    }
}

/// Click-through, non-activating, per-pixel alpha Win32 layered Navigation Mini-HUD.
pub struct NavMiniHud {
    host: LayeredWindowHost,
    shared: Arc<Mutex<NavHudShared>>,
    render_cv: Arc<Condvar>,
    image_cache: Arc<Mutex<NavHudImageCache>>,
    update_coalescer: Arc<UiCoalescer>,
    video_paint_pending: Arc<AtomicBool>,
}

impl Default for NavMiniHud {
    fn default() -> Self {
        Self::new(NavHudConfig::default())
    }
}

impl NavMiniHud {
    pub fn new(config: NavHudConfig) -> Self {
        let host = LayeredWindowHost::new(LayeredWindowConfig {
            class_prefix: "GenshinHelperNavMiniHud",
            window_title: "GenshinHelperNavMiniHUD",
            thread_name: "GH_NavMiniHud",
            screen_offset: config.screen_offset,
            enable_wda: true,
            initial_capture_visible: config.capture_visible,
            wda_refresh_ms: WDA_REFRESH_MS,
            hover_fade_enabled: true,
            resizable: true,
            min_size: (160, 36),
            max_size: (1920, 1440),
            resize_border_px: 10,
            ..LayeredWindowConfig::default()
        });
        let shared = Arc::new(Mutex::new(NavHudShared {
            position_mode: config.position_mode,
            custom_pos: norm_custom_pos(config.custom_pos),
            user_scale: clamp_nav_hud_scale(config.user_scale),
            gamepad_mode: config.gamepad_mode,
            lang: config.lang,
            hotkey_label: if config.hotkey_label.is_empty() {
                "Alt+F".to_owned()
            } else {
                config.hotkey_label
            },
            guide_hotkey_label: config.guide_hotkey_label,
            layout_hotkey_label: config.layout_hotkey_label,
            window_rect: None,
            work_area: None,
            guidance: None,
            hold_progress: 0.0,
            spot_image: None,
            user_enabled: true,
            want_visible: false,
            state_version: 0,
            force_invalidate: false,
            guide_open: false,
            guide_zoomed: false,
            guide_zoom_mode: config.guide_zoom_mode,
            guide_status: String::new(),
            guide_suggestion: None,
            guide_next_hotkey_label: String::new(),
            map_provider: String::new(),
            guide_video: GuideVideoHudState::default(),
            video_follow: VideoFollowHudState::default(),
            on_guide_video_action: None,
            flash: None,
            flash_request: FlashRequest::default(),
            edit_mode: false,
            edit_started: Instant::now(),
            auto_fade_enabled: true,
            closed: false,
            on_position_changed: None,
            on_scale_changed: None,
            label_resolver: None,
            resolver_version: 0,
            last_render_meta: HudRenderMeta::default(),
            render_stats: HudRenderStats::default(),
            render_seq: 0,
            video_pacing: VideoPacing::default(),
            hide_ack_seq: 0,
        }));
        Self {
            host,
            shared,
            render_cv: Arc::new(Condvar::new()),
            image_cache: Arc::new(Mutex::new(NavHudImageCache::new())),
            update_coalescer: Arc::new(UiCoalescer::new(Duration::from_millis(RENDER_TICK_MS as u64))),
            video_paint_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    fn request_update(&self) -> bool {
        if self.host.raw_hwnd().is_none() {
            return false;
        }
        self.update_coalescer
            .request(|| self.host.post_message(WM_APP_UPDATE, 0, 0))
    }

    /// Paints now instead of waiting for the update pace: video pictures and clicks.
    fn request_video_paint(&self) {
        if self.host.raw_hwnd().is_some()
            && !self.video_paint_pending.swap(true, Ordering::AcqRel)
            && !self.host.post_message(WM_APP_VIDEO, 0, 0)
        {
            self.video_paint_pending.store(false, Ordering::Release);
        }
    }

    pub fn with_position_callback(self, cb: PositionChangedCallback) -> Self {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .on_position_changed = Some(cb);
        self
    }

    /// Called off the UI thread once the player stops turning the wheel over the HUD.
    pub fn with_scale_callback(self, cb: ScaleChangedCallback) -> Self {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .on_scale_changed = Some(cb);
        self
    }

    pub fn with_label_resolver(self, resolver: LabelResolver) -> Self {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.label_resolver = Some(resolver);
            g.resolver_version += 1;
        }
        self
    }

    pub fn set_label_resolver(&self, resolver: Option<LabelResolver>) {
        let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
        g.label_resolver = resolver;
        g.resolver_version += 1;
        g.force_invalidate = true;
        drop(g);
        let _ = self.request_update();
    }

    pub fn set_auto_fade_enabled(&self, enabled: bool) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.auto_fade_enabled = enabled;
            g.state_version += 1;
        }
        let _ = self.host.set_hover_fade_enabled(enabled);
    }

    pub fn is_auto_fade_enabled(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .auto_fade_enabled
    }

    pub fn set_combat_faded(&self, faded: bool) {
        let _ = self.host.set_combat_faded(faded);
    }

    pub fn is_combat_faded(&self) -> bool {
        self.host.combat_faded()
    }

    fn ensure_started(&self) -> Option<isize> {
        if self
            .shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .closed
        {
            return None;
        }
        let shared = Arc::clone(&self.shared);
        let render_cv = Arc::clone(&self.render_cv);
        let image_cache = Arc::clone(&self.image_cache);
        let update_coalescer = Arc::clone(&self.update_coalescer);
        let video_paint_pending = Arc::clone(&self.video_paint_pending);
        self.host.ensure_started(move || NavHandler {
            shared,
            render_cv,
            update_coalescer,
            renderer: NavHudRenderer::with_image_cache(image_cache),
            smoother: SpringAngleSmoother::default(),
            distance_smoother: ScalarSmoother::default(),
            last_target_id: None,
            render_timer_interval_ms: 0,
            cached_snap: None,
            cached_state_ver: u64::MAX,
            last_uploaded_sig: None,
            applied_resolver_version: 0,
            anim_guide_gen: None,
            anim_frame_index: 0,
            anim_next_due: Instant::now(),
            anim_timer_active: false,
            video_hit_targets: Vec::new(),
            video_seek_track: None,
            scrub: None,
            video_paint_pending: {
                // A picture posted to an earlier window may never have been painted.
                video_paint_pending.store(false, Ordering::Release);
                video_paint_pending
            },
            last_video_paint: None,
            frame_pm_rgba: Vec::new(),
            origin: Instant::now(),
            user_scale_unsaved: false,
            resize_anchor: None,
            last_presented_size: None,
        })
    }

    pub fn compute_hud_position(
        hud_w: i32,
        hud_h: i32,
        window_rect: Option<RectI32>,
        position_mode: PositionMode,
        gamepad_mode: bool,
        work_area: Option<(i32, i32, i32, i32)>,
        custom_pos: Option<[f64; 2]>,
    ) -> (i32, i32) {
        compute_hud_position(
            hud_w,
            hud_h,
            window_rect,
            position_mode,
            gamepad_mode,
            work_area,
            custom_pos,
        )
    }

    pub fn norm_position_mode(mode: Option<&str>) -> PositionMode {
        norm_position_mode(mode)
    }

    pub fn norm_guide_zoom_mode(mode: Option<&str>) -> GuideZoomMode {
        norm_guide_zoom_mode(mode)
    }

    pub fn norm_custom_pos(pos: Option<[f64; 2]>) -> Option<[f64; 2]> {
        norm_custom_pos(pos)
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.host.raw_hwnd()
    }

    pub fn is_thread_running(&self) -> bool {
        self.host.is_thread_running()
    }

    pub fn is_visible(&self) -> bool {
        self.host.is_visible()
    }

    /// True while the Mini-HUD is enabled by user/engine config and currently expects to show.
    pub fn want_visible(&self) -> bool {
        let g = self.shared.lock().expect("nav hud shared lock poisoned");
        g.user_enabled && g.want_visible
    }

    pub fn is_user_enabled(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .user_enabled
    }

    /// Atomically enables or disables the Mini-HUD under the shared state lock so stale/in-flight
    /// tracking ticks cannot resurrect the window after it has been switched off.
    pub fn set_user_enabled(&self, enabled: bool) {
        let should_hide = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.user_enabled = enabled;
            g.state_version += 1;
            if !enabled {
                g.want_visible = false;
                g.guide_zoomed = false;
                !g.edit_mode
            } else {
                false
            }
        };
        if should_hide {
            let _ = self.host.post_message(WM_APP_HIDE, 0, 0);
        }
    }

    pub fn is_edit_mode(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .edit_mode
    }

    pub fn wda_refresh_count(&self) -> usize {
        self.host.wda_refresh_count()
    }

    pub fn surface_realloc_count(&self) -> usize {
        self.host.surface_realloc_count()
    }

    pub fn position_mode(&self) -> PositionMode {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .position_mode
    }

    pub fn custom_pos(&self) -> Option<[f64; 2]> {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .custom_pos
    }

    pub fn capture_visible(&self) -> bool {
        self.host.capture_visible()
    }

    pub fn set_capture_visible(&self, visible: bool) -> bool {
        self.host.set_capture_visible(visible);
        self.host.capture_visible()
    }

    pub fn is_guide_open(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .guide_open
    }

    pub fn is_guide_zoomed(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .guide_zoomed
    }

    pub fn guide_zoom_mode(&self) -> GuideZoomMode {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .guide_zoom_mode
    }

    pub fn last_render_meta(&self) -> HudRenderMeta {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .last_render_meta
            .clone()
    }

    /// Waits on UI-thread render notifications until `pred` matches `last_render_meta`
    /// or `timeout` elapses.
    pub fn wait_for_render_meta<F>(&self, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut(&HudRenderMeta) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut guard = self.shared.lock().expect("nav hud shared lock poisoned");
        while !pred(&guard.last_render_meta) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next_guard, _) = self
                .render_cv
                .wait_timeout(guard, remaining)
                .expect("nav hud render condvar poisoned");
            guard = next_guard;
        }
        true
    }

    /// Waits on UI-thread render/hide/edit notifications until `pred()` returns `true`
    /// or `timeout` elapses.
    pub fn wait_until_render<F>(&self, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let seq = self
                .shared
                .lock()
                .expect("nav hud shared lock poisoned")
                .render_seq;
            if pred() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let guard = self.shared.lock().expect("nav hud shared lock poisoned");
            if guard.render_seq != seq {
                continue;
            }
            let _ = self
                .render_cv
                .wait_timeout(guard, remaining)
                .expect("nav hud render condvar poisoned");
        }
    }

    #[cfg(all(test, windows))]
    fn hide_ack_seq(&self) -> u64 {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .hide_ack_seq
    }

    pub fn render_stats(&self) -> HudRenderStats {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .render_stats
    }

    pub fn set_guide_zoom_mode(&self, mode: &str) -> GuideZoomMode {
        let norm = norm_guide_zoom_mode(Some(mode));
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.guide_zoom_mode = norm;
            if norm == GuideZoomMode::Compact {
                g.guide_zoomed = false;
            } else if norm == GuideZoomMode::Large && g.guide_open {
                g.guide_zoomed = true;
            }
            g.state_version += 1;
            g.force_invalidate = true;
        }
        let _ = self.request_update();
        norm
    }

    pub fn set_position_mode(&self, mode: &str, custom_pos: Option<[f64; 2]>) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.position_mode = norm_position_mode(Some(mode));
            if custom_pos.is_some() {
                g.custom_pos = norm_custom_pos(custom_pos);
            }
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    pub fn set_custom_position(&self, custom_pos: Option<[f64; 2]>) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.custom_pos = norm_custom_pos(custom_pos);
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    pub fn set_gamepad_mode(&self, enabled: bool) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.gamepad_mode = enabled;
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    pub fn user_scale(&self) -> f64 {
        self.shared.lock().expect("nav hud shared lock poisoned").user_scale
    }

    pub fn set_user_scale(&self, scale: f64) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.user_scale = clamp_nav_hud_scale(scale);
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    pub fn is_gamepad_mode(&self) -> bool {
        self.shared.lock().expect("nav hud shared lock poisoned").gamepad_mode
    }

    pub fn set_language(&self, lang: Option<&str>) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.lang = lang.map(str::to_owned);
            g.state_version += 1;
            g.force_invalidate = true;
        }
        let _ = self.request_update();
    }

    pub fn invalidate_render(&self) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.state_version += 1;
            g.force_invalidate = true;
        }
        let _ = self.request_update();
    }

    pub fn set_hotkey_labels(
        &self,
        mark: Option<&str>,
        guide: Option<&str>,
        layout: Option<&str>,
    ) {
        let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
        if let Some(m) = mark {
            g.hotkey_label = m.to_owned();
        }
        if let Some(gu) = guide {
            g.guide_hotkey_label = gu.to_owned();
        }
        if let Some(la) = layout {
            g.layout_hotkey_label = la.to_owned();
        }
        g.state_version += 1;
    }

    pub fn put_thumbnail(&self, key: &str, bytes: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() || bytes.is_empty() {
            return false;
        }
        let bhash = hash_bytes(bytes);
        {
            let mut cache = self
                .image_cache
                .lock()
                .expect("nav hud image cache lock poisoned");
            if cache.has_thumb_hash(clean, bhash) {
                return true;
            }
        }
        let Some(src) = decode_image_bytes(bytes) else {
            return false;
        };
        let Some(pm) = normalize_thumbnail_rgba(&src) else {
            return false;
        };
        let ok = self
            .image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .put_decoded_thumbnail(clean, pm, Some(bhash));
        if ok {
            self.shared
                .lock()
                .expect("nav hud shared lock poisoned")
                .state_version += 1;
        }
        ok
    }

    pub fn put_guide_image(&self, key: &str, bytes: &[u8]) -> bool {
        let clean = key.trim();
        if clean.is_empty() || bytes.is_empty() {
            return false;
        }
        let bhash = hash_bytes(bytes);
        {
            let mut cache = self
                .image_cache
                .lock()
                .expect("nav hud image cache lock poisoned");
            if cache.has_guide_hash(clean, bhash) {
                return true;
            }
        }
        let Some(bundle) = decode_guide_bundle(bytes) else {
            return false;
        };
        let ok = self
            .image_cache
            .lock()
            .expect("nav hud image cache lock poisoned")
            .insert_guide_bundle(clean, bundle);
        if ok {
            self.shared
                .lock()
                .expect("nav hud shared lock poisoned")
                .state_version += 1;
            let _ = self.request_update();
        }
        ok
    }

    /// Text of the flash line currently set (expired or not), so tests can see it.
    pub fn flash_text(&self) -> Option<String> {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .flash
            .as_ref()
            .map(|f| f.text.clone())
    }

    pub fn flash(&self, text: &str, kind: HudPalette, duration_s: f64) {
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let dur_s = if duration_s.is_finite() {
            duration_s.max(0.5)
        } else {
            2.6
        };
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.flash_request = FlashRequest {
                seq: g.flash_request.seq.wrapping_add(1),
                flash: (!clean.is_empty()).then(|| (clean.clone(), kind, dur_s)),
            };
            if !clean.is_empty() {
                g.flash = Some(FlashState {
                    text: clean,
                    kind,
                    expires_at: Instant::now() + std::time::Duration::from_secs_f64(dur_s),
                });
            } else {
                g.flash = None;
            }
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    /// A renderer that draws this HUD without its window, for [`Self::render_offscreen`].
    pub fn offscreen(&self) -> NavHudOffscreen {
        NavHudOffscreen::new(Arc::clone(&self.image_cache))
    }

    /// Draws what this HUD shows now as an image, timed by `now_s` (seconds on the caller's
    /// clock) instead of the window's timer. `screen` (width, height) stands in for the monitor
    /// when the HUD has no game window rectangle. `None` while the window would be hidden.
    pub fn render_offscreen(
        &self,
        off: &mut NavHudOffscreen,
        now_s: f64,
        screen: (i32, i32),
    ) -> Option<HudOffscreenFrame> {
        let inputs = {
            let g = self.shared.lock().expect("nav hud shared lock poisoned");
            OffscreenInputs {
                visible: g.want_visible && g.user_enabled,
                guidance: g.guidance.clone(),
                win_rect: g.window_rect,
                work_area: g.work_area,
                pos_mode: g.position_mode,
                custom_pos: g.custom_pos,
                user_scale: g.user_scale,
                gamepad_mode: g.gamepad_mode,
                lang: g.lang.clone(),
                hotkey_label: g.hotkey_label.clone(),
                guide_label: g.guide_hotkey_label.clone(),
                layout_label: g.layout_hotkey_label.clone(),
                hold_progress: g.hold_progress,
                spot_image: g.spot_image.clone(),
                flash_request: g.flash_request.clone(),
                guide_open: g.guide_open,
                guide_zoomed: g.guide_zoomed,
                guide_zoom_mode: g.guide_zoom_mode,
                guide_status: g.guide_status.clone(),
                guide_suggestion: g.guide_suggestion.clone(),
                guide_next_label: g.guide_next_hotkey_label.clone(),
                map_provider: g.map_provider.clone(),
                edit_mode: g.edit_mode,
                video_follow: g.video_follow.clone(),
                label_resolver: (g.label_resolver.clone(), g.resolver_version),
            }
        };
        off.render(inputs, now_s, screen)
    }

    pub fn set_guide_open(&self, opened: bool, zoomed: Option<bool>) -> bool {
        let res = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.guide_open = opened;
            if !g.guide_open {
                g.guide_zoomed = false;
            } else if let Some(z) = zoomed {
                g.guide_zoomed = z;
            } else if g.guide_zoom_mode == GuideZoomMode::Large {
                g.guide_zoomed = true;
            } else if g.guide_zoom_mode == GuideZoomMode::Compact {
                g.guide_zoomed = false;
            }
            g.state_version += 1;
            g.force_invalidate = true;
            g.guide_open
        };
        let _ = self.request_update();
        res
    }

    pub fn toggle_guide(&self) -> bool {
        let opened = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            match g.guide_zoom_mode {
                GuideZoomMode::Cycle => {
                    if !g.guide_open {
                        g.guide_open = true;
                        g.guide_zoomed = false;
                    } else if !g.guide_zoomed {
                        g.guide_zoomed = true;
                    } else {
                        g.guide_open = false;
                        g.guide_zoomed = false;
                    }
                }
                GuideZoomMode::Large => {
                    if !g.guide_open {
                        g.guide_open = true;
                        g.guide_zoomed = true;
                    } else {
                        g.guide_open = false;
                        g.guide_zoomed = false;
                    }
                }
                GuideZoomMode::Compact => {
                    g.guide_open = !g.guide_open;
                    g.guide_zoomed = false;
                }
            }
            g.state_version += 1;
            g.force_invalidate = true;
            g.guide_open
        };
        let _ = self.request_update();
        opened
    }

    /// Shows "suggestion `index`/`total`" in the guide footer while `pin_id` is the target.
    /// `None` clears it.
    pub fn set_guide_suggestion(&self, suggestion: Option<(&str, usize, usize)>) {
        let next = suggestion.map(|(pid, i, n)| (pid.to_owned(), i, n));
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.guide_suggestion != next {
                g.guide_suggestion = next;
                g.state_version += 1;
                true
            } else {
                false
            }
        };
        if changed {
            let _ = self.request_update();
        }
    }

    pub fn set_guide_next_hotkey_label(&self, label: &str) {
        let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
        if g.guide_next_hotkey_label != label {
            g.guide_next_hotkey_label = label.to_owned();
            g.state_version += 1;
        }
    }

    /// Remembers the active map provider for the Guide card's source name.
    pub fn set_map_provider(&self, provider: &str) {
        let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
        if g.map_provider != provider {
            g.map_provider = provider.to_owned();
            g.state_version += 1;
        }
    }

    pub fn set_guide_status(&self, status: &str) {
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.guide_status != status {
                g.guide_status = status.to_owned();
                g.state_version += 1;
                true
            } else {
                false
            }
        };
        if changed {
            let _ = self.request_update();
        }
    }

    pub fn set_on_guide_video_action(&self, cb: Option<GuideVideoActionCallback>) {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .on_guide_video_action = cb;
    }

    pub fn set_video_follow_state(&self, state: VideoFollowHudState) {
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.video_follow == state {
                false
            } else {
                g.video_follow = state;
                g.state_version += 1;
                true
            }
        };
        if changed {
            let _ = self.request_update();
        }
    }

    pub fn set_guide_video_state(&self, state: GuideVideoHudState) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if state.session_id != g.guide_video.session_id && state.active {
                g.video_pacing = VideoPacing::default();
            }
            g.guide_video = state;
            g.state_version += 1;
        }
        let _ = self.request_update();
    }

    pub fn clear_guide_video(&self) {
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.guide_video.active
                || g.guide_video.available_on_pin
                || g.guide_video.frame.is_some()
                || g.guide_video.session_id != 0
            {
                g.guide_video = GuideVideoHudState::default();
                g.state_version += 1;
                true
            } else {
                false
            }
        };
        if changed {
            let _ = self.request_update();
        }
    }

    pub fn is_guide_video_active(&self) -> bool {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .guide_video
            .active
    }

    /// `Some(ad_playing)` while `session_id` is on screen but has not shown a picture yet.
    pub fn guide_video_waiting(&self, session_id: u64) -> Option<bool> {
        let g = self.shared.lock().expect("nav hud shared lock poisoned");
        let v = &g.guide_video;
        (v.active && v.session_id == session_id && v.frame.is_none()).then_some(v.ad_playing)
    }

    /// The player found out where the pin's part ends.
    pub fn set_guide_video_end(&self, session_id: u64, end_s: f64) {
        let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
        let v = &mut g.guide_video;
        if v.session_id == session_id
            && let Some((from, _)) = v.segment_s
        {
            v.segment_s = Some((from, end_s));
        }
    }

    /// `[median, p95, max]` gaps in ms between the last pictures: as they arrived, as painted.
    pub fn guide_video_gaps_ms(&self) -> (Option<[u64; 3]>, Option<[u64; 3]>) {
        let g = self.shared.lock().expect("nav hud shared lock poisoned");
        (
            VideoPacing::gaps_ms(&g.video_pacing.arrived),
            VideoPacing::gaps_ms(&g.video_pacing.painted),
        )
    }

    pub fn guide_video_time_s(&self) -> f64 {
        self.shared
            .lock()
            .expect("nav hud shared lock poisoned")
            .guide_video
            .current_time_s
    }

    /// Optimistically mutates local video HUD state immediately upon an Alt-click so buttons
    /// feel instantaneous (<1 ms) without waiting for the browser round-trip.
    pub fn mutate_guide_video_state<F>(&self, f: F) -> bool
    where
        F: FnOnce(&mut GuideVideoHudState) -> bool,
    {
        let changed = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if f(&mut g.guide_video) {
                g.state_version += 1;
                true
            } else {
                false
            }
        };
        if changed {
            self.request_video_paint();
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn put_guide_video_frame_rgba(
        &self,
        session_id: u64,
        width: u32,
        height: u32,
        straight_rgba: &[u8],
        current_time_s: f64,
        duration_s: f64,
        paused: bool,
        muted: bool,
        ad_playing: bool,
        playback_rate_x100: u16,
    ) -> bool {
        let pm = if !straight_rgba.is_empty() && width > 0 && height > 0 {
            premultiply_straight_rgba_to_pixmap(width, height, straight_rgba).map(Arc::new)
        } else {
            None
        };
        let has_picture = pm.is_some();
        let norm_rate = if playback_rate_x100 == 0 {
            100
        } else {
            playback_rate_x100.clamp(50, 250)
        };
        let accepted = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if !g.guide_video.active || g.guide_video.session_id != session_id {
                false
            } else {
                if let Some(frame_pm) = pm {
                    VideoPacing::push(&mut g.video_pacing.arrived);
                    g.guide_video.frame = Some(frame_pm);
                    g.guide_video.loading = false;
                }
                let now = Instant::now();
                if current_time_s.is_finite() {
                    g.guide_video.take_browser_time(current_time_s.max(0.0), now);
                }
                g.guide_video.duration_s = if duration_s.is_finite() {
                    duration_s.max(0.0)
                } else {
                    g.guide_video.duration_s
                };
                let override_active = g
                    .guide_video
                    .control_override_until
                    .is_some_and(|until| now < until);
                if override_active {
                    if g.guide_video.paused == paused
                        && g.guide_video.muted == muted
                        && g.guide_video.effective_rate_x100() == norm_rate
                    {
                        g.guide_video.control_override_until = None;
                    }
                } else {
                    g.guide_video.control_override_until = None;
                    g.guide_video.paused = paused;
                    g.guide_video.muted = muted;
                    g.guide_video.playback_rate_x100 = norm_rate;
                }
                g.guide_video.ad_playing = ad_playing;
                g.guide_video.frame_seq = g.guide_video.frame_seq.wrapping_add(1);
                g.state_version += 1;
                true
            }
        };
        if accepted && has_picture {
            self.request_video_paint();
        } else if accepted {
            let _ = self.request_update();
        }
        accepted
    }

    pub fn set_edit_mode(&self, enabled: bool) -> bool {
        let state = {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.edit_mode = enabled;
            g.edit_started = Instant::now();
            g.state_version += 1;
            g.edit_mode
        };
        if enabled {
            let _ = self.ensure_started();
        }
        let _ = self.host.post_message(WM_APP_EDIT, 0, 0);
        state
    }

    pub fn toggle_edit_mode(&self) -> bool {
        let cur = self.is_edit_mode();
        self.set_edit_mode(!cur)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        guidance: NavGuidance,
        window_rect: Option<RectI32>,
        work_area: Option<(i32, i32, i32, i32)>,
        gamepad_mode: Option<bool>,
        position_mode: Option<&str>,
        lang: Option<&str>,
        hotkey_label: Option<&str>,
        hold_progress: f32,
        spot_image: Option<&[u8]>,
        guide_hotkey_label: Option<&str>,
    ) -> bool {
        if !self.is_user_enabled() && !self.is_edit_mode() {
            return false;
        }
        let Some(_) = self.ensure_started() else {
            return false;
        };
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if !g.user_enabled && !g.edit_mode {
                return false;
            }
            g.guidance = Some(guidance);
            if let Some(wr) = window_rect {
                g.window_rect = Some(wr);
            }
            if let Some(wa) = work_area {
                g.work_area = Some(wa);
            }
            if let Some(gp) = gamepad_mode {
                g.gamepad_mode = gp;
            }
            if let Some(pm) = position_mode {
                g.position_mode = norm_position_mode(Some(pm));
            }
            if let Some(l) = lang {
                g.lang = Some(l.to_owned());
            }
            if let Some(hk) = hotkey_label {
                g.hotkey_label = hk.to_owned();
            }
            if let Some(ghk) = guide_hotkey_label {
                g.guide_hotkey_label = ghk.to_owned();
            }
            g.hold_progress = if hold_progress.is_finite() {
                hold_progress.clamp(0.0, 1.0)
            } else {
                0.0
            };
            g.spot_image = spot_image.map(|b| Arc::new(b.to_vec()));
            g.want_visible = true;
            g.state_version += 1;
        }
        self.request_update()
    }

    pub fn set_window_rect(&self, window_rect: Option<RectI32>) {
        if let Some(wr) = window_rect {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            if g.window_rect != Some(wr) {
                g.window_rect = Some(wr);
                g.state_version += 1;
            }
        }
    }

    pub fn hide(&self) -> bool {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.want_visible = false;
            g.guide_zoomed = false;
            g.state_version += 1;
        }
        self.host.post_message(WM_APP_HIDE, 0, 0)
    }

    pub fn close(&self) {
        {
            let mut g = self.shared.lock().expect("nav hud shared lock poisoned");
            g.closed = true;
            g.want_visible = false;
            g.edit_mode = false;
            g.state_version += 1;
        }
        self.host.close();
    }
}

/// Utility helper for timestamping monotonic debug/diagnostics if needed (zero wall-clock leaks).
#[allow(dead_code)]
fn _unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Comprehensive Deterministic Headless & Off-screen Win32 Tests
// ---------------------------------------------------------------------------

fn truncate_title_preserving_suffix(
    fonts: &mut HudFonts,
    title_text: &str,
    style: TextStyle,
    max_w: f32,
) -> String {
    let full_w = fonts
        .measure_text(title_text, style, None, Wrap::None, Ellipsize::None)
        .width;
    if full_w <= max_w {
        return title_text.to_owned();
    }
    if let Some((head, suffix)) = title_text.rsplit_once(" • ") {
        let tail = format!(" • {suffix}");
        let tail_w = fonts
            .measure_text(&tail, style, None, Wrap::None, Ellipsize::None)
            .width;
        if tail_w + 36.0 <= max_w {
            let head_max = (max_w - tail_w).max(20.0);
            let trunc_head = fonts.truncate_line(head, style, head_max);
            return format!("{trunc_head}{tail}");
        }
    }
    fonts.truncate_line(title_text, style, max_w)
}

// Exercises real Win32 windows (HWND styles, GDI counters, display affinity).
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::layered::{
        EX_STYLE_CLICK_THROUGH, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, premultiplied_rgba_to_bgra,
    };
    use gh_core::nav_controller::{NavPin, NavRouteMode, NavigationController};
    use gh_win32::game_settings::get_window_display_affinity;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Frame, ImageEncoder, codecs::png::PngEncoder};
    use std::ffi::c_void;
    use std::time::Duration;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_TRANSPARENT,
    };

    fn encode_synthetic_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
        let mut out = Vec::new();
        let enc = PngEncoder::new(&mut out);
        enc.write_image(&buf, w, h, image::ExtendedColorType::Rgba8)
            .expect("encode synthetic PNG");
        out
    }

    fn encode_synthetic_gif(w: u32, h: u32, frames_spec: &[([u8; 4], u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new_with_speed(&mut out, 30);
            enc.set_repeat(Repeat::Infinite).expect("set repeat");
            for &(rgba, delay_ms) in frames_spec {
                let mut buf = vec![0u8; (w * h * 4) as usize];
                for px in buf.as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&rgba);
                }
                let img = RgbaImage::from_raw(w, h, buf).expect("gif frame rgba");
                let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
                enc.encode_frame(frame).expect("encode gif frame");
            }
        }
        out
    }

    fn assert_alpha_and_pm_integrity(pm: &Pixmap, badge_rect: [i32; 4], label: &str) {
        let w = pm.width() as i32;
        let h = pm.height() as i32;
        let data = pm.data();
        assert_eq!(data.len(), (w * h * 4) as usize);

        let [bx, by, bw, bh] = badge_rect;
        let cx = bx + bw / 2;
        let cy = by + bh / 2;

        // 1. Center of compass badge MUST have alpha >= 240
        let center_idx = ((cy * w + cx) * 4) as usize;
        let center_a = data[center_idx + 3];
        assert!(
            center_a >= 240,
            "[{label}] Badge center alpha={center_a} < 240"
        );

        // 2. Inner disc of badge (r <= 0.35 * bw) must have zero sky hole-punching
        let r_sq = (bw as f64 * 0.35).powi(2);
        for py in by..(by + bh) {
            for px in bx..(bx + bw) {
                let d2 = ((px - cx) as f64).powi(2) + ((py - cy) as f64).powi(2);
                if d2 <= r_sq {
                    let a = data[((py * w + px) * 4 + 3) as usize];
                    assert!(a >= 240, "[{label}] Badge inner disc alpha={a} < 240");
                }
            }
        }

        // 3. Card interior strip across text region must stay >= 240 alpha
        let strip_x0 = (bx + bw + 10).min(w - 12);
        let strip_x1 = (w - 14).max(strip_x0 + 4);
        for px in strip_x0..strip_x1 {
            let a = data[((cy * w + px) * 4 + 3) as usize];
            assert!(a >= 240, "[{label}] Card interior alpha={a} < 240 at x={px}");
        }

        // 4. Premultiplied RGBA invariant and BGRA swizzle parity
        for chunk in data.as_chunks::<4>().0 {
            let a = chunk[3];
            assert!(
                chunk[0] <= a && chunk[1] <= a && chunk[2] <= a,
                "[{label}] premultiplied RGBA violated: {:?}",
                chunk
            );
        }
        let bgra = premultiplied_rgba_to_bgra(data).expect("pm RGBA->BGRA");
        for chunk in bgra.as_chunks::<4>().0 {
            let a = chunk[3];
            assert!(chunk[0] <= a && chunk[1] <= a && chunk[2] <= a);
        }

        // 5. Non-uniform RGB check (real content rendered, not blank fill)
        let mean_r =
            data.as_chunks::<4>().0.iter().map(|c| c[0] as f64).sum::<f64>() / (w * h) as f64;
        let var_r = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| (c[0] as f64 - mean_r).powi(2))
            .sum::<f64>()
            / (w * h) as f64;
        assert!(var_r.sqrt() > 5.0, "[{label}] expected visible contrast");
    }

    #[test]
    fn circular_smoother_wrap_deadband_and_non_finite() {
        let mut sm = CircularAngleSmoother::new(0.35, 1.5);
        let v0 = sm.update(Some(178.0)).expect("initial");
        assert!((v0 - 178.0).abs() < 1e-6);

        for _ in 0..15 {
            let v = sm.update(Some(-178.0)).expect("step");
            assert!(v.abs() > 170.0, "wrapped wrong way: {v}");
        }
        let err = wrap_deg_signed(sm.value().unwrap() - (-178.0));
        assert!(err.abs() < 1.6, "err={err}");

        // 0° / 360° wrap
        sm.reset();
        sm.update(Some(358.0));
        let v_zero = sm.update(Some(2.0)).unwrap();
        assert!(v_zero.abs() < 5.0, "0/360 wrap snapped: {v_zero}");

        // Exact 180° opposition step (alpha=0.5 triggers mag < 1e-6 chord degeneracy)
        let mut sm_opp = CircularAngleSmoother::new(0.5, 1.5);
        sm_opp.update(Some(0.0));
        let opp = sm_opp.update(Some(180.0)).unwrap();
        assert!(opp.abs() > 1.0 && opp.is_finite(), "opp={opp}");

        // Deadband (< 1.5°) hold
        sm.reset();
        sm.update(Some(10.0));
        let held = sm.update(Some(11.1)).unwrap();
        assert_eq!(held, 10.0);
        let moved = sm.update(Some(20.0)).unwrap();
        assert!(moved > 10.0 && moved < 20.0);

        // Non-finite ignored cleanly
        let before = sm.value();
        assert_eq!(sm.update(Some(f64::NAN)), before);
        assert_eq!(sm.update(Some(f64::INFINITY)), before);
    }

    #[test]
    fn noise_deadband_scales_with_distance_and_guards_nan() {
        assert!(noise_deadband_deg(Some(100.0), POSITION_NOISE_M) < 1.5);
        assert!(noise_deadband_deg(Some(8.0), POSITION_NOISE_M) > 8.0);
        assert_eq!(noise_deadband_deg(None, POSITION_NOISE_M), 2.0);
        assert_eq!(noise_deadband_deg(Some(f64::NAN), POSITION_NOISE_M), 2.0);
        assert_eq!(noise_deadband_deg(Some(f64::INFINITY), POSITION_NOISE_M), 2.0);
        assert_eq!(noise_deadband_deg(Some(10.0), f64::NAN), 2.0);
        // -5m clamps to d = 1.0 -> atan2(1.4, 1.0) = 54.46° clamped to 14.0°
        assert_eq!(noise_deadband_deg(Some(-5.0), POSITION_NOISE_M), 14.0);
        assert_eq!(noise_deadband_deg(Some(1000.0), POSITION_NOISE_M), 1.2);
    }

    #[test]
    fn spring_smoother_calm_near_pin_wrap_glide_and_dt_spikes() {
        // Deterministic LCG jitter +/-1.4m at 10m (initial heading near 0°)
        let mut sm = SpringAngleSmoother::default();
        let mut seed: u64 = 0x5555_5555_1111_2222;
        let mut next_u = || -> f64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let frac = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
            (frac * 2.0 - 1.0) * 1.4
        };
        let mut outs = Vec::new();
        let mut raws = Vec::new();
        let mut t = 0.0;
        sm.set_distance(Some(10.0));
        sm.set_target(Some(0.0));
        sm.step_at(t);
        for i in 0..240 {
            let dx = next_u();
            let dy = next_u();
            let raw = dx.atan2(10.0 + dy).to_degrees();
            sm.set_distance(Some(10.0));
            sm.set_target(Some(raw));
            t += 1.0 / 30.0;
            let v = sm.step_at(t).unwrap();
            if i > 30 {
                outs.push(v);
                raws.push(raw);
            }
        }
        let min_v = outs.iter().copied().fold(f64::INFINITY, f64::min);
        let max_v = outs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let spread = max_v - min_v;
        let raw_spread = raws.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            - raws.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(
            raw_spread > 14.0 && spread < raw_spread * 0.6,
            "needle jitter spread {spread:.2}° did not suppress raw {raw_spread:.2}°"
        );

        // Within 1.4m circular jitter radius at 10m, needle remains completely calm (< 6.0°)
        let mut sm_calm = SpringAngleSmoother::default();
        sm_calm.set_distance(Some(10.0));
        sm_calm.set_target(Some(0.0));
        sm_calm.step_at(0.0);
        let mut calm_outs = Vec::new();
        for i in 1..120 {
            let theta = (i as f64) * 0.37;
            let dx = 1.2 * theta.sin();
            let dy = 1.2 * theta.cos();
            let raw = dx.atan2(10.0 + dy).to_degrees();
            sm_calm.set_distance(Some(10.0));
            sm_calm.set_target(Some(raw));
            calm_outs.push(sm_calm.step_at(i as f64 / 30.0).unwrap());
        }
        let calm_spread = calm_outs.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            - calm_outs.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(calm_spread < 6.0, "calm spread {calm_spread:.2}° >= 6.0°");

        // Big retarget glides across +/-180 without zero-crossing
        let mut sm2 = SpringAngleSmoother::default();
        sm2.set_distance(Some(80.0));
        sm2.set_target(Some(170.0));
        sm2.step_at(0.0);
        sm2.set_target(Some(-170.0));
        let v1 = sm2.step_at(1.0 / 30.0).unwrap();
        assert!(v1.abs() > 165.0, "wrapped wrong way: {v1}");
        let mut last = v1;
        for k in 2..60 {
            last = sm2.step_at(k as f64 / 30.0).unwrap();
        }
        let err = wrap_deg_signed(last - (-170.0));
        assert!(err.abs() < 2.0, "failed to converge: err={err}");

        // dt <= 0 and huge dt spike guards
        let before = sm2.value();
        assert_eq!(sm2.step_with_dt(-0.5), before);
        assert_eq!(sm2.step_with_dt(0.0), before);
        assert_eq!(sm2.step_with_dt(f64::NAN), before);
        let after_spike = sm2.step_with_dt(100.0).unwrap();
        assert!(after_spike.is_finite());
    }

    #[test]
    fn spring_smoother_lock_on_hold_deadband_prevents_straight_flight_wobble() {
        // At 120m distance noise_deadband_deg is 1.2°, which allows +/-2.5° wobble during straight glide.
        let mut sm = SpringAngleSmoother::default();
        sm.set_distance(Some(120.0));
        assert!(sm.deadband() < 2.0);
        sm.set_target(Some(0.0));
        sm.step_at(0.0);
        for (i, wobble) in [2.4, -2.5, 2.8, -2.2, 1.9, -2.9].into_iter().enumerate() {
            sm.set_target(Some(wobble));
            let v = sm.step_at((i + 1) as f64 / 30.0).unwrap();
            assert_eq!(sm.goal(), Some(0.0), "straight-ahead wobble {wobble}° must not move goal");
            assert!(v.abs() < 0.05, "arrow must hold steady during straight flight: v={v}");
        }
        // Outside the +/-12° lock-on cone, normal 1.2° deadband stays responsive.
        sm.set_target(Some(40.0));
        assert_eq!(sm.goal(), Some(40.0));
        sm.set_target(Some(42.0));
        assert_eq!(sm.goal(), Some(42.0));
    }

    #[test]
    fn scalar_smoother_tau_snap_and_dt_bounds() {
        let mut sm = ScalarSmoother::new(0.35);
        assert_eq!(sm.update_at(Some(20.0), 0.0), Some(20.0));
        let v1 = sm.update_at(Some(40.0), 0.35).unwrap();
        // 1 - e^-1 ≈ 0.6321 -> 20 + 20 * 0.6321 ≈ 32.64
        assert!((v1 - 32.642).abs() < 0.05, "v1={v1}");
        // Jump > 60m snaps immediately
        assert_eq!(sm.update_at(Some(150.0), 0.40), Some(150.0));
        // Non-finite ignored
        assert_eq!(sm.update_at(Some(f64::NAN), 0.50), Some(150.0));
        assert_eq!(sm.update_at(Some(f64::INFINITY), 0.50), Some(150.0));
        // Negative / huge dt clamped [0.0, 0.5]
        let v_neg = sm.update_at(Some(140.0), 0.10).unwrap();
        assert_eq!(v_neg, 150.0);
        let v_big = sm.update_at(Some(120.0), 500.0).unwrap();
        assert!(v_big > 120.0 && v_big < 150.0);
    }

    #[test]
    fn badge_cache_strictly_under_491520_bytes_and_lru_eviction() {
        let mut r = NavHudRenderer::new();
        for deg in (0..360).step_by(4) {
            let rel = ((deg + 180) % 360 - 180) as f64;
            r.get_compass_badge(HudPalette::Info, Some(rel), 1.0, true, false, false)
                .unwrap();
        }
        let s = r.stats();
        assert_eq!(s.badge_cache_count, 90);
        assert_eq!(s.badge_cache_bytes, 90 * 36 * 36 * 4);
        assert!(s.badge_cache_bytes <= MAX_BADGE_CACHE_BYTES);

        // Sweep 4 palettes x 90 angles = 360 entries: byte budget never exceeded
        for pal in [
            HudPalette::Info,
            HudPalette::Success,
            HudPalette::Warning,
            HudPalette::LockOn,
        ] {
            for deg in (0..360).step_by(4) {
                r.get_compass_badge(
                    pal,
                    Some(deg as f64),
                    1.0,
                    true,
                    pal == HudPalette::LockOn,
                    false,
                )
                .unwrap();
                assert!(r.stats().badge_cache_bytes <= MAX_BADGE_CACHE_BYTES);
            }
        }
        assert!(r.stats().badge_evictions > 0);

        // Small custom budget LRU keep + single-entry > budget guard
        let mut tiny = NavHudRenderer::new().with_badge_cache_max_bytes(2 * 36 * 36 * 4);
        tiny.get_compass_badge(HudPalette::Info, Some(0.0), 1.0, true, false, false)
            .unwrap();
        tiny.get_compass_badge(HudPalette::Info, Some(4.0), 1.0, true, false, false)
            .unwrap();
        // Touch 0° so 4° is LRU
        let (_, hit, _) = tiny
            .get_compass_badge(HudPalette::Info, Some(0.0), 1.0, true, false, false)
            .unwrap();
        assert!(hit);
        tiny.get_compass_badge(HudPalette::Info, Some(8.0), 1.0, true, false, false)
            .unwrap();
        let (_, hit_0, _) = tiny
            .get_compass_badge(HudPalette::Info, Some(0.0), 1.0, true, false, false)
            .unwrap();
        let (_, hit_4, _) = tiny
            .get_compass_badge(HudPalette::Info, Some(4.0), 1.0, true, false, false)
            .unwrap();
        assert!(hit_0);
        assert!(!hit_4);

        // Oversized single entry (> budget) must leave cache at 0 bytes
        let mut micro = NavHudRenderer::new().with_badge_cache_max_bytes(1024);
        micro
            .get_compass_badge(HudPalette::Info, Some(0.0), 1.0, true, false, false)
            .unwrap();
        assert_eq!(micro.stats().badge_cache_bytes, 0);
        assert_eq!(micro.stats().badge_cache_count, 0);
    }

    #[test]
    fn two_layer_prebake_steady_state_hits_zero_reshape() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("t1", "Rương Hiếm Đồng Bằng Phong Khởi", -28.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![pin]);
        let g = ctrl.compute_guidance(0.0, 0.0, Some(45.0), 2, None, false, "TRACKING", "");

        // Warm up 90 angles
        for deg in (0..360).step_by(4) {
            let rel = ((deg + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render(&g, &opts).unwrap();
        }
        let after_warm = r.stats();
        assert_eq!(after_warm.card_builds, 1);
        let shape_calls_after_warm = after_warm.text_shape_calls;

        let mut buf = Vec::new();
        for i in 0..500 {
            let rel = (((i * 4) + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render_into(&g, &opts, &mut buf).unwrap();
            assert!(r.last_meta().card_cache_hit);
            assert!(r.last_meta().badge_cache_hit);
        }
        let after_steady = r.stats();
        assert_eq!(after_steady.card_builds, 1);
        assert_eq!(after_steady.text_shape_calls, shape_calls_after_warm);
    }

    #[test]
    #[ignore = "Run via `--cargo-profile cv-bench --run-ignored all` for release-speed frame latency check"]
    fn bench_two_layer_steady_state_under_0_4_ms() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("t1", "Rương Hiếm Đồng Bằng Phong Khởi", -28.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![pin]);
        let g = ctrl.compute_guidance(0.0, 0.0, Some(45.0), 2, None, false, "TRACKING", "");

        for deg in (0..360).step_by(4) {
            let rel = ((deg + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render(&g, &opts).unwrap();
        }

        let n_frames = 1000;
        let mut buf = Vec::new();
        let t0 = Instant::now();
        for i in 0..n_frames {
            let rel = (((i * 4) + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render_into(&g, &opts, &mut buf).unwrap();
            assert!(r.last_meta().card_cache_hit);
            assert!(r.last_meta().badge_cache_hit);
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / n_frames as f64;
        assert!(
            avg_ms < 0.4,
            "Steady-state compass composition avg={avg_ms:.4} ms/frame >= 0.4 ms"
        );
    }

    #[test]
    fn alpha_integrity_and_premultiplied_bgra_across_states() {
        let mut r = NavHudRenderer::new();
        let mut pin = NavPin::new("p1", "Rương Hiếm Đồng Bằng Phong Khởi", -28.0, 0.0);
        pin.image_url = "https://example.invalid/spot.png".to_owned();
        pin.description = "Ẩn sau bụi cây ngay bên cạnh bức tượng cũ trên mỏm đá hướng Bắc.".to_owned();

        let mut ctrl = NavigationController::with_pins(vec![pin.clone()]);
        let g_compact =
            ctrl.compute_guidance(0.0, 0.0, Some(45.0), 2, None, false, "TRACKING", "");
        let g_arrived =
            ctrl.compute_guidance(-20.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        let g_lost = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "LOST", "");
        let g_mismatch = NavGuidance {
            state: NavState::FloorMismatch,
            target: Some(NavPin {
                id: "fm".into(),
                name: "Rương Hang Động".into(),
                floor_id: Some("B1".into()),
                floor_name: Some("B1".into()),
                is_underground: true,
                ..Default::default()
            }),
            distance_m: 15.0,
            target_distance_m: Some(15.0),
            delta_deg: Some(25.0),
            floor_mismatch: true,
            target_floor_id: Some("B1".into()),
            target_floor_name: "B1".into(),
            target_is_underground: true,
            ..Default::default()
        };

        let png = encode_synthetic_png(160, 120, [68, 130, 196, 255]);
        assert!(r.put_guide_image(&pin.image_url, &png));

        for lang in ["vi", "en"] {
            let c_pm = r
                .render(
                    &g_compact,
                    &NavRenderOptions {
                        delta_deg: Some(40.0),
                        lang: Some(lang),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(!r.last_meta().expanded);
            assert_alpha_and_pm_integrity(&c_pm, r.last_meta().badge_rect, "compact");

            let a_pm = r
                .render(
                    &g_arrived,
                    &NavRenderOptions {
                        delta_deg: Some(10.0),
                        lang: Some(lang),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(r.last_meta().expanded);
            assert!(r.last_meta().has_spot_card);
            assert_alpha_and_pm_integrity(&a_pm, r.last_meta().badge_rect, "arrived_spot");

            let m_pm = r
                .render(
                    &g_mismatch,
                    &NavRenderOptions {
                        lang: Some(lang),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_alpha_and_pm_integrity(&m_pm, r.last_meta().badge_rect, "mismatch");

            let l_pm = r
                .render(
                    &g_lost,
                    &NavRenderOptions {
                        lang: Some(lang),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_alpha_and_pm_integrity(&l_pm, r.last_meta().badge_rect, "lost");

            let e_pm = r
                .render(
                    &g_compact,
                    &NavRenderOptions {
                        lang: Some(lang),
                        edit_mode: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(r.last_meta().palette, HudPalette::Edit);
            assert_alpha_and_pm_integrity(&e_pm, r.last_meta().badge_rect, "edit");

            let guide_pm = r
                .render(
                    &g_compact,
                    &NavRenderOptions {
                        lang: Some(lang),
                        guide_open: true,
                        guide_hotkey_label: "Alt+H",
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(r.last_meta().guide_open);
            assert_alpha_and_pm_integrity(&guide_pm, r.last_meta().badge_rect, "guide");
        }
    }

    #[test]
    fn lock_on_behind_and_radar_visual_cues() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("p1", "Chest", -40.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![pin]);
        let g = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");

        // Lock-on at delta = 4°
        r.render(
            &g,
            &NavRenderOptions {
                delta_deg: Some(4.0),
                distance_m: Some(40.0),
                lang: Some("en"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.last_meta().lock_on);
        assert_eq!(r.last_meta().palette, HudPalette::LockOn);

        // Behind at delta = 165° -> >= 12 amber ring pixels
        let behind_pm = r
            .render(
                &g,
                &NavRenderOptions {
                    delta_deg: Some(165.0),
                    distance_m: Some(40.0),
                    lang: Some("en"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().behind);
        let [bx, by, bw, bh] = r.last_meta().badge_rect;
        let w = behind_pm.width() as i32;
        let data = behind_pm.data();
        let mut amber_count = 0usize;
        for py in by..(by + bh) {
            for px in bx..(bx + bw) {
                let idx = ((py * w + px) * 4) as usize;
                let (rv, gv, bv) = (data[idx], data[idx + 1], data[idx + 2]);
                if rv > 180 && gv > 100 && bv < 80 {
                    amber_count += 1;
                }
            }
        }
        assert!(
            amber_count >= 12,
            "expected >= 12 amber ring pixels, got {amber_count}"
        );

        // Close-range radar at <= 25m
        r.render(
            &g,
            &NavRenderOptions {
                delta_deg: Some(30.0),
                distance_m: Some(18.0),
                lang: Some("vi"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.last_meta().radar);
        let xy1 = r.last_meta().radar_xy.unwrap();
        r.render(
            &g,
            &NavRenderOptions {
                delta_deg: Some(33.0),
                distance_m: Some(18.3),
                lang: Some("vi"),
                ..Default::default()
            },
        )
        .unwrap();
        let xy2 = r.last_meta().radar_xy.unwrap();
        assert!((xy1[0] - xy2[0]).abs() <= 1 && (xy1[1] - xy2[1]).abs() <= 1);

        // Far (> 25m) disables radar
        r.render(
            &g,
            &NavRenderOptions {
                delta_deg: Some(30.0),
                distance_m: Some(60.0),
                lang: Some("vi"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!r.last_meta().radar);

        // Idle guidance with distance_m = 0.0 and target_distance_m = None MUST NOT trigger radar
        let g_idle = NavGuidance::default();
        r.render(
            &g_idle,
            &NavRenderOptions {
                delta_deg: Some(10.0),
                lang: Some("en"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!r.last_meta().radar);
    }

    #[test]
    fn compact_vs_expanded_heights_and_hold_progress() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("ns", "Rương Hiếm", -28.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![pin.clone()]);
        let g_compact =
            ctrl.compute_guidance(0.0, 0.0, Some(45.0), 2, None, false, "TRACKING", "");
        let compact = r
            .render(
                &g_compact,
                &NavRenderOptions {
                    lang: Some("vi"),
                    ..Default::default()
                },
            )
            .unwrap();

        let g_arr = NavGuidance {
            state: NavState::Arrived,
            target: Some(pin),
            distance_m: 8.0,
            target_distance_m: Some(8.0),
            ..Default::default()
        };
        let arrived = r
            .render(
                &g_arr,
                &NavRenderOptions {
                    lang: Some("vi"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(arrived.height() > compact.height());

        let flash = r
            .render(
                &g_compact,
                &NavRenderOptions {
                    lang: Some("vi"),
                    flash_text: "Đã ghim: Rương Hiếm",
                    flash_kind: HudPalette::Success,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(flash.height() > compact.height());
        assert_eq!(r.last_meta().palette, HudPalette::Success);

        let hold_0 = r
            .render(
                &g_compact,
                &NavRenderOptions {
                    lang: Some("vi"),
                    hold_progress: 0.0,
                    ..Default::default()
                },
            )
            .unwrap();
        let hold_half = r
            .render(
                &g_compact,
                &NavRenderOptions {
                    lang: Some("vi"),
                    hold_progress: 0.5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_ne!(hold_0.data(), hold_half.data());

        // Extreme / NaN hold_progress must not panic
        for bad in [f32::NAN, f32::INFINITY, -1.0, 2.0] {
            r.render(
                &g_compact,
                &NavRenderOptions {
                    hold_progress: bad,
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn floor_tags_utf8_truncation_and_no_numeric_id_leak() {
        let g_ug_to_sf = NavGuidance {
            state: NavState::FloorMismatch,
            target: Some(NavPin::new("sf", "Rương Mặt Đất", -15.0, 0.0)),
            distance_m: 15.0,
            target_distance_m: Some(15.0),
            floor_mismatch: true,
            player_floor_id: Some("184".into()),
            player_floor_name: "B1".into(),
            player_is_underground: true,
            target_is_underground: false,
            ..Default::default()
        };
        let res_vi = resolve_texts_and_mode(&g_ug_to_sf, "vi", "Alt+K", "Alt+H", None, None);
        assert_eq!(res_vi.floor_tag, "↑ Mặt đất");
        assert_eq!(
            res_vi.subtitle,
            "Khác tầng! (Ngầm (B1) → Mặt đất (G)) • Alt+H hướng dẫn"
        );
        let res_en = resolve_texts_and_mode(&g_ug_to_sf, "en", "Alt+K", "Alt+H", None, None);
        assert_eq!(res_en.floor_tag, "↑ Surface");
        assert_eq!(
            res_en.subtitle,
            "Floor mismatch! (Underground (B1) → Surface (G)) • Alt+H guide"
        );

        let g_raw_id = NavGuidance {
            state: NavState::FloorMismatch,
            target: Some(NavPin {
                id: "ug".into(),
                name: "Rương Ngầm".into(),
                floor_id: Some("184".into()),
                floor_name: None,
                is_underground: true,
                ..Default::default()
            }),
            distance_m: 10.0,
            target_distance_m: Some(10.0),
            floor_mismatch: true,
            player_floor_id: Some("999".into()),
            player_is_underground: false,
            target_floor_id: Some("184".into()),
            target_is_underground: true,
            ..Default::default()
        };
        let r_vi = resolve_texts_and_mode(&g_raw_id, "vi", "Alt+K", "", None, None);
        assert!(!r_vi.subtitle.contains("184") && !r_vi.floor_tag.contains("184"));
        assert_eq!(r_vi.floor_tag, "↓ Ngầm");
        let r_en = resolve_texts_and_mode(&g_raw_id, "en", "Alt+K", "", None, None);
        assert!(!r_en.subtitle.contains("184") && r_en.floor_tag == "↓ UG");

        // B1 -> B2 and B2 -> B1
        let g_b1_b2 = NavGuidance {
            state: NavState::FloorMismatch,
            target: Some(NavPin::new("b2", "P", -5.0, 0.0)),
            floor_mismatch: true,
            player_floor_name: "B1".into(),
            player_is_underground: true,
            target_floor_name: "B2".into(),
            target_is_underground: true,
            ..Default::default()
        };
        assert_eq!(format_floor_tag(&g_b1_b2, "vi"), "↓ B2");

        let g_b2_b1 = NavGuidance {
            player_floor_name: "B2".into(),
            target_floor_name: "B1".into(),
            ..g_b1_b2.clone()
        };
        assert_eq!(format_floor_tag(&g_b2_b1, "vi"), "↑ B1");

        // Surface same-floor tag is empty
        let g_sf = NavGuidance {
            state: NavState::Tracking,
            target: Some(NavPin::new("sf", "Chest", -20.0, 0.0)),
            ..Default::default()
        };
        assert_eq!(format_floor_tag(&g_sf, "vi"), "");

        // Multi-byte Vietnamese floor tag > 12 chars must truncate cleanly on char boundary
        let g_long_vn = NavGuidance {
            state: NavState::FloorMismatch,
            target: Some(NavPin::new("vn", "P", -5.0, 0.0)),
            floor_mismatch: true,
            player_is_underground: false,
            target_floor_name: "Tầng Hầm Độ Sâu Lớn".into(),
            target_is_underground: true,
            ..Default::default()
        };
        let truncated = format_floor_tag(&g_long_vn, "vi");
        assert!(truncated.ends_with('…'));
        assert_eq!(truncated.chars().count(), 12);
    }

    #[test]
    fn bilingual_vi_en_and_label_resolver_override() {
        let mut r = NavHudRenderer::new();
        let resolver: LabelResolver = Arc::new(|_map_id, label_id, lang| match (label_id, lang) {
            (Some(42), "vi") => Some("Khiêu Chiến Hạn Giờ".to_owned()),
            (Some(42), "en") => Some("Time Trial Challenge".to_owned()),
            (Some(42), "ja") => Some("時間制限挑戦".to_owned()),
            _ => None,
        });
        r.set_label_resolver(Some(resolver));

        let pin = NavPin {
            id: "tt".into(),
            map_id: 2,
            lat: -25.0,
            lng: 0.0,
            name: "Time Trial".into(),
            category: "Time Trial".into(),
            label_id: Some(42),
            ..Default::default()
        };
        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 25.0,
            target_distance_m: Some(25.0),
            ..Default::default()
        };

        let pm_vi = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().title.starts_with("Khiêu Chiến Hạn Giờ"));

        let pm_en = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("en"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().title.starts_with("Time Trial Challenge"));
        assert_ne!(pm_vi.data(), pm_en.data());

        // Specific pin name is NOT overridden
        let specific = NavPin {
            id: "sp".into(),
            map_id: 2,
            name: "Rương Phía Bắc".into(),
            category: "Chest".into(),
            label_id: Some(42),
            ..Default::default()
        };
        let g_sp = NavGuidance {
            state: NavState::Tracking,
            target: Some(specific),
            distance_m: 25.0,
            target_distance_m: Some(25.0),
            ..Default::default()
        };
        r.render(
            &g_sp,
            &NavRenderOptions {
                lang: Some("en"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.last_meta().title.starts_with("Rương Phía Bắc"));

        // Numeric category string ("42"), official numeric HoYoLAB ID, and numbered route stop
        // must all resolve to the localized JA label when lang is "ja".
        for (pin, expected_prefix) in [
            (
                NavPin {
                    id: "tt_num_cat".into(),
                    map_id: 2,
                    name: "Khiêu Chiến Hạn Giờ".into(),
                    category: "42".into(),
                    label_id: Some(42),
                    ..Default::default()
                },
                "時間制限挑戦",
            ),
            (
                NavPin {
                    id: "106195".into(),
                    map_id: 2,
                    name: "Khiêu Chiến (Gần cây)".into(),
                    category: "Khiêu Chiến".into(),
                    label_id: Some(42),
                    ..Default::default()
                },
                "時間制限挑戦",
            ),
            (
                NavPin {
                    id: "stop_2".into(),
                    map_id: 2,
                    name: "Khiêu Chiến Hạn Giờ #2".into(),
                    category: "Khiêu Chiến Hạn Giờ".into(),
                    label_id: Some(42),
                    stop_kind: Some("collectible".into()),
                    ..Default::default()
                },
                "時間制限挑戦 #2",
            ),
        ] {
            let g_ja = NavGuidance {
                state: NavState::Tracking,
                target: Some(pin),
                distance_m: 25.0,
                target_distance_m: Some(25.0),
                ..Default::default()
            };
            r.render(
                &g_ja,
                &NavRenderOptions {
                    lang: Some("ja"),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                r.last_meta().title.starts_with(expected_prefix),
                "expected JA title starting with {expected_prefix:?}, got {:?}",
                r.last_meta().title
            );
        }

        // Completed route section shows localized done state rather than "No target".
        let g_done = NavGuidance {
            state: NavState::Idle,
            is_route_mode: true,
            route_section_label: "S2".into(),
            route_section_done: 5,
            route_section_total: 5,
            route_section_count: 3,
            ..Default::default()
        };
        let _ = r
            .render(
                &g_done,
                &NavRenderOptions {
                    lang: Some("en"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(r.last_meta().title, "Section S2 done (5/5)");
        assert_eq!(r.last_meta().palette, HudPalette::Success);

        // A waypoint says how to get there; named or unexplained ones keep their name.
        for (name, note, want) in [
            ("Điểm dẫn hướng", "Lượn", "Lượn • 40m"),
            ("Điểm dẫn hướng", "", "Điểm dẫn hướng • 40m"),
            ("Điểm dẫn hướng", "Lượn\nqua vách đá", "Điểm dẫn hướng • 40m"),
            ("Cầu gãy", "Lượn", "Cầu gãy • 40m"),
        ] {
            let g_wp = NavGuidance {
                state: NavState::Tracking,
                is_route_mode: true,
                route_stop_kind: "waypoint".into(),
                target: Some(NavPin {
                    id: "wp".into(),
                    name: name.into(),
                    description: note.into(),
                    stop_kind: Some("waypoint".into()),
                    ..Default::default()
                }),
                distance_m: 40.0,
                target_distance_m: Some(40.0),
                ..Default::default()
            };
            let _ = r
                .render(&g_wp, &NavRenderOptions { lang: Some("vi"), ..Default::default() })
                .unwrap();
            assert_eq!(r.last_meta().title, want);
        }
    }

    #[test]
    fn spot_card_thumbnail_lru_30_and_corrupt_image_guard() {
        let mut r = NavHudRenderer::new();
        let png = encode_synthetic_png(160, 120, [68, 130, 196, 255]);
        for i in 0..35 {
            assert!(r.put_thumbnail(&format!("https://example.invalid/t_{i}.png"), &png));
        }
        assert_eq!(r.stats().thumb_cache_count, 30);

        assert!(!r.put_thumbnail("k", b""));
        assert!(!r.put_thumbnail("k", b"not-an-image-at-all"));

        let pin = NavPin {
            id: "s1".into(),
            name: "Rương".into(),
            image_url: "https://example.invalid/spot.png".into(),
            description: "Ẩn sau bụi cây ngay bên cạnh bức tượng cũ.".into(),
            ..Default::default()
        };
        let g_no_spot = NavGuidance {
            state: NavState::Arrived,
            target: Some(pin.clone()),
            distance_m: 8.0,
            target_distance_m: Some(8.0),
            show_spot_card: false,
            ..Default::default()
        };
        let h_no = r
            .render(
                &g_no_spot,
                &NavRenderOptions {
                    lang: Some("vi"),
                    ..Default::default()
                },
            )
            .unwrap()
            .height();

        assert!(r.put_thumbnail(&pin.image_url, &png));
        let g_spot = NavGuidance {
            show_spot_card: true,
            ..g_no_spot
        };
        let h_spot = r
            .render(
                &g_spot,
                &NavRenderOptions {
                    lang: Some("vi"),
                    ..Default::default()
                },
            )
            .unwrap()
            .height();
        assert!(r.last_meta().has_spot_card);
        assert!(h_spot > h_no + 40, "h_spot={h_spot}, h_no={h_no}");
    }

    #[test]
    fn guide_card_zoom_modes_layout_and_cache_cap() {
        let mut r = NavHudRenderer::new();
        let png = encode_synthetic_png(960, 600, [48, 96, 160, 255]);
        for i in 0..15 {
            assert!(r.put_guide_image(&format!("https://example.invalid/g_{i}.png"), &png));
        }
        assert_eq!(r.stats().guide_cache_count, MAX_GUIDE_CACHE_ENTRIES);

        let pin = NavPin {
            id: "gz1".into(),
            name: "Rương Thường".into(),
            map_id: 2,
            description: "Leo lên mỏm đá phía sau tượng.\nRương nằm sau bụi cây.".into(),
            image_url: "https://example.invalid/g_14.png".into(),
            ..Default::default()
        };
        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 20.0,
            target_distance_m: Some(20.0),
            route_mode: NavRouteMode::Direct,
            ..Default::default()
        };

        let compact = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_zoomed: false,
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        let zoomed = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_zoomed: true,
                    max_guide_w: Some(1344),
                    max_guide_h: Some(648),
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(zoomed.width() > compact.width() && zoomed.height() > compact.height());
    }

    #[test]
    fn non_finite_and_extreme_inputs_never_panic() {
        let mut r = NavHudRenderer::new();
        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(NavPin::new(
                "x",
                "Đoạn_tên_tiếng_Việt_siêu_dài_không_có_dấu_cách_để_kiểm_tra_cắt_dòng_UTF8_an_toàn",
                -10.0,
                0.0,
            )),
            distance_m: f64::NAN,
            target_distance_m: Some(10.0),
            delta_deg: Some(f64::INFINITY),
            ..Default::default()
        };

        assert!(matches!(
            r.render(
                &g,
                &NavRenderOptions {
                    scale: f32::NAN,
                    ..Default::default()
                }
            ),
            Err(HudError::InvalidBuffer(_))
        ));
        assert!(matches!(
            r.render(
                &g,
                &NavRenderOptions {
                    scale: f32::INFINITY,
                    ..Default::default()
                }
            ),
            Err(HudError::InvalidBuffer(_))
        ));

        let pm = r
            .render(
                &g,
                &NavRenderOptions {
                    delta_deg: Some(f64::NEG_INFINITY),
                    distance_m: Some(f64::NAN),
                    hold_progress: f32::NAN,
                    max_guide_w: Some(0),
                    max_guide_h: Some(1_000_000),
                    guide_open: true,
                    guide_zoomed: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(pm.width() > 0 && pm.height() > 0);
    }

    #[test]
    fn position_modes_clamping_and_finish_drag() {
        assert_eq!(
            POSITION_MODES,
            [
                "under_minimap",
                "right_of_minimap",
                "top_center",
                "bottom_center",
                "custom"
            ]
        );
        assert_eq!(
            NavMiniHud::norm_position_mode(Some("top_right")),
            PositionMode::UnderMinimap
        );
        assert_eq!(
            NavMiniHud::norm_custom_pos(Some([1.7, -2.0])),
            Some([0.98, 0.0])
        );
        assert_eq!(NavMiniHud::norm_custom_pos(Some([f64::NAN, 0.5])), None);

        let win = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let wa = (0, 0, 1920, 1040);

        let (ux, uy) = compute_hud_position(
            300,
            60,
            Some(win),
            PositionMode::UnderMinimap,
            false,
            Some(wa),
            None,
        );
        let (rx, ry) = compute_hud_position(
            300,
            60,
            Some(win),
            PositionMode::RightOfMinimap,
            false,
            Some(wa),
            None,
        );
        assert!(rx > ux && ry < uy);

        let (bx, by) = compute_hud_position(
            300,
            60,
            Some(win),
            PositionMode::BottomCenter,
            false,
            Some(wa),
            None,
        );
        assert!((bx + 150 - 960).abs() <= 1 && by > 700);

        let (cx, cy) = compute_hud_position(
            300,
            60,
            Some(win),
            PositionMode::Custom,
            false,
            Some(wa),
            Some([0.5, 0.25]),
        );
        assert_eq!((cx, cy), (960, 270));

        // 1440p scales custom anchor proportionally
        let (cx2, cy2) = compute_hud_position(
            300,
            60,
            Some(RectI32 {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            }),
            PositionMode::Custom,
            false,
            Some((0, 0, 2560, 1400)),
            Some([0.5, 0.25]),
        );
        assert_eq!((cx2, cy2), (1280, 360));

        // Custom without anchor falls back to under_minimap
        assert_eq!(
            compute_hud_position(
                300,
                60,
                Some(win),
                PositionMode::Custom,
                false,
                Some(wa),
                None
            ),
            (ux, uy)
        );

        // 1080p / 1440p / 3440x1440 / Gamepad clear minimap and Boss HP bar (< 0.35 * ww)
        for (ww, wh, gp) in [
            (1920, 1080, false),
            (2560, 1440, false),
            (3440, 1440, false),
            (1920, 1080, true),
        ] {
            let layout = compute_ui_layout(ww as u32, wh as u32, gp).unwrap();
            let mm = layout.minimap_rect;
            let (px, py) = compute_hud_position(
                260,
                64,
                Some(RectI32 {
                    x: 0,
                    y: 0,
                    width: ww,
                    height: wh,
                }),
                PositionMode::UnderMinimap,
                gp,
                Some((0, 0, ww, wh - 40)),
                None,
            );
            assert!(py >= mm.y + mm.height);
            assert!((px + 260) as f64 <= (ww as f64) * 0.35);
        }

        // Tight work_area 8px clamp + negative hud_w/h guard
        let (clx, cly) = compute_hud_position(
            -10,
            -20,
            Some(win),
            PositionMode::UnderMinimap,
            false,
            Some((50, 20, 380, 320)),
            None,
        );
        assert!(clx >= 58 && cly >= 28);

        // finish_drag_to_custom
        let drag_pos = finish_drag_to_custom(
            RectI32 {
                x: 960,
                y: 270,
                width: 300,
                height: 60,
            },
            Some(win),
            (1920, 1080),
        )
        .unwrap();
        assert!((drag_pos[0] - 0.5).abs() < 1e-6 && (drag_pos[1] - 0.25).abs() < 1e-6);
    }

    fn gui_counts() -> (u32, u32) {
        // SAFETY: Process pseudo-handle query for GDI/USER object leak assertions.
        unsafe {
            let proc = GetCurrentProcess();
            (
                GetGuiResources(proc, GR_GDIOBJECTS),
                GetGuiResources(proc, GR_USEROBJECTS),
            )
        }
    }

    fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F, msg: &str) {
        let deadline = Instant::now() + timeout;
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for: {msg}");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn wait_render<F: FnMut() -> bool>(hud: &NavMiniHud, pred: F, msg: &str) {
        assert!(
            hud.wait_until_render(Duration::from_secs(15), pred),
            "timed out waiting for: {msg}"
        );
    }

    #[test]
    fn nav_mini_hud_offscreen_wda_dib_reuse_guide_zoom_and_zero_leaks() {
        let hud = NavMiniHud::new(NavHudConfig {
            position_mode: PositionMode::UnderMinimap,
            lang: Some("vi".to_owned()),
            guide_zoom_mode: GuideZoomMode::Cycle,
            screen_offset: (-20000, -20000),
            ..Default::default()
        });

        // Lazy startup invariant: no thread or HWND until update/edit
        assert!(!hud.is_thread_running());
        assert_eq!(hud.hwnd(), None);

        let png = encode_synthetic_png(640, 400, [48, 96, 160, 255]);
        let pin_a = NavPin {
            id: "gz1".into(),
            name: "Rương Thường".into(),
            map_id: 2,
            lat: -25.0,
            lng: 0.0,
            description: "Mở rương dưới gốc cây.".into(),
            image_url: "https://example.invalid/gz1.png".into(),
            ..Default::default()
        };
        let pin_b = NavPin {
            id: "gz2".into(),
            name: "Câu đố nhỏ".into(),
            map_id: 2,
            lat: -35.0,
            lng: 0.0,
            description: "Đẩy hòn đá vào bệ.".into(),
            image_url: "https://example.invalid/gz2.png".into(),
            ..Default::default()
        };
        assert!(hud.put_guide_image(&pin_a.image_url, &png));
        assert!(hud.put_guide_image(&pin_b.image_url, &png));

        let g_a = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin_a),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            delta_deg: Some(25.0),
            ..Default::default()
        };
        let win = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let wa = (0, 0, 1920, 1040);

        assert!(hud.update(
            g_a.clone(),
            Some(win),
            Some(wa),
            None,
            None,
            None,
            None,
            0.0,
            None,
            None
        ));
        wait_render(
            &hud,
            || hud.is_visible() && hud.surface_realloc_count() >= 1,
            "initial HUD present",
        );

        let hwnd = hud.hwnd().expect("off-screen NavMiniHud must spawn HWND");
        crate::layered::assert_hwnd_offscreen_from_virtual_desktop(hwnd);
        assert!(hud.wda_refresh_count() >= 1);
        let ex_style =
            unsafe { GetWindowLongPtrW(HWND(hwnd as *mut c_void), GWL_EXSTYLE) } as u32;
        assert_eq!(ex_style, EX_STYLE_CLICK_THROUGH);
        assert_eq!(
            get_window_display_affinity(hwnd),
            Some(WDA_EXCLUDEFROMCAPTURE)
        );

        let (gdi_base, user_base) = gui_counts();
        let reallocs_first = hud.surface_realloc_count();
        assert_eq!(reallocs_first, 1);

        // Toggle 0x8015 capture visibility
        hud.set_capture_visible(true);
        wait_until(
            Duration::from_secs(15),
            || get_window_display_affinity(hwnd) == Some(WDA_NONE),
            "WDA_NONE",
        );
        hud.set_capture_visible(false);
        wait_until(
            Duration::from_secs(15),
            || get_window_display_affinity(hwnd) == Some(WDA_EXCLUDEFROMCAPTURE),
            "WDA_EXCLUDEFROMCAPTURE",
        );

        // Rotate angle -> DIBSection reused (realloc_count unchanged)
        let g_rot = NavGuidance {
            delta_deg: Some(120.0),
            ..g_a
        };
        assert!(hud.update(
            g_rot,
            Some(win),
            Some(wa),
            None,
            None,
            None,
            None,
            0.0,
            None,
            None
        ));
        wait_render(
            &hud,
            || hud.last_render_meta().angle_bucket == NavHudRenderer::quantize_angle_bucket(Some(120.0)),
            "rotated badge render",
        );
        assert_eq!(hud.surface_realloc_count(), reallocs_first);

        // Cycle guide zoom state machine + target switch reset + hide() reset
        assert!(hud.toggle_guide() && hud.is_guide_open() && !hud.is_guide_zoomed());
        wait_render(
            &hud,
            || hud.last_render_meta().guide_open && !hud.last_render_meta().guide_zoomed,
            "compact guide card render",
        );

        assert!(hud.toggle_guide() && hud.is_guide_open() && hud.is_guide_zoomed());
        wait_render(
            &hud,
            || hud.last_render_meta().guide_zoomed,
            "zoomed guide card render",
        );

        assert!(!hud.toggle_guide() && !hud.is_guide_open() && !hud.is_guide_zoomed());
        wait_render(
            &hud,
            || !hud.last_render_meta().guide_open,
            "guide closed render",
        );

        hud.set_guide_open(true, Some(true));
        let g_b = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin_b),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            delta_deg: Some(0.0),
            ..Default::default()
        };
        assert!(hud.update(
            g_b,
            Some(win),
            Some(wa),
            None,
            None,
            None,
            None,
            0.0,
            None,
            None
        ));
        wait_render(
            &hud,
            || hud.is_guide_open() && !hud.is_guide_zoomed() && hud.last_render_meta().title.contains("Câu đố nhỏ"),
            "target switch reset guide_zoomed",
        );

        hud.set_guide_open(false, None);
        assert_eq!(hud.set_guide_zoom_mode("compact"), GuideZoomMode::Compact);
        assert!(hud.toggle_guide() && !hud.is_guide_zoomed());
        assert!(!hud.toggle_guide() && !hud.is_guide_open());

        assert_eq!(hud.set_guide_zoom_mode("large"), GuideZoomMode::Large);
        assert!(hud.toggle_guide() && hud.is_guide_zoomed());

        // Edit mode clears WS_EX_TRANSPARENT and ignores WM_APP_HIDE
        assert!(hud.set_edit_mode(true));
        wait_render(
            &hud,
            || {
                let st = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut c_void), GWL_EXSTYLE) } as u32;
                (st & WS_EX_TRANSPARENT.0) == 0
            },
            "edit mode interactive style",
        );
        crate::layered::assert_hwnd_offscreen_from_virtual_desktop(hwnd);
        let hide_seq_before = hud.hide_ack_seq();
        assert!(hud.hide());
        wait_render(
            &hud,
            || hud.hide_ack_seq() > hide_seq_before,
            "WM_APP_HIDE processed during edit mode",
        );
        assert!(hud.is_visible(), "WM_APP_HIDE must be ignored during edit mode");

        assert!(!hud.set_edit_mode(false));
        wait_render(
            &hud,
            || {
                let st = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut c_void), GWL_EXSTYLE) } as u32;
                (st & WS_EX_TRANSPARENT.0) != 0
            },
            "edit mode click-through restored",
        );

        assert!(hud.hide());
        wait_render(
            &hud,
            || !hud.is_visible() && !hud.is_guide_zoomed(),
            "hud hidden",
        );

        hud.close();
        assert_eq!(hud.hwnd(), None);
        assert!(!hud.is_visible());

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut counts = gui_counts();
        while (counts.0 > gdi_base || counts.1 > user_base) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            counts = gui_counts();
        }
        assert!(
            counts.0 <= gdi_base,
            "GDI handle leak: before={gdi_base}, after={}",
            counts.0
        );
        assert!(
            counts.1 <= user_base,
            "USER handle leak: before={user_base}, after={}",
            counts.1
        );
    }

    #[test]
    fn circular_smoother_exact_180_reversal_converges_within_30_steps() {
        let pairs = [(0.0, 180.0), (180.0, 0.0), (90.0, -90.0), (45.0, -135.0)];
        for (start, target) in pairs {
            // Default alpha = 0.35, deadband = 1.5
            let mut sm = CircularAngleSmoother::default();
            sm.update(Some(start));
            let first = sm.update(Some(target)).expect("first step");
            let moved_from_start = wrap_deg_signed(first - start).abs();
            assert!(
                moved_from_start > 10.0,
                "alpha=0.35 stalled on first step {start}->{target}: first={first}"
            );
            for _ in 1..30 {
                sm.step();
            }
            let final_val = sm.value().expect("final value");
            let err = wrap_deg_signed(final_val - target).abs();
            assert!(
                err < 2.0,
                "alpha=0.35 failed to converge within 30 steps ({start}->{target}): val={final_val}, err={err}"
            );

            // Also verify alpha = 0.25 and alpha = 0.10 escape antipodal stall
            let mut sm_25 = CircularAngleSmoother::new(0.25, 1.5);
            sm_25.update(Some(start));
            for _ in 0..30 {
                sm_25.update(Some(target));
            }
            let err_25 = wrap_deg_signed(sm_25.value().unwrap() - target).abs();
            assert!(
                err_25 < 2.0,
                "alpha=0.25 failed to converge within 30 steps ({start}->{target}): err={err_25}"
            );

            let mut sm_10 = CircularAngleSmoother::new(0.10, 1.5);
            sm_10.update(Some(start));
            for _ in 0..30 {
                sm_10.update(Some(target));
            }
            let err_10_mid = wrap_deg_signed(sm_10.value().unwrap() - target).abs();
            assert!(
                err_10_mid < 35.0,
                "alpha=0.10 stalled at 180 ({start}->{target}): err={err_10_mid}"
            );
            for _ in 0..30 {
                sm_10.step();
            }
            let err_10_end = wrap_deg_signed(sm_10.value().unwrap() - target).abs();
            assert!(
                err_10_end < 2.0,
                "alpha=0.10 failed to converge by 60 steps ({start}->{target}): err={err_10_end}"
            );
        }
    }

    #[test]
    fn steady_state_lru_hits_have_zero_unbounded_growth() {
        // 1. ByteBoundedBadgeLru steady-state hit endurance + LRU order check
        let mut badge_lru = ByteBoundedBadgeLru::new(MAX_BADGE_CACHE_BYTES);
        let keys: Vec<BadgeKey> = (0..90)
            .map(|bucket| BadgeKey {
                palette: HudPalette::Info,
                bucket,
                directional: true,
                lock_on: false,
                behind: false,
                badge_px: 36,
            })
            .collect();
        for k in &keys {
            let pm = Pixmap::new(36, 36).unwrap();
            badge_lru.insert(k.clone(), pm);
        }
        let badge_cap_before = badge_lru.map.capacity();
        for i in 0..60_000 {
            assert!(badge_lru.get(&keys[i % keys.len()]).is_some());
        }
        assert_eq!(badge_lru.len(), 90);
        assert_eq!(badge_lru.map.capacity(), badge_cap_before);
        assert_eq!(badge_lru.bytes(), 90 * 36 * 36 * 4);
        assert_eq!(badge_lru.evictions(), 0);

        // Verify LRU eviction accuracy after heavy hit cycling
        let mut small_badge = ByteBoundedBadgeLru::new(2 * 4 * 4 * 4);
        let k_a = BadgeKey {
            palette: HudPalette::Info,
            bucket: 0,
            directional: true,
            lock_on: false,
            behind: false,
            badge_px: 4,
        };
        let k_b = BadgeKey {
            bucket: 1,
            ..k_a.clone()
        };
        let k_c = BadgeKey {
            bucket: 2,
            ..k_a.clone()
        };
        small_badge.insert(k_a.clone(), Pixmap::new(4, 4).unwrap());
        small_badge.insert(k_b.clone(), Pixmap::new(4, 4).unwrap());
        for _ in 0..1000 {
            assert!(small_badge.get(&k_a).is_some());
        }
        small_badge.insert(k_c.clone(), Pixmap::new(4, 4).unwrap());
        assert!(small_badge.get(&k_a).is_some());
        assert!(small_badge.get(&k_b).is_none());
        assert!(small_badge.get(&k_c).is_some());

        // 2. LruMap steady-state hit endurance + zero-clone borrowed lookup + eviction order
        let mut lru: LruMap<String, usize> = LruMap::new(32);
        let str_keys: Vec<String> = (0..32).map(|i| format!("key_{i}")).collect();
        for (idx, k) in str_keys.iter().enumerate() {
            lru.insert(k.clone(), idx);
        }
        let lru_cap_before = lru.map.capacity();
        for i in 0..60_000 {
            let k = str_keys[i % str_keys.len()].as_str();
            assert_eq!(lru.get(k), Some(&(i % str_keys.len())));
        }
        assert_eq!(lru.len(), 32);
        assert_eq!(lru.map.capacity(), lru_cap_before);
        // Touch key_0 so key_1 becomes LRU victim
        assert_eq!(lru.get("key_0"), Some(&0));
        lru.insert("key_new".to_owned(), 999);
        assert_eq!(lru.len(), 32);
        assert_eq!(lru.get("key_0"), Some(&0));
        assert_eq!(lru.get("key_1"), None);

        // 3. NavHudRenderer::render_into over 54,000 steady-state frames
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("p_steady", "Rương Hiếm Đồng Bằng Phong Khởi", -28.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![pin]);
        let g = ctrl.compute_guidance(0.0, 0.0, Some(45.0), 2, None, false, "TRACKING", "");
        let mut buf = Vec::new();

        for deg in (0..360).step_by(4) {
            let rel = ((deg + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render_into(&g, &opts, &mut buf).unwrap();
        }

        let card_cap = r.card_cache.map.capacity();
        let badge_cap = r.badge_cache.map.capacity();
        let radar_cap = r.radar_cache.map.capacity();
        let shapes_warm = r.stats().text_shape_calls;

        for i in 0..54_000 {
            let rel = (((i * 4) + 180) % 360 - 180) as f64;
            let opts = NavRenderOptions {
                delta_deg: Some(rel),
                lang: Some("vi"),
                ..Default::default()
            };
            r.render_into(&g, &opts, &mut buf).unwrap();
            assert!(r.last_meta().card_cache_hit);
            assert!(r.last_meta().badge_cache_hit);
        }

        let after = r.stats();
        assert_eq!(r.card_cache.map.capacity(), card_cap);
        assert_eq!(r.badge_cache.map.capacity(), badge_cap);
        assert_eq!(r.radar_cache.map.capacity(), radar_cap);
        assert_eq!(after.card_builds, 1);
        assert_eq!(after.badge_builds, 90);
        assert_eq!(after.text_shape_calls, shapes_warm);
        assert_eq!(after.badge_evictions, 0);
    }

    #[test]
    fn animated_gif_decode_layer2_compositing_and_zero_card_rebuild() {
        let mut r = NavHudRenderer::new();
        let gif = encode_synthetic_gif(
            160,
            120,
            &[
                ([220, 40, 40, 255], 100),
                ([40, 220, 40, 255], 100),
                ([40, 40, 220, 255], 100),
            ],
        );
        let pin = NavPin {
            id: "gif1".into(),
            name: "Rương GIF".into(),
            map_id: 2,
            description: "Đi theo đường hầm phía dưới.".into(),
            image_url: "https://example.invalid/anim.gif".into(),
            ..Default::default()
        };
        assert!(r.put_guide_image(&pin.image_url, &gif));
        assert_eq!(r.stats().thumb_cache_count, 1);
        assert_eq!(r.stats().guide_cache_count, 1);

        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 30.0,
            target_distance_m: Some(30.0),
            delta_deg: Some(15.0),
            ..Default::default()
        };

        let pm0 = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_frame_index: 0,
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().guide_animated);
        assert_eq!(r.last_meta().guide_frame_index, 0);
        assert_alpha_and_pm_integrity(&pm0, r.last_meta().badge_rect, "gif_frame_0");
        let builds_after_0 = r.stats().card_builds;
        let shapes_after_0 = r.stats().text_shape_calls;
        assert_eq!(builds_after_0, 1);

        let pm1 = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_frame_index: 1,
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().card_cache_hit);
        assert!(r.last_meta().guide_animated);
        assert_eq!(r.last_meta().guide_frame_index, 1);
        assert_eq!(r.stats().card_builds, builds_after_0);
        assert_eq!(r.stats().text_shape_calls, shapes_after_0);

        let pm2 = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_frame_index: 2,
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(r.last_meta().card_cache_hit);
        assert_eq!(r.last_meta().guide_frame_index, 2);
        assert_eq!(r.stats().card_builds, builds_after_0);
        assert_ne!(pm0.data(), pm1.data());
        assert_ne!(pm1.data(), pm2.data());
        assert_ne!(pm0.data(), pm2.data());

        // Zoomed guide also switches frames on Layer 2 without rebuilding Layer 1
        let pmz0 = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_zoomed: true,
                    guide_frame_index: 0,
                    max_guide_w: Some(1000),
                    max_guide_h: Some(600),
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        let pmz1 = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_zoomed: true,
                    guide_frame_index: 1,
                    max_guide_w: Some(1000),
                    max_guide_h: Some(600),
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(pmz0.width() > pm0.width());
        assert!(r.last_meta().card_cache_hit);
        assert_eq!(r.stats().card_builds, 2);
        assert_ne!(pmz0.data(), pmz1.data());
    }

    #[test]
    fn animated_gif_streaming_preserves_all_frames_exact_delays_and_low_ram() {
        let frames_spec: Vec<([u8; 4], u32)> = (0..100)
            .map(|i| {
                let c = ((i * 2) % 250) as u8;
                ([c, 255 - c, 128, 255], 40)
            })
            .collect();
        let gif = encode_synthetic_gif(32, 24, &frames_spec);
        let bundle = decode_guide_bundle(&gif).expect("decode 100-frame gif");
        let GuideMedia::Animated(anim) = bundle.media else {
            panic!("expected animated guide media");
        };
        let uncompressed_100_bytes = 100 * 32 * 24 * 4;
        assert!(anim.nbytes() <= MAX_GUIDE_ANIM_BYTES);
        assert!(
            anim.nbytes() < uncompressed_100_bytes,
            "streaming nbytes={} should stay below 100 uncompressed frames ({uncompressed_100_bytes})",
            anim.nbytes()
        );

        let mut player = StreamingAnimPlayer::new(1, Arc::clone(&anim));
        let mut total_ms = u64::from(player.current_delay_ms);
        assert_eq!(player.frame_index, 0);
        for expected_idx in 1..100 {
            let (idx, delay) = player.step_next();
            assert_eq!(idx, expected_idx);
            assert_eq!(delay, 40);
            total_ms += u64::from(delay);
        }
        assert_eq!(total_ms, 4000);

        // Seamless loop wrap from frame 99 back to frame 0
        let (wrap_idx, wrap_delay) = player.step_next();
        assert_eq!(wrap_idx, 0);
        assert_eq!(wrap_delay, 40);

        // Browser-parity delay normalization
        assert_eq!(normalize_frame_delay_ms(Delay::from_numer_denom_ms(0, 1)), 100);
        assert_eq!(normalize_frame_delay_ms(Delay::from_numer_denom_ms(10, 1)), 100);
        assert_eq!(normalize_frame_delay_ms(Delay::from_numer_denom_ms(16, 1)), 16);
        assert_eq!(normalize_frame_delay_ms(Delay::from_numer_denom_ms(40, 1)), 40);
        assert_eq!(normalize_frame_delay_ms(Delay::from_numer_denom_ms(9999, 1)), 5000);
    }

    #[test]
    fn guide_error_status_renders_image_failed_instead_of_hanging_loading() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin {
            id: "err1".into(),
            name: "Ghim Lỗi".into(),
            map_id: 2,
            image_url: "https://example.invalid/broken.gif".into(),
            ..Default::default()
        };
        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            ..Default::default()
        };

        for lang in ["vi", "en"] {
            let pm_err = r
                .render(
                    &g,
                    &NavRenderOptions {
                        lang: Some(lang),
                        guide_open: true,
                        guide_status: "error",
                        ..Default::default()
                    },
                )
                .unwrap();
            let pm_load = r
                .render(
                    &g,
                    &NavRenderOptions {
                        lang: Some(lang),
                        guide_open: true,
                        guide_status: "loading",
                        ..Default::default()
                    },
                )
                .unwrap();
            let pm_empty = r
                .render(
                    &g,
                    &NavRenderOptions {
                        lang: Some(lang),
                        guide_open: true,
                        guide_status: "empty",
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_ne!(pm_err.data(), pm_load.data());
            assert_ne!(pm_err.data(), pm_empty.data());
        }
    }

    #[test]
    fn guide_text_names_the_pin_source_for_third_party_pins() {
        assert_eq!(guide_source_name("107596", "hoyolab", "zh-hans"), "HoYoLAB");
        assert_eq!(guide_source_name("107596", "", "en"), "HoYoLAB");
        assert_eq!(guide_source_name("107596", "miyoushe", "zh-hans"), "米游社");
        assert_eq!(guide_source_name("107596", "miyoushe", "en"), "Miyoushe");
        assert_eq!(guide_source_name("appsample:15130", "miyoushe", "en"), "AppSample");
        assert_eq!(guide_source_name("kongying:560", "kongying", "en"), "Kongying");
        for lang in ["vi", "en"] {
            for key in ["hud.guide.empty", "hud.guide.loading", "hud.guide.image_failed"] {
                let s = gh_core::i18n::t_lang(key, Some(lang), &[("source", "AppSample")]);
                assert!(
                    s.contains("AppSample") && !s.contains("HoYoLAB") && !s.contains("{source}"),
                    "{lang} {key}: {s}"
                );
            }
        }

        // Wiring: the same empty Guide card must read differently for a HoYoLAB and an AppSample pin.
        let mut r = NavHudRenderer::new();
        let mut render_for = |id: &str| {
            let g = NavGuidance {
                state: NavState::Tracking,
                target: Some(NavPin {
                    id: id.into(),
                    name: "Ghim".into(),
                    map_id: 2,
                    ..Default::default()
                }),
                distance_m: 35.0,
                target_distance_m: Some(35.0),
                ..Default::default()
            };
            r.render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_status: "empty",
                    ..Default::default()
                },
            )
            .unwrap()
            .data()
            .to_vec()
        };
        let hoyolab = render_for("107596");
        let appsample = render_for("appsample:15130");
        assert_ne!(hoyolab, appsample, "empty Guide card text must name the pin's source");
    }

    #[test]
    fn guide_footer_shows_the_suggestion_position_and_next_hotkey() {
        for lang in ["vi", "en"] {
            let s = gh_core::i18n::t_lang(
                "hud.guide.suggestion_hint",
                Some(lang),
                &[("index", "2"), ("total", "5"), ("hotkey", "Alt+N")],
            );
            assert!(s.contains("2/5") && s.contains("Alt+N") && !s.contains('{'), "{lang}: {s}");
        }

        let pin = NavPin { id: "appsample:9".into(), name: "Ghim".into(), map_id: 2, ..Default::default() };
        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            ..Default::default()
        };
        // The position only shows while its pin is the target.
        let raw = ("appsample:9".to_owned(), 2, 5);
        assert_eq!(guide_suggestion_for_target(Some(&raw), &g), Some((2, 5)));
        let other = ("appsample:8".to_owned(), 2, 5);
        assert_eq!(guide_suggestion_for_target(Some(&other), &g), None);
        assert_eq!(guide_suggestion_for_target(None, &g), None);

        let mut r = NavHudRenderer::new();
        let mut render_with = |suggestion: Option<(usize, usize)>| {
            r.render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_status: "ready",
                    guide_hotkey_label: "Alt+H",
                    guide_suggestion: suggestion,
                    guide_next_hotkey_label: "Alt+N",
                    ..Default::default()
                },
            )
            .unwrap()
            .data()
            .to_vec()
        };
        let plain = render_with(None);
        let single = render_with(Some((1, 1)));
        let second = render_with(Some((2, 5)));
        let third = render_with(Some((3, 5)));
        assert_eq!(plain, single, "a single guide needs no position hint");
        assert_ne!(plain, second, "several suggestions show the position hint");
        assert_ne!(second, third, "the hint follows the shown suggestion");
        let h_plain = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_status: "ready",
                    guide_hotkey_label: "Alt+H",
                    guide_suggestion: None,
                    guide_next_hotkey_label: "Alt+N",
                    ..Default::default()
                },
            )
            .unwrap()
            .height();
        let h_multi = r
            .render(
                &g,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_status: "ready",
                    guide_hotkey_label: "Alt+H",
                    guide_suggestion: Some((2, 5)),
                    guide_next_hotkey_label: "Alt+N",
                    ..Default::default()
                },
            )
            .unwrap()
            .height();
        assert!(
            h_multi > h_plain,
            "suggestion tip and Alt+H hint must render on 2 separate lines (h_plain={h_plain}, h_multi={h_multi})"
        );

        let pin_img = NavPin {
            id: "appsample:10".into(),
            name: "Ghim".into(),
            map_id: 2,
            image_url: "https://example.invalid/guide.png".into(),
            ..Default::default()
        };
        let g_img = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin_img),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            ..Default::default()
        };
        let h_loading = r
            .render(
                &g_img,
                &NavRenderOptions {
                    lang: Some("vi"),
                    guide_open: true,
                    guide_status: "loading",
                    guide_hotkey_label: "Alt+H",
                    ..Default::default()
                },
            )
            .unwrap()
            .height();
        assert!(
            h_loading > h_plain + 100,
            "loading guide image must reserve steady 16:9 placeholder box (h_plain={h_plain}, h_loading={h_loading})"
        );
    }

    #[test]
    fn nav_mini_hud_offscreen_advances_animated_gif_frames_without_dib_realloc() {
        let hud = NavMiniHud::new(NavHudConfig {
            position_mode: PositionMode::UnderMinimap,
            lang: Some("vi".to_owned()),
            guide_zoom_mode: GuideZoomMode::Cycle,
            screen_offset: (-20000, -20000),
            ..Default::default()
        });
        let (gdi_base, user_base) = gui_counts();

        let gif = encode_synthetic_gif(
            120,
            90,
            &[
                ([240, 50, 50, 255], 40),
                ([50, 240, 50, 255], 40),
                ([50, 50, 240, 255], 40),
            ],
        );
        let pin = NavPin {
            id: "gif_live".into(),
            name: "Ghim Ảnh Động".into(),
            map_id: 2,
            lat: -25.0,
            lng: 0.0,
            description: "Xem GIF chạy trên HUD.".into(),
            image_url: "https://example.invalid/live.gif".into(),
            ..Default::default()
        };
        assert!(hud.put_guide_image(&pin.image_url, &gif));

        let g = NavGuidance {
            state: NavState::Tracking,
            target: Some(pin),
            distance_m: 35.0,
            target_distance_m: Some(35.0),
            delta_deg: Some(15.0),
            ..Default::default()
        };
        let win = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let wa = (0, 0, 1920, 1040);

        assert!(hud.set_guide_open(true, None));
        assert!(hud.update(g, Some(win), Some(wa), None, None, None, None, 0.0, None, None));
        wait_render(
            &hud,
            || hud.is_visible() && hud.last_render_meta().guide_animated,
            "animated guide card visible",
        );
        let reallocs_open = hud.surface_realloc_count();
        wait_render(
            &hud,
            || hud.last_render_meta().guide_frame_index > 0,
            "animated guide frame advances via render timer",
        );
        assert_eq!(hud.surface_realloc_count(), reallocs_open);

        hud.close();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut counts = gui_counts();
        while (counts.0 > gdi_base || counts.1 > user_base) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            counts = gui_counts();
        }
        assert!(counts.0 <= gdi_base, "GDI handle leak");
        assert!(counts.1 <= user_base, "USER handle leak");
    }

    #[test]
    fn hover_fade_controller_fades_restores_and_stays_opaque_when_suppressed() {
        let mut fade = HoverFadeController::default();
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);
        assert_eq!(fade.faded_alpha(), HOVER_FADE_MIN_ALPHA);
        assert!(fade.is_enabled());

        // Not hovered at full alpha -> no change
        assert_eq!(fade.tick(false, false), None);
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);

        // Hover smoothly fades down step-by-step to faded_alpha
        let mut prev = fade.current_alpha();
        let mut steps_down = 0usize;
        while let Some(a) = fade.tick(true, false) {
            assert!(a < prev, "expected monotonic fade down: {a} < {prev}");
            assert!(a >= HOVER_FADE_MIN_ALPHA);
            prev = a;
            steps_down += 1;
            assert!(steps_down <= 20, "fade down should settle promptly");
        }
        assert!(steps_down >= 2, "fade down must be smooth, not instant");
        assert_eq!(fade.current_alpha(), HOVER_FADE_MIN_ALPHA);
        assert_eq!(fade.tick(true, false), None);

        // Leave smoothly restores step-by-step to full_alpha
        let mut prev_up = fade.current_alpha();
        let mut steps_up = 0usize;
        while let Some(a) = fade.tick(false, false) {
            assert!(a > prev_up, "expected monotonic restore: {a} > {prev_up}");
            assert!(a <= fade.full_alpha());
            prev_up = a;
            steps_up += 1;
            assert!(steps_up <= 20, "fade restore should settle promptly");
        }
        assert!(steps_up >= 2, "fade restore must be smooth, not instant");
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);

        // Suppressed (edit mode or expanded guide card) stays opaque even when hovered
        assert_eq!(fade.tick(true, true), None);
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);

        // If suppressed while partially faded, restores to full opacity immediately
        let mid = fade.tick(true, false).expect("partial fade");
        assert!(mid < HOVER_FADE_FULL_ALPHA);
        assert_eq!(fade.tick(true, true), Some(HOVER_FADE_FULL_ALPHA));
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);

        // Disabled auto-fade stays opaque
        fade.set_enabled(false);
        assert_eq!(fade.tick(true, false), None);
        assert_eq!(fade.current_alpha(), HOVER_FADE_FULL_ALPHA);

        // Screen-rect hit-testing boundaries
        let rect = RectI32 {
            x: 100,
            y: 200,
            width: 260,
            height: 64,
        };
        assert!(point_in_rect(100, 200, rect));
        assert!(point_in_rect(359, 263, rect));
        assert!(!point_in_rect(99, 200, rect));
        assert!(!point_in_rect(360, 263, rect));
        assert!(!point_in_rect(100, 264, rect));
        assert!(!point_in_rect(
            100,
            200,
            RectI32 {
                x: 100,
                y: 200,
                width: 0,
                height: 64
            }
        ));
    }

    fn offscreen_inputs(guidance: Option<NavGuidance>) -> OffscreenInputs {
        OffscreenInputs {
            visible: true,
            guidance,
            win_rect: Some(RectI32 {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            }),
            work_area: Some((0, 0, 2560, 1440)),
            pos_mode: PositionMode::UnderMinimap,
            custom_pos: None,
            user_scale: 1.0,
            gamepad_mode: false,
            lang: Some("vi".to_owned()),
            hotkey_label: "Alt+F".to_owned(),
            guide_label: "Alt+G".to_owned(),
            layout_label: "Alt+F3".to_owned(),
            hold_progress: 0.0,
            spot_image: None,
            flash_request: FlashRequest::default(),
            guide_open: false,
            guide_zoomed: false,
            guide_zoom_mode: GuideZoomMode::Cycle,
            guide_status: String::new(),
            guide_suggestion: None,
            guide_next_label: String::new(),
            map_provider: String::new(),
            edit_mode: false,
            video_follow: VideoFollowHudState::default(),
            label_resolver: (None, 0),
        }
    }

    fn tracking_to(id: &str, delta_deg: f64) -> NavGuidance {
        NavGuidance {
            state: NavState::Tracking,
            target: Some(NavPin {
                id: id.into(),
                name: format!("Ghim {id}"),
                ..Default::default()
            }),
            distance_m: 40.0,
            target_distance_m: Some(40.0),
            delta_deg: Some(delta_deg),
            is_locked_on: true,
            ..Default::default()
        }
    }

    fn new_offscreen() -> NavHudOffscreen {
        NavHudOffscreen::new(Arc::new(Mutex::new(NavHudImageCache::new())))
    }

    #[test]
    fn offscreen_needle_glides_evenly_whatever_the_callers_frame_rate() {
        // The needle turns 30° toward a far target (100 m, where its spring is stiffest). Drawn
        // at 20 fps (one call per 50 ms), each frame's move must shrink steadily as it settles,
        // as in the window: one 50 ms spring step per frame instead lurches (big, small, big).
        let far = |delta_deg: f64| {
            let mut g = tracking_to("101", delta_deg);
            g.distance_m = 100.0;
            g.target_distance_m = Some(100.0);
            g
        };
        let needle_after = |frame_s: f64| {
            let mut off = new_offscreen();
            off.render(offscreen_inputs(Some(far(0.0))), 0.0, (2560, 1440))
                .unwrap();
            let mut angles = Vec::new();
            let mut t = 0.0;
            while t < 0.5 {
                t += frame_s;
                off.render(offscreen_inputs(Some(far(30.0))), t, (2560, 1440))
                    .unwrap();
                angles.push(off.needle_deg().unwrap());
            }
            angles
        };
        for frame_s in [0.05, 1.0 / 60.0] {
            let angles = needle_after(frame_s);
            let moves: Vec<f64> = angles.windows(2).map(|w| w[1] - w[0]).collect();
            let peak = moves
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(i, _)| i)
                .unwrap();
            assert!(
                moves[peak..].windows(2).all(|w| w[1] <= w[0] + 1e-9),
                "uneven needle moves at {frame_s} s frames: {moves:?}"
            );
            assert!(
                angles.iter().all(|a| *a <= 30.0 + 1e-6),
                "overshoot at {frame_s} s frames: {angles:?}"
            );
            assert!((angles.last().unwrap() - 30.0).abs() < 1.5, "{angles:?}");
        }
    }

    #[test]
    fn offscreen_flash_lasts_its_own_duration_on_the_callers_clock() {
        // Every flash call is kept as a request, so the window letting it expire on the wall
        // clock does not hide it from off-screen rendering.
        let hud = NavMiniHud::new(NavHudConfig::default());
        hud.flash("  Đã   khóa mục tiêu ", HudPalette::Info, 2.8);
        let locked = hud.shared.lock().unwrap().flash_request.clone();
        assert_eq!(locked.seq, 1);
        assert_eq!(
            locked.flash,
            Some(("Đã khóa mục tiêu".to_owned(), HudPalette::Info, 2.8))
        );
        hud.shared.lock().unwrap().flash = None;
        assert_eq!(hud.shared.lock().unwrap().flash_request.seq, 1);

        let mut off = new_offscreen();
        assert_eq!(off.track_flash(&FlashRequest::default(), 0.0), None);
        // Seen first at 10 s, it shows until 12.8 s on this clock, however far apart frames are.
        assert!(off.track_flash(&locked, 10.0).is_some());
        assert!(off.track_flash(&locked, 12.7).is_some());
        assert_eq!(off.track_flash(&locked, 12.8), None);
        // Seeing the same request again later does not start it over.
        assert_eq!(off.track_flash(&locked, 13.0), None);

        // A new flash replaces the old one at once, and a clear removes it at once.
        hud.flash("Mục tiêu kế", HudPalette::Warning, 2.0);
        let next = hud.shared.lock().unwrap().flash_request.clone();
        assert_eq!(
            off.track_flash(&next, 14.0),
            Some(("Mục tiêu kế".to_owned(), HudPalette::Warning))
        );
        hud.flash("", HudPalette::Info, 1.0);
        let cleared = hud.shared.lock().unwrap().flash_request.clone();
        assert_eq!(cleared.seq, 3);
        assert_eq!(off.track_flash(&cleared, 14.1), None);
    }

    /// Ticket 7: the Spot Card looked small on a 3840x1200 screen and could not be resized.
    #[test]
    fn player_size_scales_every_card_and_keeps_it_inside_the_window() {
        let png = encode_synthetic_png(64, 40, [48, 96, 160, 255]);
        let mut guidance = tracking_to("101", 8.0);
        guidance.show_spot_card = true;
        if let Some(t) = guidance.target.as_mut() {
            t.image_url = "https://example.invalid/size.png".into();
            t.description = "Above the pipes, on the ceiling, behind the third statue. ".repeat(14);
        }
        let new_render = || {
            let mut off = new_offscreen();
            assert!(off.renderer.put_guide_image("https://example.invalid/size.png", &png));
            off.last_target_id = Some("101".to_owned());
            let guidance = &guidance;
            move |(w, h): (i32, i32), user_scale: f64, guide: Option<bool>| {
                let mut inputs = offscreen_inputs(Some(guidance.clone()));
                inputs.win_rect = Some(RectI32 { x: 0, y: 0, width: w, height: h });
                inputs.work_area = Some((0, 0, w, h));
                inputs.user_scale = user_scale;
                inputs.guide_open = guide.is_some();
                inputs.guide_zoomed = guide == Some(true);
                inputs.guide_label = "Alt+H".to_owned();
                inputs.guide_next_label = "Alt+N".to_owned();
                inputs.guide_suggestion = Some(("101".to_owned(), 1, 4));
                off.render(inputs, 1.0, (w, h)).expect("frame")
            }
        };
        let cards = [None, Some(false), Some(true)];
        std::thread::scope(|scope| {
            for win in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 1200), (3840, 2160)] {
                let new_render = &new_render;
                scope.spawn(move || {
                    let mut render = new_render();
                    for guide in cards {
                        let f = render(win, 2.0, guide);
                        let (right, bottom) = (f.x + f.width as i32, f.y + f.height as i32);
                        assert!(
                            f.x >= 0 && f.y >= 0 && right <= win.0 && bottom <= win.1,
                            "{win:?} {guide:?}: {}x{} at {},{}",
                            f.width,
                            f.height,
                            f.x,
                            f.y
                        );
                    }
                });
            }
        });
        let mut render = new_render();
        for guide in cards {
            let normal = render((3840, 1200), 1.0, guide).width;
            for size in [0.8, 1.5] {
                let ratio = f64::from(render((3840, 1200), size, guide).width) / f64::from(normal);
                assert!((ratio - size).abs() < 0.02, "{guide:?}: {ratio}x instead of {size}x");
            }
        }
    }

    #[test]
    fn wheel_resizes_the_hud_only_in_edit_mode_and_reports_the_final_size_once() {
        use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL;
        let (tx, rx) = std::sync::mpsc::channel();
        let hud = NavMiniHud::new(NavHudConfig {
            user_scale: 1.2,
            screen_offset: (-20000, -20000),
            ..Default::default()
        })
        .with_scale_callback(Arc::new(move |scale| {
            let _ = tx.send(scale);
        }));
        let wheel = |notches: i32| {
            hud.host
                .post_message(WM_MOUSEWHEEL, ((notches * 120) as u16 as usize) << 16, 0)
        };
        hud.set_edit_mode(true);
        wait_render(&hud, || hud.is_visible(), "edit mode HUD");
        for _ in 0..3 {
            assert!(wheel(1));
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(15)).ok(), Some(1.35));
        assert_eq!(hud.user_scale(), 1.35);
        for _ in 0..12 {
            assert!(wheel(-3));
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(15)).ok(), Some(0.8), "lower limit");

        hud.set_edit_mode(false);
        wait_until(Duration::from_secs(15), || !hud.is_visible(), "HUD hidden after editing");
        assert!(wheel(1));
        hud.set_edit_mode(true);
        wait_render(&hud, || hud.is_visible(), "edit mode again");
        assert_eq!(hud.user_scale(), 0.8, "the wheel must do nothing outside edit mode");
        assert!(rx.try_recv().is_err(), "one report per change");
    }

    #[test]
    fn offscreen_render_draws_the_hud_and_its_flash_where_the_window_would() {
        let mut off = new_offscreen();
        let frame = off
            .render(
                offscreen_inputs(Some(tracking_to("101", 30.0))),
                1.0,
                (1920, 1080),
            )
            .expect("a visible HUD with guidance draws a frame");
        assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
        assert!(frame.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
        assert_eq!(frame.alpha, HOVER_FADE_FULL_ALPHA);
        assert_eq!(frame.flash, None);
        // Placed and scaled for the 1440p game window, not for the `screen` fallback.
        let win = Some(RectI32 {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        });
        assert_eq!(
            (frame.x, frame.y),
            compute_hud_position(
                frame.width as i32,
                frame.height as i32,
                win,
                PositionMode::UnderMinimap,
                false,
                Some((0, 0, 2560, 1440)),
                None,
            )
        );
        let mut small_window = offscreen_inputs(Some(tracking_to("101", 30.0)));
        small_window.win_rect = Some(RectI32 {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        });
        let small = new_offscreen()
            .render(small_window, 1.0, (1920, 1080))
            .unwrap();
        assert!(
            small.height < frame.height,
            "HUD scale follows the game window"
        );

        // The flash is drawn into the image, not only reported: the same frame on a fresh
        // renderer differs only by it.
        let mut with_flash = offscreen_inputs(Some(tracking_to("101", 30.0)));
        with_flash.flash_request = FlashRequest {
            seq: 1,
            flash: Some(("Đã khóa mục tiêu".to_owned(), HudPalette::LockOn, 2.8)),
        };
        let flashed = new_offscreen()
            .render(with_flash, 1.0, (1920, 1080))
            .unwrap();
        assert_eq!(flashed.flash.as_deref(), Some("Đã khóa mục tiêu"));
        assert_eq!(flashed.flash_id, Some(1));
        assert_eq!(frame.flash_id, None);
        assert_ne!(
            (flashed.width, flashed.height, &flashed.rgba),
            (frame.width, frame.height, &frame.rgba)
        );

        // Hidden, or nothing to guide to: no frame, as the window would hide.
        let mut hidden = offscreen_inputs(Some(tracking_to("101", 30.0)));
        hidden.visible = false;
        assert_eq!(new_offscreen().render(hidden, 1.0, (1920, 1080)), None);
        assert_eq!(
            new_offscreen().render(offscreen_inputs(None), 1.0, (1920, 1080)),
            None
        );
    }

    #[test]
    fn single_pin_locked_renders_gold_padlock_and_busts_card_cache() {
        let mut renderer = NavHudRenderer::new();
        let is_vivid_gold = |px: &[u8]| px[0] > 220 && px[1] > 180 && px[2] < 120 && px[3] > 200;

        let count_gold = |pm: &Pixmap, x0: i32, x1: i32, y0: i32, y1: i32| -> usize {
            let w = pm.width() as i32;
            let h = pm.height() as i32;
            let data = pm.data();
            let mut hits = 0usize;
            for y in y0.max(0)..y1.min(h) {
                for x in x0.max(0)..x1.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    if is_vivid_gold(&data[i..i + 4]) {
                        hits += 1;
                    }
                }
            }
            hits
        };

        let make_guidance = |state: NavState, dist_m: f64, locked: bool| -> NavGuidance {
            let mut g = tracking_to("404", 25.0);
            g.state = state;
            g.distance_m = dist_m;
            g.target_distance_m = Some(dist_m);
            g.is_single_pin_locked = locked;
            g
        };

        let opts = NavRenderOptions {
            lang: Some("en"),
            scale: 1.0,
            ..Default::default()
        };

        for (state, dist_m) in [
            (NavState::Tracking, 45.0),  // Compact
            (NavState::Tracking, 12.0),  // Expanded
            (NavState::Arrived, 3.0),    // Arrived (Success palette)
        ] {
            let g_auto = make_guidance(state, dist_m, false);
            let pm_auto = renderer.render(&g_auto, &opts).expect("render auto");

            // Locked toggles on the same pin -> must bust card cache and render gold border + padlock.
            let g_locked = make_guidance(state, dist_m, true);
            let pm_locked = renderer.render(&g_locked, &opts).expect("render locked");
            assert!(
                !renderer.last_meta().card_cache_hit,
                "toggling is_single_pin_locked false -> true must bust card cache (state={state:?}, dist={dist_m})"
            );

            // Unlocking back reuses the cached unlocked card and matches bit-for-bit.
            let pm_auto_again = renderer.render(&g_auto, &opts).expect("render auto again");
            assert!(
                renderer.last_meta().card_cache_hit,
                "unlocking back should hit cached unlocked card"
            );
            assert_eq!(pm_auto.data(), pm_auto_again.data());

            // Inline padlock box (`text_x = 10 + 36 + 10 = 56`, `lock_w = 12`).
            let padlock_gold_auto = count_gold(&pm_auto, 56, 68, 4, pm_auto.height() as i32 - 4);
            let padlock_gold_locked = count_gold(&pm_locked, 56, 68, 4, pm_locked.height() as i32 - 4);
            assert_eq!(
                padlock_gold_auto, 0,
                "unlocked target must not draw gold padlock (state={state:?}, dist={dist_m})"
            );
            assert!(
                padlock_gold_locked >= 12,
                "locked target must draw vivid gold padlock inside text_x..text_x+lock_w (got {padlock_gold_locked})"
            );

            // Pill top border highlight (`y in 0..=3`, centered horizontally).
            let cx = pm_locked.width() as i32 / 2;
            let border_gold_locked = count_gold(&pm_locked, cx - 20, cx + 20, 0, 4);
            assert!(
                border_gold_locked >= 15,
                "locked target must highlight pill top border in vivid gold (got {border_gold_locked})"
            );
        }
    }

    #[test]
    fn wave3_malformed_gif_huge_subframe_rejected_without_oom() {
        // GIF89a with 100x100 Logical Screen Descriptor + minimal GCT, then a 65535x65535 subframe Image Descriptor
        let mut gif_bomb: Vec<u8> = Vec::new();
        gif_bomb.extend_from_slice(b"GIF89a");
        gif_bomb.extend_from_slice(&100u16.to_le_bytes()); // screen width = 100
        gif_bomb.extend_from_slice(&100u16.to_le_bytes()); // screen height = 100
        gif_bomb.extend_from_slice(&[0x80, 0x00, 0x00]); // GCT present (2 colors)
        gif_bomb.extend_from_slice(&[0, 0, 0, 255, 255, 255]); // 2 RGB entries
        // Graphic Control Extension
        gif_bomb.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00]);
        // Image Descriptor with w=65535, h=65535
        gif_bomb.push(0x2C);
        gif_bomb.extend_from_slice(&0u16.to_le_bytes());
        gif_bomb.extend_from_slice(&0u16.to_le_bytes());
        gif_bomb.extend_from_slice(&u16::MAX.to_le_bytes());
        gif_bomb.extend_from_slice(&u16::MAX.to_le_bytes());
        gif_bomb.push(0x00);
        // LZW min code size 2 + clear code 4 + EOI code 5
        gif_bomb.extend_from_slice(&[0x02, 0x02, 0x4C, 0x01, 0x00]);
        gif_bomb.push(0x3B);

        assert!(gif_bomb.len() < 1024);
        assert!(decode_guide_bundle(&gif_bomb).is_none());
    }

    #[test]
    fn card_cache_enforces_byte_budget_and_reuses_resized_guide_pixmap() {
        let mut r = NavHudRenderer::new();
        let url = "https://example.invalid/guide_zoom_large.png";
        let w = 960u32;
        let h = 600u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for (i, chunk) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            chunk[0] = ((i * 7) % 251) as u8;
            chunk[1] = ((i * 13) % 241) as u8;
            chunk[2] = ((i * 19) % 239) as u8;
            chunk[3] = 255;
        }
        assert!(r.put_guide_image_rgba(url, w, h, &rgba));

        let mut pin = NavPin::new("g_zoom_1", "Guide Zoom Pin", 0.0, 0.0);
        pin.image_url = url.to_owned();
        pin.description = "Zoomed guide".to_owned();

        let opts = NavRenderOptions {
            delta_deg: Some(0.0),
            lang: Some("en"),
            scale: 1.0,
            guide_open: true,
            guide_zoomed: true,
            max_guide_w: Some(760),
            max_guide_h: Some(520),
            ..Default::default()
        };

        let mut g1 = NavigationController::with_pins(vec![pin.clone()]).compute_guidance(
            0.0,
            -25.0,
            Some(0.0),
            2,
            None,
            false,
            "TRACKING",
            "",
        );
        g1.distance_m = 25.0;
        let _ = r.render(&g1, &opts).expect("render dist 25");
        assert_eq!(r.guide_resized_cache.len(), 1);
        let ptr_first = {
            let entry = r.guide_resized_cache.map.values().next().unwrap();
            Arc::as_ptr(&entry.0)
        };

        for d in 26..58 {
            g1.distance_m = d as f64;
            let _ = r.render(&g1, &opts).expect("render step");
            assert!(
                !r.last_meta().card_cache_hit,
                "each meter change misses card_cache"
            );
            assert!(
                r.card_cache_bytes <= MAX_CARD_CACHE_BYTES,
                "card_cache_bytes={} exceeded {}",
                r.card_cache_bytes,
                MAX_CARD_CACHE_BYTES
            );
            assert_eq!(r.guide_resized_cache.len(), 1);
            let ptr_cur = {
                let entry = r.guide_resized_cache.map.values().next().unwrap();
                Arc::as_ptr(&entry.0)
            };
            assert!(
                std::ptr::eq(ptr_first, ptr_cur),
                "resized guide Arc<Pixmap> must be reused across meter changes"
            );
        }
        assert!(r.card_cache.len() < 32);
    }

    #[test]
    fn title_truncation_preserves_distance_suffix() {
        let mut fonts = HudFonts::new();
        let style = TextStyle::new(13.0, FontWeightRole::Bold, [242, 236, 224, 255]);
        let long_ru = "[S3 #12/45] Драгоценный сундук под водопадом • 42m";
        let max_w = 180.0;
        let truncated = truncate_title_preserving_suffix(&mut fonts, long_ru, style, max_w);
        assert!(
            truncated.ends_with(" • 42m"),
            "expected distance suffix preserved, got {truncated:?}"
        );
        let measured = fonts
            .measure_text(&truncated, style, None, Wrap::None, Ellipsize::None)
            .width;
        assert!(
            measured <= max_w + 1.5,
            "truncated width {measured} exceeded max_w {max_w}"
        );
        let short = "Chest • 9m";
        assert_eq!(truncate_title_preserving_suffix(&mut fonts, short, style, 220.0), short);
    }

    #[test]
    fn guide_video_overlay_reuses_card_cache_and_exposes_controls_and_switch_pill() {
        let mut r = NavHudRenderer::new();
        let pin = NavPin::new("vid_pin_1", "Luxurious Chest", 0.0, 0.0);
        let g = NavigationController::with_pins(vec![pin]).compute_guidance(
            0.0,
            -20.0,
            Some(0.0),
            2,
            None,
            false,
            "TRACKING",
            "",
        );
        let opts = NavRenderOptions {
            delta_deg: Some(0.0),
            lang: Some("vi"),
            scale: 1.0,
            guide_open: true,
            guide_hotkey_label: "Alt+H",
            guide_next_hotkey_label: "Alt+N",
            ..Default::default()
        };

        let frame1 = Arc::new(
            premultiply_straight_rgba_to_pixmap(16, 9, &vec![200u8; 16 * 9 * 4])
                .expect("pixmap 1"),
        );
        let frame2 = Arc::new(
            premultiply_straight_rgba_to_pixmap(16, 9, &vec![90u8; 16 * 9 * 4])
                .expect("pixmap 2"),
        );
        let mut vstate = GuideVideoHudState {
            active: true,
            available_on_pin: true,
            session_id: 7,
            provider_label: "Bilibili".to_owned(),
            loading: false,
            ad_playing: false,
            paused: false,
            muted: true,
            playback_rate_x100: 100,
            current_time_s: 12.0,
            duration_s: 120.0,
            frame: Some(frame1),
            frame_seq: 1,
            control_override_until: None,
            seek_hold: None,
            segment_s: None,
        };
        let mut buf = Vec::new();
        let (w1, h1) = r
            .render_into_with_video(&g, &opts, Some(&vstate), &mut buf)
            .expect("render video frame 1");
        assert!(w1 > 200 && h1 > 120);
        assert!(r.last_video_interactive_rect().is_some());
        let acts: Vec<GuideVideoControlAction> = r
            .last_video_hit_targets()
            .iter()
            .map(|(_, a)| *a)
            .collect();
        assert!(acts.contains(&GuideVideoControlAction::PlayPause));
        let track = r.last_meta().video_seek_track.expect("seek bar");
        assert!(track.hit.height >= 13, "seek bar must be easy to grab: {track:?}");
        assert!(
            r.last_video_hit_targets().iter().all(|(b, _)| b.y >= track.hit.y + track.hit.height),
            "buttons must not overlap the seek bar"
        );
        assert!(acts.contains(&GuideVideoControlAction::RestartTimestamp));
        assert!(acts.contains(&GuideVideoControlAction::SeekDelta { delta_secs: -5 }));
        assert!(acts.contains(&GuideVideoControlAction::SeekDelta { delta_secs: 5 }));
        assert!(acts.contains(&GuideVideoControlAction::CyclePlaybackRate));
        assert!(acts.contains(&GuideVideoControlAction::ToggleMute));
        assert!(acts.contains(&GuideVideoControlAction::SwitchToImage));
        assert!(acts.contains(&GuideVideoControlAction::OpenExternal));
        // Ensure no two video control buttons overlap horizontally.
        let targets = r.last_video_hit_targets();
        for i in 0..targets.len() {
            for j in (i + 1)..targets.len() {
                let (a, _) = targets[i];
                let (b, _) = targets[j];
                let overlap_x = a.x < b.x + b.width && b.x < a.x + a.width;
                let overlap_y = a.y < b.y + b.height && b.y < a.y + a.height;
                assert!(!(overlap_x && overlap_y), "video buttons overlap: {:?} vs {:?}", targets[i], targets[j]);
            }
        }

        let builds_after_first = r.stats().card_builds;
        vstate.frame = Some(frame2);
        vstate.frame_seq = 2;
        vstate.current_time_s = 13.0;
        let _ = r
            .render_into_with_video(&g, &opts, Some(&vstate), &mut buf)
            .expect("render video frame 2");
        assert!(
            r.last_meta().card_cache_hit,
            "live video frame updates must reuse cached static card with zero card rebuilds"
        );
        assert_eq!(r.stats().card_builds, builds_after_first);

        vstate.active = false;
        vstate.frame = None;
        let _ = r
            .render_into_with_video(&g, &opts, Some(&vstate), &mut buf)
            .expect("render image mode with video available");
        assert_eq!(
            r.last_video_hit_targets()
                .iter()
                .map(|(_, a)| *a)
                .collect::<Vec<_>>(),
            vec![GuideVideoControlAction::SwitchToVideo]
        );
    }

    #[test]
    fn seek_track_maps_the_cursor_to_the_video_and_stops_before_the_end() {
        let track = GuideSeekTrack {
            hit: RectI32 { x: 10, y: 100, width: 220, height: 15 },
            x0: 20,
            width: 200,
            from_ms: 0,
            duration_ms: 600_000,
        };
        assert_eq!(track.ms_at(20), 0);
        assert_eq!(track.ms_at(-500), 0);
        assert_eq!(track.ms_at(120), 300_000);
        assert_eq!(track.ms_at(220), 599_500);
        assert_eq!(track.ms_at(9_000), 599_500);
        let part = GuideSeekTrack { from_ms: 611_000, duration_ms: 30_000, ..track };
        assert_eq!((part.ms_at(0), part.ms_at(120), part.ms_at(999)), (611_000, 626_000, 640_500));
    }

    #[test]
    fn scrub_worker_sends_the_newest_position_in_order_and_the_final_one_at_once() {
        let (tx, rx) = mpsc::channel();
        for ms in 1..=50 {
            tx.send((ms, false)).unwrap();
        }
        tx.send((51, true)).unwrap();
        let mut sent = Vec::new();
        let t0 = Instant::now();
        run_scrub_worker(&rx, Duration::from_secs(5), |ms, done| sent.push((ms, done)));
        assert_eq!(sent, vec![(1, false), (51, true)]);
        assert!(t0.elapsed() < Duration::from_secs(1), "the release must not wait for the gap");

        // A drag that is dropped without a release ends the worker.
        let (tx, rx) = mpsc::channel();
        tx.send((7, false)).unwrap();
        drop(tx);
        sent.clear();
        run_scrub_worker(&rx, Duration::from_secs(5), |ms, done| sent.push((ms, done)));
        assert_eq!(sent, vec![(7, false)]);
    }

    #[test]
    fn guide_video_rate_cycle_and_clamped_seek_delta() {
        assert_eq!(next_guide_video_rate_x100(0), 150);
        assert_eq!(next_guide_video_rate_x100(100), 150);
        assert_eq!(next_guide_video_rate_x100(150), 200);
        assert_eq!(next_guide_video_rate_x100(200), 75);
        assert_eq!(next_guide_video_rate_x100(75), 100);
        assert_eq!(format_guide_video_rate_badge(75), "0.75×");
        assert_eq!(format_guide_video_rate_badge(100), "1×");
        assert_eq!(format_guide_video_rate_badge(150), "1.5×");
        assert_eq!(format_guide_video_rate_badge(200), "2×");

        let v = GuideVideoHudState {
            current_time_s: 44.0,
            duration_s: 120.0,
            segment_s: Some((40.0, 52.0)),
            ..Default::default()
        };
        assert_eq!(v.effective_rate_x100(), 100);
        assert_eq!(v.clamped_seek_delta_target_s(5), 49.0);
        assert_eq!(v.clamped_seek_delta_target_s(15), 51.5);
        assert_eq!(v.clamped_seek_delta_target_s(-10), 40.0);
    }

    #[test]
    fn late_pictures_do_not_pull_the_thumb_back_after_a_jump() {
        let now = Instant::now();
        let mut v = GuideVideoHudState {
            current_time_s: 10.0,
            ..Default::default()
        };
        v.jump_to(300.0);
        v.take_browser_time(10.4, now);
        assert_eq!(v.current_time_s, 300.0, "picture from before the jump");
        v.take_browser_time(300.2, now);
        assert_eq!(v.current_time_s, 300.2, "the browser arrived");
        v.take_browser_time(299.0, now);
        assert_eq!(v.current_time_s, 299.0, "the hold is over");

        v.jump_to(500.0);
        v.take_browser_time(299.5, now + SEEK_HOLD + Duration::from_millis(50));
        assert_eq!(v.current_time_s, 299.5, "a jump that never happens must not freeze the bar");
    }

    #[test]
    fn dragging_the_seek_bar_follows_the_cursor_and_gives_the_mouse_back() {
        use crate::layered::{PointerSample, TEST_POINTERS};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
            WM_LBUTTONDOWN, WS_EX_TRANSPARENT,
        };
        let hud = NavMiniHud::new(NavHudConfig {
            screen_offset: (-20000, -20000),
            ..Default::default()
        });
        let (tx, rx) = mpsc::channel();
        hud.set_on_guide_video_action(Some(Arc::new(move |act| {
            let _ = tx.send(act);
        })));
        let win = RectI32 { x: 0, y: 0, width: 1920, height: 1080 };
        assert!(hud.update(
            tracking_to("vid", 0.0),
            Some(win),
            Some((0, 0, 1920, 1080)),
            None,
            None,
            None,
            None,
            0.0,
            None,
            None
        ));
        hud.set_guide_open(true, None);
        hud.set_guide_video_state(GuideVideoHudState {
            active: true,
            available_on_pin: true,
            session_id: 7,
            provider_label: "Bilibili".to_owned(),
            muted: true,
            current_time_s: 12.0,
            duration_s: 600.0,
            ..Default::default()
        });
        wait_render(&hud, || hud.last_render_meta().video_seek_track.is_some(), "seek bar");
        let track = hud.last_render_meta().video_seek_track.unwrap();
        let hwnd = hud.host.raw_hwnd().expect("window");
        let click_through = || {
            let st = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut std::ffi::c_void), GWL_EXSTYLE) };
            (st as u32 & WS_EX_TRANSPARENT.0) != 0
        };
        let point = |alt, button, local| {
            let mut all = TEST_POINTERS.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|(h, _)| *h != hwnd);
            all.push((hwnd, PointerSample { alt, button, local: Some(local) }));
        };
        let x_at = |frac: f32| track.x0 + (track.width as f32 * frac).round() as i32;
        let y = track.hit.y + track.hit.height / 2;
        let press = |x: i32| {
            assert!(hud.host.post_message(WM_LBUTTONDOWN, 1, ((y as isize) << 16) | x as isize));
        };
        let wait = Duration::from_secs(5);
        let near = |frac: f64| move |t: f64| (t - 600.0 * frac).abs() < 5.0;

        // Without Alt the bar belongs to the game.
        point(false, false, (x_at(0.5), y));
        std::thread::sleep(Duration::from_millis(60));
        assert!(click_through());

        point(true, false, (x_at(0.25), y));
        wait_until(wait, || !click_through(), "Alt over the bar takes the mouse");
        point(true, true, (x_at(0.25), y));
        press(x_at(0.25));
        wait_until(wait, || near(0.25)(hud.guide_video_time_s()), "press jumps to the cursor");
        assert!(matches!(rx.recv_timeout(wait), Ok(GuideVideoControlAction::SeekTo { done: false, .. })));

        // Following the cursor, also far below the bar, while older pictures keep arriving.
        point(true, true, (x_at(0.75), y + 400));
        wait_until(wait, || near(0.75)(hud.guide_video_time_s()), "drag follows outside the bar");
        assert!(hud.put_guide_video_frame_rgba(7, 0, 0, &[], 12.5, 600.0, false, true, false, 100));
        assert!(near(0.75)(hud.guide_video_time_s()));
        assert!(!click_through());

        // Release: the final position goes out, and the thumb waits for the browser there.
        point(true, false, (x_at(0.75), y + 400));
        let done_ms = |rx: &mpsc::Receiver<GuideVideoControlAction>| loop {
            if let GuideVideoControlAction::SeekTo { ms, done: true } = rx.recv_timeout(wait).unwrap() {
                break ms;
            }
        };
        assert!(near(0.75)(f64::from(done_ms(&rx)) / 1000.0));
        wait_until(wait, click_through, "the mouse goes back to the game");
        assert!(hud.put_guide_video_frame_rgba(7, 0, 0, &[], 12.9, 600.0, false, true, false, 100));
        assert!(near(0.75)(hud.guide_video_time_s()));

        // Letting go of Alt in the middle of a drag ends it at the last position.
        point(true, false, (x_at(0.1), y));
        wait_until(wait, || !click_through(), "Alt over the bar again");
        point(true, true, (x_at(0.1), y));
        press(x_at(0.1));
        wait_until(wait, || near(0.1)(hud.guide_video_time_s()), "second press");
        point(false, true, (x_at(0.9), y));
        assert!(near(0.1)(f64::from(done_ms(&rx)) / 1000.0));
        wait_until(wait, click_through, "the mouse goes back to the game after Alt");

        // Hiding the HUD during a drag must not leave it holding the mouse.
        point(true, false, (x_at(0.5), y));
        wait_until(wait, || !click_through(), "Alt over the bar once more");
        point(true, true, (x_at(0.5), y));
        press(x_at(0.5));
        wait_until(wait, || near(0.5)(hud.guide_video_time_s()), "third press");
        assert!(hud.hide());
        wait_until(wait, click_through, "hidden HUD is click-through");

        // Other programs may bring a window to the front meanwhile; only ours must not.
        let mut front_pid = 0;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut front_pid)) };
        assert_ne!(front_pid, std::process::id(), "the HUD never takes the focus");
        TEST_POINTERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(h, _)| *h != hwnd);
        hud.close();
    }

    #[test]
    fn navigation_updates_ride_along_with_video_pictures_instead_of_delaying_them() {
        let hud = Arc::new(NavMiniHud::new(NavHudConfig {
            screen_offset: (-20000, -20000),
            ..Default::default()
        }));
        let navigate = |hud: &NavMiniHud, step: u32| {
            hud.update(
                tracking_to("vid", f64::from(step % 90)),
                Some(RectI32 { x: 0, y: 0, width: 1920, height: 1080 }),
                Some((0, 0, 1920, 1080)),
                None,
                None,
                None,
                None,
                0.0,
                None,
                None,
            )
        };
        assert!(navigate(&hud, 0));
        hud.set_guide_open(true, None);
        hud.set_guide_video_state(GuideVideoHudState {
            active: true,
            session_id: 7,
            duration_s: 600.0,
            ..Default::default()
        });
        wait_render(&hud, || hud.last_render_meta().guide_open, "guide open");

        // 40 pictures at 30 per second, with a navigation update every 8 ms in between.
        let rgba = vec![120u8; 32 * 18 * 4];
        let picture = |t: f64| hud.put_guide_video_frame_rgba(7, 32, 18, &rgba, t, 600.0, false, true, false, 100);
        assert!(picture(0.0));
        let paints = || hud.shared.lock().unwrap().render_seq;
        wait_until(Duration::from_secs(5), || hud.shared.lock().unwrap().video_pacing.painted.len() == 1, "first picture");
        let before = paints();
        for i in 1..=160u32 {
            navigate(&hud, i);
            if i % 4 == 0 {
                assert!(picture(f64::from(i) / 120.0));
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        let extra = paints() - before;
        assert!(extra <= 52, "{extra} paints for 40 pictures: updates paint on their own again");

        // Once the pictures stop, navigation paints by itself again.
        std::thread::sleep(VIDEO_PACE);
        let idle = paints();
        navigate(&hud, 45);
        wait_until(Duration::from_secs(5), || paints() > idle, "update without pictures");
        let (arrived, painted) = hud.guide_video_gaps_ms();
        assert!(arrived.is_some() && painted.is_some());
        hud.close();
    }

    #[test]
    fn user_enabled_false_blocks_update_and_re_enabling_allows_redraw() {
        let hud = NavMiniHud::new(NavHudConfig {
            screen_offset: (-20000, -20000),
            ..Default::default()
        });
        let mut off = hud.offscreen();
        let rect = Some(RectI32 { x: 0, y: 0, width: 1920, height: 1080 });
        let wa = Some((0, 0, 1920, 1080));

        assert!(hud.update(tracking_to("p1", 10.0), rect, wa, None, None, None, None, 0.0, None, None));
        assert!(hud.want_visible());
        assert!(hud.render_offscreen(&mut off, 1.0, (1920, 1080)).is_some());

        // Switching user_enabled off hides immediately and blocks any concurrent/stale update().
        hud.set_user_enabled(false);
        assert!(!hud.want_visible());
        assert!(hud.render_offscreen(&mut off, 1.1, (1920, 1080)).is_none());
        assert!(!hud.update(tracking_to("p1", 25.0), rect, wa, None, None, None, None, 0.0, None, None));
        assert!(!hud.want_visible());
        assert!(hud.render_offscreen(&mut off, 1.2, (1920, 1080)).is_none());

        // Re-enabling keeps want_visible=false until the next update() redraws it.
        hud.set_user_enabled(true);
        assert!(!hud.want_visible());
        assert!(hud.update(tracking_to("p1", 25.0), rect, wa, None, None, None, None, 0.0, None, None));
        assert!(hud.want_visible());
        assert!(hud.render_offscreen(&mut off, 1.3, (1920, 1080)).is_some());
        hud.close();
    }

    #[cfg(windows)]
    #[test]
    fn set_gamepad_mode_triggers_immediate_redraw_and_moves_hud() {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let hud = NavMiniHud::new(NavHudConfig {
            position_mode: PositionMode::UnderMinimap,
            gamepad_mode: false,
            screen_offset: (-20000, -20000),
            ..Default::default()
        });
        let rect = Some(RectI32 { x: 0, y: 0, width: 1920, height: 1080 });
        let wa = Some((0, 0, 1920, 1080));

        // Idle guidance has no active needle/distance smoothers, so TIMER_RENDER stops immediately
        // after the initial paint (no background timer hides a missing request_update()).
        let settled_guidance = NavGuidance {
            state: NavState::Idle,
            route_target_name: "Ready".to_owned(),
            ..Default::default()
        };
        assert!(hud.update(
            settled_guidance,
            rect,
            wa,
            Some(false),
            Some("under_minimap"),
            Some("en"),
            None,
            0.0,
            None,
            None,
        ));
        assert!(
            hud.wait_until_render(Duration::from_secs(3), || hud.is_visible()),
            "initial Mini-HUD paint did not become visible"
        );

        let hwnd = HWND(hud.hwnd().expect("HUD HWND") as *mut core::ffi::c_void);
        let mut before_rect = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &mut before_rect).expect("GetWindowRect before");
        }
        let before_seq = hud.shared.lock().unwrap().render_seq;

        // Switching controller HUD Safe-Area must trigger an immediate redraw and reposition.
        hud.set_gamepad_mode(true);
        assert!(
            hud.wait_until_render(Duration::from_millis(800), || {
                hud.shared.lock().unwrap().render_seq > before_seq
            }),
            "set_gamepad_mode(true) must immediately trigger a HUD redraw"
        );

        let mut after_rect = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &mut after_rect).expect("GetWindowRect after");
        }
        assert_ne!(
            (after_rect.left, after_rect.top),
            (before_rect.left, before_rect.top),
            "Mini-HUD window must move to gamepad safe-area coordinates after set_gamepad_mode(true)"
        );
        hud.close();
    }

    #[test]
    fn video_follow_strip_renders_below_card_with_hands_free_controls_and_tp_hint() {
        let mut r = NavHudRenderer::new();
        let g = NavGuidance {
            state: NavState::Idle,
            route_target_name: "Ready".to_owned(),
            ..Default::default()
        };
        let mut buf_base = Vec::new();
        let (bw, bh) = r
            .render_into(&g, &NavRenderOptions::default(), &mut buf_base)
            .expect("base render");
        assert!(r.last_video_hit_targets().is_empty());
        assert!(r.last_video_interactive_rect().is_none());

        let vf = VideoFollowHudState {
            active: true,
            paused: true,
            cooldown_s: 0,
            distance_m: Some(265.0),
            is_underground: true,
            tp_hint: "Snezhnaya".to_owned(),
        };
        let opts = NavRenderOptions {
            video_follow: Some(&vf),
            ..Default::default()
        };
        let mut buf_vf = Vec::new();
        let (vw, vh) = r
            .render_into(&g, &opts, &mut buf_vf)
            .expect("vf strip render");
        assert_eq!(vw, bw);
        assert!(vh > bh + 20, "strip must extend card height: base={bh}, vf={vh}");
        let targets = r.last_video_hit_targets();
        assert_eq!(targets.len(), 3, "expected PlayPause, -5, +5 hit targets");
        assert!(targets.iter().any(|(_, a)| *a == GuideVideoControlAction::FollowPlayTogglePause));
        assert!(targets.iter().any(|(_, a)| *a == GuideVideoControlAction::FollowPlaySeekDelta { delta_secs: -5 }));
        assert!(targets.iter().any(|(_, a)| *a == GuideVideoControlAction::FollowPlaySeekDelta { delta_secs: 5 }));
        let irect = r.last_video_interactive_rect().expect("interactive rect");
        assert!(irect.y >= bh as i32);
        assert!(irect.height >= 20);
    }
}
