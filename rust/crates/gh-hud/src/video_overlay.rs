//! Zero-Copy 60 FPS In-Game Floating Video Follow-Play Overlay (`DwmRegisterThumbnail` +
//! interactive 60 FPS Teyvat Craft timeline scrub bar).
//!
//! Architectural invariants:
//! - **Zero-overhead when disabled:** `gh-app` holds `Option<VideoOverlayController>` (`None`
//!   when `video_overlay_enabled == false`); disabling tears down the HWND, DWM thumbnail, and
//!   UI thread completely.
//! - **Zero-copy 60 FPS video mirror:** Uses Win32 `DwmRegisterThumbnail` directly on the browser
//!   popup HWND (kept alive at 60 FPS behind fullscreen games via Extension `chrome.tabCapture`
//!   at `64×36 @ 1 FPS`), cropping strictly to the `<video>` rect via `rcSource` — `0%` CPU
//!   JPEG encode/decode and `0` extra D3D11/WGC pools.
//! - **Click-through & Combat Auto-Fade:** `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST`
//!   by default; holding `Alt` over the 34px bottom bar enables smooth 60 FPS timeline scrubbing
//!   and play/pause/±5s/mute/speed/close controls synced 2-way with the web tab over WebSocket.
//! - **OBS & CV safety:** Honors `WDA_EXCLUDEFROMCAPTURE` / `WDA_NONE`, while automatically
//!   forcing `WDA_EXCLUDEFROMCAPTURE` whenever the overlay overlaps the game's top-left minimap /
//!   Paimon CV zones.

use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use crate::map_viewport::build_rounded_rect_path;
use crate::nav_hud::VideoFollowHudState;
use crate::ui_theme;
use cosmic_text::{Ellipsize, EllipsizeHeightLimit, Wrap};
use gh_core::config::{
    DEFAULT_VIDEO_OVERLAY_OPACITY, VIDEO_OVERLAY_OPACITY_MAX, VIDEO_OVERLAY_OPACITY_MIN,
};
use gh_core::follow_play::{FollowPlayOverlayCommand, FollowPlayVideoTelemetry};
use gh_core::frame::RectI32;
use gh_core::i18n::t;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub const VIDEO_OVERLAY_MIN_W: i32 = 320;
pub const VIDEO_OVERLAY_MAX_W: i32 = 1280;
pub const VIDEO_OVERLAY_DEFAULT_W: i32 = 512;
pub const VIDEO_OVERLAY_BAR_H: i32 = 34;
pub const VIDEO_OVERLAY_BORDER: i32 = 2;
pub const VIDEO_OVERLAY_LEASE_MS: u64 = 1200;

/// Speed presets cycled by the `[1×]` control pill on the floating video bar.
pub const VIDEO_OVERLAY_SPEEDS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];

/// Callback fired when the user interacts with the 60 FPS video bar (scrub, play/pause, etc.).
pub type VideoOverlayCommandCallback = Arc<dyn Fn(FollowPlayOverlayCommand) + Send + Sync>;

/// Callback fired after the user moves or resizes the overlay in `Alt+F3` Edit Mode.
pub type VideoOverlayLayoutCallback = Arc<dyn Fn([f64; 4]) + Send + Sync>;

/// Computes the exact total window height (16:9 video pane + 34px bottom bar + borders) for `w`.
#[inline]
pub fn video_overlay_height_for_width(w: i32) -> i32 {
    let clamped_w = w.clamp(VIDEO_OVERLAY_MIN_W, VIDEO_OVERLAY_MAX_W);
    let inner_w = (clamped_w - VIDEO_OVERLAY_BORDER * 2).max(160);
    let video_h = ((inner_w as f64 * 9.0 / 16.0).round() as i32).max(90);
    video_h + VIDEO_OVERLAY_BAR_H + VIDEO_OVERLAY_BORDER * 2
}

/// Default top-right floating placement inside `game_rect`, clear of minimap, Mini-HUD, and Radar.
pub fn compute_default_video_overlay_rect(game_rect: RectI32) -> RectI32 {
    let gw = game_rect.width.max(640);
    let gh = game_rect.height.max(360);
    let w = ((gw as f64 * 0.27).round() as i32)
        .clamp(VIDEO_OVERLAY_MIN_W, 560)
        .min((gw - 32).max(VIDEO_OVERLAY_MIN_W));
    let h = video_overlay_height_for_width(w);
    let margin_r = ((gw as f64 * 0.012).round() as i32).clamp(12, 28);
    let margin_t = ((gh as f64 * 0.065).round() as i32).clamp(48, 96);
    let x = game_rect.x + gw - w - margin_r;
    let y = game_rect.y + margin_t;
    RectI32 {
        x: x.max(game_rect.x),
        y: y.max(game_rect.y),
        width: w,
        height: h,
    }
}

/// Resolves persisted relative `[x, y, w, h]` into screen pixels (aspect-locked 16:9 + bar).
pub fn resolve_video_overlay_rect(
    rel: Option<[f64; 4]>,
    game_rect: RectI32,
) -> RectI32 {
    let Some([rx, ry, rw, _rh]) = rel else {
        return compute_default_video_overlay_rect(game_rect);
    };
    if !(rx.is_finite() && ry.is_finite() && rw.is_finite()) {
        return compute_default_video_overlay_rect(game_rect);
    }
    let gw = game_rect.width.max(640) as f64;
    let gh = game_rect.height.max(360) as f64;
    let w = ((rw * gw).round() as i32)
        .clamp(VIDEO_OVERLAY_MIN_W, VIDEO_OVERLAY_MAX_W)
        .min(game_rect.width.max(VIDEO_OVERLAY_MIN_W));
    let h = video_overlay_height_for_width(w);
    let x = (game_rect.x as f64 + rx * gw).round() as i32;
    let y = (game_rect.y as f64 + ry * gh).round() as i32;
    RectI32 {
        x: x.clamp(game_rect.x - w / 2, game_rect.x + game_rect.width - w / 2),
        y: y.clamp(game_rect.y - h / 2, game_rect.y + game_rect.height - h / 2),
        width: w,
        height: h,
    }
}

/// Physical pixel `[left, top, right, bottom]` inside the source browser HWND's client area
/// cropping strictly to the `<video>` element (stripping browser chrome, header, and sidebars).
pub fn compute_dwm_source_crop(
    src_client_w: i32,
    src_client_h: i32,
    telemetry: &FollowPlayVideoTelemetry,
) -> [i32; 4] {
    let cw = src_client_w.max(1);
    let ch = src_client_h.max(1);
    let (Some([vx, vy, vw, vh]), Some([iw, ih])) =
        (telemetry.video_rect_css, telemetry.viewport_css)
    else {
        return [0, 0, cw, ch];
    };
    let dpr = telemetry.dpr.clamp(0.5, 4.0);
    let vp_w = (iw * dpr).round();
    let vp_h = (ih * dpr).round();
    if vw * dpr < 64.0 || vh * dpr < 36.0 || vp_w < 64.0 || vp_h < 36.0 {
        return [0, 0, cw, ch];
    }
    let chrome_top = (ch as f64 - vp_h).max(0.0);
    let chrome_left = ((cw as f64 - vp_w) * 0.5).max(0.0);
    // Clamp CSS video bounds to the visible viewport [0..iw, 0..ih] so scrolled or overflowing
    // players can never spill rcSource into browser chrome or outside the client surface.
    let vis_l = vx.clamp(0.0, iw);
    let vis_t = vy.clamp(0.0, ih);
    let vis_r = (vx + vw).clamp(vis_l, iw);
    let vis_b = (vy + vh).clamp(vis_t, ih);
    if (vis_r - vis_l) * dpr < 64.0 || (vis_b - vis_t) * dpr < 36.0 {
        return [0, 0, cw, ch];
    }
    let left = (chrome_left + vis_l * dpr)
        .round()
        .clamp(0.0, (cw - 1) as f64) as i32;
    let top = (chrome_top + vis_t * dpr)
        .round()
        .clamp(0.0, (ch - 1) as f64) as i32;
    let right = (chrome_left + vis_r * dpr)
        .round()
        .clamp((left + 1) as f64, cw as f64) as i32;
    let bottom = (chrome_top + vis_b * dpr)
        .round()
        .clamp((top + 1) as f64, ch as f64) as i32;
    if right - left < 64 || bottom - top < 36 {
        [0, 0, cw, ch]
    } else {
        [left, top, right, bottom]
    }
}

/// Formats seconds as `MM:SS` or `H:MM:SS` for the scrub bar readout.
pub fn format_video_time(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Cycles to the next playback speed preset in [`VIDEO_OVERLAY_SPEEDS`].
pub fn next_playback_speed(current: f64) -> f64 {
    for &sp in &VIDEO_OVERLAY_SPEEDS {
        if sp > current + 0.05 {
            return sp;
        }
    }
    VIDEO_OVERLAY_SPEEDS[0]
}

/// Deterministic hit-test rectangles for the 34px bottom control bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoBarLayout {
    pub bar_rect: RectI32,
    pub video_dest: RectI32,
    pub play_pause_rect: RectI32,
    pub back5_rect: RectI32,
    pub fwd5_rect: RectI32,
    pub scrub_rect: RectI32,
    pub status_rect: RectI32,
    pub mute_rect: RectI32,
    pub rate_rect: RectI32,
    pub close_rect: RectI32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoBarHit {
    None,
    PlayPause,
    Back5,
    Fwd5,
    ScrubTrack,
    RestoreSource,
    Mute,
    Rate,
    Close,
}

impl VideoBarLayout {
    pub fn compute(width: i32, height: i32, show_status_pill: bool) -> Self {
        let w = width.max(VIDEO_OVERLAY_MIN_W);
        let h = height.max(VIDEO_OVERLAY_BAR_H + VIDEO_OVERLAY_BORDER * 2 + 40);
        let b = VIDEO_OVERLAY_BORDER;
        let bar_y = h - VIDEO_OVERLAY_BAR_H - b;
        let bar_rect = RectI32 {
            x: b,
            y: bar_y,
            width: (w - b * 2).max(1),
            height: VIDEO_OVERLAY_BAR_H,
        };
        let video_dest = RectI32 {
            x: b,
            y: b,
            width: (w - b * 2).max(1),
            height: (bar_y - b).max(1),
        };

        let btn_h = 22;
        let btn_y = bar_y + (VIDEO_OVERLAY_BAR_H - btn_h) / 2;
        let gap = 4;
        let mut lx = b + 6;
        let play_pause_rect = RectI32 {
            x: lx,
            y: btn_y,
            width: 24,
            height: btn_h,
        };
        lx += 24 + gap;
        let back5_rect = RectI32 {
            x: lx,
            y: btn_y,
            width: 26,
            height: btn_h,
        };
        lx += 26 + gap;
        let fwd5_rect = RectI32 {
            x: lx,
            y: btn_y,
            width: 26,
            height: btn_h,
        };
        lx += 26 + 8;

        let mut rx = w - b - 6;
        let close_w = 22;
        rx -= close_w;
        let close_rect = RectI32 {
            x: rx,
            y: btn_y,
            width: close_w,
            height: btn_h,
        };
        rx -= gap;

        let rate_w = 34;
        rx -= rate_w;
        let rate_rect = RectI32 {
            x: rx,
            y: btn_y,
            width: rate_w,
            height: btn_h,
        };
        rx -= gap;

        let mute_w = 24;
        rx -= mute_w;
        let mute_rect = RectI32 {
            x: rx,
            y: btn_y,
            width: mute_w,
            height: btn_h,
        };
        rx -= gap;

        let status_w = if show_status_pill && w >= 410 { 68 } else { 0 };
        let status_rect = if status_w > 0 {
            rx -= status_w;
            let r = RectI32 {
                x: rx,
                y: btn_y,
                width: status_w,
                height: btn_h,
            };
            rx -= 8;
            r
        } else {
            rx -= 4;
            RectI32 {
                x: rx,
                y: btn_y,
                width: 0,
                height: 0,
            }
        };

        let scrub_rect = RectI32 {
            x: lx,
            y: bar_y + 2,
            width: (rx - lx).max(32),
            height: VIDEO_OVERLAY_BAR_H - 4,
        };

        Self {
            bar_rect,
            video_dest,
            play_pause_rect,
            back5_rect,
            fwd5_rect,
            scrub_rect,
            status_rect,
            mute_rect,
            rate_rect,
            close_rect,
        }
    }

    pub fn hit_test(&self, x: i32, y: i32, source_minimized: bool) -> VideoBarHit {
        let hit = |r: RectI32| {
            r.width > 0
                && r.height > 0
                && x >= r.x
                && x < r.x + r.width
                && y >= r.y
                && y < r.y + r.height
        };
        if hit(self.play_pause_rect) {
            VideoBarHit::PlayPause
        } else if hit(self.back5_rect) {
            VideoBarHit::Back5
        } else if hit(self.fwd5_rect) {
            VideoBarHit::Fwd5
        } else if hit(self.close_rect) {
            VideoBarHit::Close
        } else if hit(self.rate_rect) {
            VideoBarHit::Rate
        } else if hit(self.mute_rect) {
            VideoBarHit::Mute
        } else if source_minimized && hit(self.status_rect) {
            VideoBarHit::RestoreSource
        } else if hit(self.scrub_rect) {
            VideoBarHit::ScrubTrack
        } else {
            VideoBarHit::None
        }
    }

    /// Maps local cursor X on `scrub_rect` to `[0.0..=duration_s]`.
    pub fn scrub_time_for_x(&self, x: i32, duration_s: f64) -> f64 {
        if !duration_s.is_finite() || duration_s <= 0.0 || self.scrub_rect.width <= 1 {
            return 0.0;
        }
        let pad = 4.0;
        let left = self.scrub_rect.x as f64 + pad;
        let span = (self.scrub_rect.width as f64 - pad * 2.0).max(1.0);
        let frac = ((x as f64 - left) / span).clamp(0.0, 1.0);
        (frac * duration_s).clamp(0.0, duration_s)
    }
}

/// Snapshot consumed by the pure-Rust `tiny-skia` frame renderer.
#[derive(Debug, Clone)]
pub struct VideoOverlayRenderInput {
    pub width: i32,
    pub height: i32,
    pub telemetry: FollowPlayVideoTelemetry,
    pub telemetry_age_s: f64,
    pub follow_state: VideoFollowHudState,
    pub dwm_attached: bool,
    pub source_minimized: bool,
    pub edit_mode: bool,
    pub alt_interactive: bool,
    pub hover_hit: VideoBarHit,
    pub scrub_preview_s: Option<f64>,
}

impl VideoOverlayRenderInput {
    pub fn effective_time_s(&self) -> f64 {
        if let Some(s) = self.scrub_preview_s {
            return s.clamp(0.0, self.telemetry.duration_s.max(0.0));
        }
        let base = self.telemetry.current_time_s;
        let live = if !self.telemetry.paused && self.telemetry.duration_s > 0.0 {
            base + self.telemetry_age_s.clamp(0.0, 3.0) * self.telemetry.playback_rate
        } else {
            base
        };
        if self.telemetry.duration_s > 0.0 {
            live.clamp(0.0, self.telemetry.duration_s)
        } else {
            live.max(0.0)
        }
    }
}

fn fill_rrect(pm: &mut Pixmap, r: RectI32, radius: f32, rgba: [u8; 4]) {
    if r.width <= 0 || r.height <= 0 {
        return;
    }
    if let Some(path) = build_rounded_rect_path(
        r.x as f32,
        r.y as f32,
        r.width as f32,
        r.height as f32,
        radius,
    ) {
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn stroke_rrect(pm: &mut Pixmap, r: RectI32, radius: f32, width: f32, rgba: [u8; 4]) {
    if r.width <= 0 || r.height <= 0 {
        return;
    }
    if let Some(path) = build_rounded_rect_path(
        r.x as f32,
        r.y as f32,
        r.width as f32,
        r.height as f32,
        radius,
    ) {
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// Fast deterministic visual signature used to skip redundant repaints & GDI blits when steady.
pub fn video_overlay_render_signature(inp: &VideoOverlayRenderInput) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    inp.width.hash(&mut h);
    inp.height.hash(&mut h);
    // Bucket time to 1s during steady playback, or 1/60s (~16ms) during active timeline scrub!
    let eff = inp.effective_time_s();
    let time_bucket = if inp.scrub_preview_s.is_some() {
        (eff * 60.0).round() as i64
    } else {
        eff.floor() as i64
    };
    time_bucket.hash(&mut h);
    (inp.telemetry.duration_s.floor() as i64).hash(&mut h);
    inp.telemetry.paused.hash(&mut h);
    inp.telemetry.muted.hash(&mut h);
    ((inp.telemetry.playback_rate * 100.0).round() as i32).hash(&mut h);
    inp.telemetry.video_res.hash(&mut h);
    inp.telemetry.title_token.is_some().hash(&mut h);
    inp.follow_state.active.hash(&mut h);
    inp.follow_state.paused.hash(&mut h);
    inp.follow_state.cooldown_s.hash(&mut h);
    inp.follow_state
        .distance_m
        .map(|d| d.round() as i32)
        .hash(&mut h);
    inp.follow_state.is_underground.hash(&mut h);
    inp.dwm_attached.hash(&mut h);
    inp.source_minimized.hash(&mut h);
    inp.edit_mode.hash(&mut h);
    inp.alt_interactive.hash(&mut h);
    (inp.hover_hit as u8).hash(&mut h);
    inp.scrub_preview_s.is_some().hash(&mut h);
    h.finish()
}

/// Renders into a reusable `Pixmap` buffer (zero per-frame heap allocations during steady playback).
pub fn render_video_overlay_into<'a>(
    fonts: &mut HudFonts,
    inp: &VideoOverlayRenderInput,
    slot: &'a mut Option<Pixmap>,
) -> Option<&'a Pixmap> {
    let w = inp.width.max(VIDEO_OVERLAY_MIN_W) as u32;
    let h = inp.height.max(VIDEO_OVERLAY_BAR_H + 44) as u32;
    let needs_alloc = slot
        .as_ref()
        .is_none_or(|p| p.width() != w || p.height() != h);
    if needs_alloc {
        *slot = Pixmap::new(w, h);
    }
    let pm = slot.as_mut()?;
    render_video_overlay_on_pixmap(fonts, inp, pm);
    slot.as_ref()
}

/// Renders the Teyvat Craft chrome, optional placeholder pane, and 60 FPS interactive scrub bar.
pub fn render_video_overlay_frame(
    fonts: &mut HudFonts,
    inp: &VideoOverlayRenderInput,
) -> Option<Pixmap> {
    let mut slot = None;
    render_video_overlay_into(fonts, inp, &mut slot);
    slot
}

fn render_video_overlay_on_pixmap(
    fonts: &mut HudFonts,
    inp: &VideoOverlayRenderInput,
    pm: &mut Pixmap,
) {
    pm.fill(Color::from_rgba8(0x13, 0x16, 0x1E, 0xFF));

    let show_pill = inp.source_minimized
        || inp.follow_state.active
        || inp.telemetry.video_res.is_some();
    let layout = VideoBarLayout::compute(inp.width, inp.height, show_pill);

    // 1. Video pane backing (visible when DWM thumbnail is waiting, minimized, or in virtual-desktop).
    fill_rrect(pm, layout.video_dest, 4.0, [0x0D, 0x10, 0x16, 0xFF]);
    if !inp.dwm_attached || inp.source_minimized {
        let msg = if inp.source_minimized {
            t("video_overlay.minimized_hint", &[])
        } else if inp.telemetry.title_token.is_some() {
            t("video_overlay.connecting_hint", &[])
        } else {
            t("video_overlay.waiting_hint", &[])
        };
        let mut pm_mut = pm.as_mut();
        fonts.draw_text(
            &mut pm_mut,
            &msg,
            (layout.video_dest.x + 16) as f32,
            (layout.video_dest.y + layout.video_dest.height / 2 - 10) as f32,
            Some((layout.video_dest.width - 32).max(40) as f32),
            TextAlign::Center,
            Wrap::WordOrGlyph,
            Ellipsize::End(EllipsizeHeightLimit::Lines(2)),
            TextStyle::new(
                13.0,
                FontWeightRole::Semibold,
                if inp.source_minimized {
                    ui_theme::AMBER_STANDBY
                } else {
                    ui_theme::PARCHMENT_SECONDARY
                },
            ),
            TextEffect::None,
        );
    }

    // 2. Bottom 34px Teyvat Craft control bar.
    fill_rrect(pm, layout.bar_rect, 2.0, [0x18, 0x1C, 0x26, 0xFF]);
    let mut sep = PathBuilder::new();
    sep.move_to(layout.bar_rect.x as f32, layout.bar_rect.y as f32 + 0.5);
    sep.line_to(
        (layout.bar_rect.x + layout.bar_rect.width) as f32,
        layout.bar_rect.y as f32 + 0.5,
    );
    if let Some(p) = sep.finish() {
        let mut sp = Paint::default();
        sp.set_color_rgba8(0xD3, 0xBC, 0x8E, 0x48);
        pm.stroke_path(
            &p,
            &sp,
            &Stroke {
                width: 1.0,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }

    let draw_btn = |pm: &mut Pixmap,
                    fonts: &mut HudFonts,
                    rect: RectI32,
                    label: &str,
                    active: bool,
                    hovered: bool,
                    accent_rgba: Option<[u8; 4]>| {
        let bg = if hovered {
            [0x39, 0x42, 0x58, 0xFF]
        } else if active {
            [0x2F, 0x36, 0x48, 0xFF]
        } else {
            [0x22, 0x27, 0x35, 0xFF]
        };
        fill_rrect(pm, rect, 4.0, bg);
        let border = if hovered {
            ui_theme::BRIGHT_GOLD
        } else {
            accent_rgba.unwrap_or([0xD3, 0xBC, 0x8E, 0x44])
        };
        stroke_rrect(pm, rect, 4.0, 1.0, border);
        let fg = accent_rgba.unwrap_or(if hovered || active {
            ui_theme::BRIGHT_GOLD
        } else {
            ui_theme::PARCHMENT_INK
        });
        let mut pm_mut = pm.as_mut();
        fonts.draw_text(
            &mut pm_mut,
            label,
            rect.x as f32,
            rect.y as f32 + 3.5,
            Some(rect.width as f32),
            TextAlign::Center,
            Wrap::None,
            Ellipsize::None,
            TextStyle::new(11.0, FontWeightRole::Bold, fg),
            TextEffect::None,
        );
    };

    let play_label = if inp.telemetry.paused { ">" } else { "||" };
    draw_btn(
        pm,
        fonts,
        layout.play_pause_rect,
        play_label,
        inp.telemetry.paused,
        inp.hover_hit == VideoBarHit::PlayPause,
        if inp.follow_state.paused {
            Some([0xF4, 0x72, 0xB6, 0xFF])
        } else {
            None
        },
    );
    draw_btn(
        pm,
        fonts,
        layout.back5_rect,
        "-5",
        false,
        inp.hover_hit == VideoBarHit::Back5,
        None,
    );
    draw_btn(
        pm,
        fonts,
        layout.fwd5_rect,
        "+5",
        false,
        inp.hover_hit == VideoBarHit::Fwd5,
        None,
    );

    // 3. Center 60 FPS interactive progress scrubber + MM:SS / MM:SS readout.
    let eff_t = inp.effective_time_s();
    let dur = inp.telemetry.duration_s.max(0.0);
    let frac = if dur > 0.0 {
        (eff_t / dur).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let time_str = if dur > 0.0 {
        format!("{} / {}", format_video_time(eff_t), format_video_time(dur))
    } else {
        format_video_time(eff_t)
    };
    {
        let mut pm_mut = pm.as_mut();
        fonts.draw_text(
            &mut pm_mut,
            &time_str,
            (layout.scrub_rect.x + 4) as f32,
            (layout.scrub_rect.y + 1) as f32,
            Some((layout.scrub_rect.width - 8).max(20) as f32),
            TextAlign::Left,
            Wrap::None,
            Ellipsize::End(EllipsizeHeightLimit::Lines(1)),
            TextStyle::new(
                10.5,
                FontWeightRole::Semibold,
                if inp.scrub_preview_s.is_some() {
                    ui_theme::BRIGHT_GOLD
                } else {
                    ui_theme::PARCHMENT_SECONDARY
                },
            ),
            TextEffect::None,
        );
        let hint_tag = if inp.alt_interactive || inp.scrub_preview_s.is_some() {
            "60fps"
        } else {
            "Alt"
        };
        fonts.draw_text(
            &mut pm_mut,
            hint_tag,
            (layout.scrub_rect.x + 4) as f32,
            (layout.scrub_rect.y + 1) as f32,
            Some((layout.scrub_rect.width - 8).max(20) as f32),
            TextAlign::Right,
            Wrap::None,
            Ellipsize::None,
            TextStyle::new(
                9.5,
                FontWeightRole::Regular,
                if inp.alt_interactive {
                    ui_theme::EMERALD_ACTIVE
                } else {
                    [0x86, 0x8E, 0xA0, 0xFF]
                },
            ),
            TextEffect::None,
        );
    }

    let track_x = layout.scrub_rect.x + 4;
    let track_w = (layout.scrub_rect.width - 8).max(16);
    let track_y = layout.scrub_rect.y + layout.scrub_rect.height - 9;
    let track_h = 4;
    fill_rrect(
        pm,
        RectI32 {
            x: track_x,
            y: track_y,
            width: track_w,
            height: track_h,
        },
        2.0,
        [0x2E, 0x36, 0x49, 0xFF],
    );
    let fill_w = ((track_w as f32) * frac).round() as i32;
    let fill_rgba = if inp.follow_state.paused {
        [0xF4, 0x72, 0xB6, 0xFF]
    } else {
        [0xF5, 0xD6, 0x88, 0xFF]
    };
    if fill_w > 0 {
        fill_rrect(
            pm,
            RectI32 {
                x: track_x,
                y: track_y,
                width: fill_w.min(track_w),
                height: track_h,
            },
            2.0,
            fill_rgba,
        );
    }
    let knob_x = track_x as f32 + (track_w as f32) * frac;
    let knob_y = track_y as f32 + track_h as f32 * 0.5;
    let scrubbing = inp.scrub_preview_s.is_some() || inp.hover_hit == VideoBarHit::ScrubTrack;
    let knob_r = if scrubbing { 5.5 } else { 4.2 };
    if scrubbing && let Some(halo) = PathBuilder::from_circle(knob_x, knob_y, knob_r + 3.0) {
        let mut hp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        hp.set_color_rgba8(fill_rgba[0], fill_rgba[1], fill_rgba[2], 70);
        pm.fill_path(&halo, &hp, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(knob) = PathBuilder::from_circle(knob_x, knob_y, knob_r) {
        let mut kp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        kp.set_color_rgba8(fill_rgba[0], fill_rgba[1], fill_rgba[2], 0xFF);
        pm.fill_path(&knob, &kp, FillRule::Winding, Transform::identity(), None);
    }

    // 4. Optional status pill (Follow-Play distance / UG / Restore / resolution).
    if layout.status_rect.width > 0 {
        let (pill_txt, pill_accent) = if inp.source_minimized {
            (t("video_overlay.restore_btn", &[]), ui_theme::AMBER_STANDBY)
        } else if inp.follow_state.active {
            if inp.follow_state.paused {
                let d = inp
                    .follow_state
                    .distance_m
                    .map(|v| format!("{}m", v.round() as i32))
                    .unwrap_or_else(|| "||".to_owned());
                (format!("⏸ {d}"), [0xF4, 0x72, 0xB6, 0xFF])
            } else if inp.follow_state.is_underground {
                let d = inp
                    .follow_state
                    .distance_m
                    .map(|v| format!("UG {}m", v.round() as i32))
                    .unwrap_or_else(|| "UG".to_owned());
                (d, ui_theme::TELEMETRY_CYAN)
            } else {
                let d = inp
                    .follow_state
                    .distance_m
                    .map(|v| format!("{}m", v.round() as i32))
                    .unwrap_or_else(|| "Sync".to_owned());
                (d, ui_theme::EMERALD_ACTIVE)
            }
        } else if let Some([_, vh]) = inp.telemetry.video_res {
            (format!("{vh}p"), ui_theme::ANTIQUE_GOLD)
        } else {
            ("60fps".to_owned(), ui_theme::ANTIQUE_GOLD)
        };
        draw_btn(
            pm,
            fonts,
            layout.status_rect,
            &pill_txt,
            inp.source_minimized,
            inp.hover_hit == VideoBarHit::RestoreSource,
            Some(pill_accent),
        );
    }

    // 5. Right buttons: Mute (universal vector speaker glyph), Speed, Close.
    let mute_hovered = inp.hover_hit == VideoBarHit::Mute;
    let mute_accent = if inp.telemetry.muted {
        ui_theme::MUTED_INK
    } else {
        ui_theme::EMERALD_ACTIVE
    };
    draw_btn(
        pm,
        fonts,
        layout.mute_rect,
        "",
        !inp.telemetry.muted,
        mute_hovered,
        Some(mute_accent),
    );
    {
        let mr = layout.mute_rect;
        let cx = mr.x as f32 + mr.width as f32 * 0.5;
        let cy = mr.y as f32 + mr.height as f32 * 0.5;
        let col = if mute_hovered {
            ui_theme::BRIGHT_GOLD
        } else {
            mute_accent
        };
        let mut p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        p.set_color_rgba8(col[0], col[1], col[2], col[3]);
        // Speaker body + flared cone.
        let mut body = PathBuilder::new();
        body.move_to(cx - 5.5, cy - 2.2);
        body.line_to(cx - 2.8, cy - 2.2);
        body.line_to(cx + 0.6, cy - 5.0);
        body.line_to(cx + 0.6, cy + 5.0);
        body.line_to(cx - 2.8, cy + 2.2);
        body.line_to(cx - 5.5, cy + 2.2);
        body.close();
        if let Some(path) = body.finish() {
            pm.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
        }
        let st = Stroke {
            width: 1.4,
            ..Stroke::default()
        };
        if inp.telemetry.muted {
            // Muted X cross next to speaker cone.
            let mut cross = PathBuilder::new();
            cross.move_to(cx + 2.6, cy - 2.6);
            cross.line_to(cx + 6.4, cy + 2.6);
            cross.move_to(cx + 6.4, cy - 2.6);
            cross.line_to(cx + 2.6, cy + 2.6);
            if let Some(path) = cross.finish() {
                pm.stroke_path(&path, &p, &st, Transform::identity(), None);
            }
        } else {
            // Two subtle sound wave arcs.
            let mut w1 = PathBuilder::new();
            w1.move_to(cx + 2.8, cy - 2.4);
            w1.quad_to(cx + 4.8, cy, cx + 2.8, cy + 2.4);
            if let Some(path) = w1.finish() {
                pm.stroke_path(&path, &p, &st, Transform::identity(), None);
            }
            let mut w2 = PathBuilder::new();
            w2.move_to(cx + 4.9, cy - 4.2);
            w2.quad_to(cx + 7.6, cy, cx + 4.9, cy + 4.2);
            if let Some(path) = w2.finish() {
                pm.stroke_path(&path, &p, &st, Transform::identity(), None);
            }
        }
    }
    let rate_lbl = if (inp.telemetry.playback_rate - 1.0).abs() < 0.02 {
        "1x".to_owned()
    } else if (inp.telemetry.playback_rate * 10.0).fract().abs() < 0.05 {
        format!("{:.1}x", inp.telemetry.playback_rate)
    } else {
        format!("{:.2}x", inp.telemetry.playback_rate)
    };
    draw_btn(
        pm,
        fonts,
        layout.rate_rect,
        &rate_lbl,
        (inp.telemetry.playback_rate - 1.0).abs() >= 0.05,
        inp.hover_hit == VideoBarHit::Rate,
        None,
    );
    draw_btn(
        pm,
        fonts,
        layout.close_rect,
        "x",
        false,
        inp.hover_hit == VideoBarHit::Close,
        if inp.hover_hit == VideoBarHit::Close {
            Some(ui_theme::CRIMSON_OFFLINE)
        } else {
            None
        },
    );

    // 6. Outer border (bright gold + corner resize ticks in Alt+F3 Edit Mode).
    let border_col = if inp.edit_mode {
        [0xF5, 0xD6, 0x88, 0xFF]
    } else if inp.follow_state.paused {
        [0xF4, 0x72, 0xB6, 0xB8]
    } else {
        [0xD3, 0xBC, 0x8E, 0x66]
    };
    stroke_rrect(
        pm,
        RectI32 {
            x: 1,
            y: 1,
            width: inp.width - 2,
            height: inp.height - 2,
        },
        4.0,
        if inp.edit_mode { 2.0 } else { 1.0 },
        border_col,
    );
}

struct SharedState {
    game_rect: RectI32,
    rel_rect: Option<[f64; 4]>,
    opacity: f64,
    capture_visible: bool,
    combat_faded: bool,
    edit_mode: bool,
    visible: bool,
    lease_until: Option<Instant>,
    telemetry: FollowPlayVideoTelemetry,
    telemetry_updated_at: Instant,
    follow_state: VideoFollowHudState,
    dirty: bool,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            game_rect: RectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            rel_rect: None,
            opacity: DEFAULT_VIDEO_OVERLAY_OPACITY,
            capture_visible: false,
            combat_faded: false,
            edit_mode: false,
            visible: false,
            lease_until: None,
            telemetry: FollowPlayVideoTelemetry::default(),
            telemetry_updated_at: Instant::now(),
            follow_state: VideoFollowHudState::default(),
            dirty: true,
        }
    }
}

/// Thread-safe handle owning the 60 FPS floating video overlay window.
/// Dropping or calling `stop()` tears down the window, DWM thumbnail, and UI thread (`0%` overhead).
pub struct VideoOverlayController {
    shared: Arc<Mutex<SharedState>>,
    running: Arc<AtomicBool>,
    dwm_attached: Arc<AtomicBool>,
    #[cfg(windows)]
    hwnd_raw: Arc<std::sync::atomic::AtomicIsize>,
    #[cfg(windows)]
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl VideoOverlayController {
    pub fn start(
        rel_rect: Option<[f64; 4]>,
        opacity: f64,
        capture_visible: bool,
        on_command: Option<VideoOverlayCommandCallback>,
        on_layout: Option<VideoOverlayLayoutCallback>,
    ) -> Self {
        Self::start_with_offset(
            rel_rect,
            opacity,
            capture_visible,
            (0, 0),
            on_command,
            on_layout,
        )
    }

    pub fn start_with_offset(
        rel_rect: Option<[f64; 4]>,
        opacity: f64,
        capture_visible: bool,
        screen_offset: (i32, i32),
        on_command: Option<VideoOverlayCommandCallback>,
        on_layout: Option<VideoOverlayLayoutCallback>,
    ) -> Self {
        let shared = Arc::new(Mutex::new(SharedState {
            rel_rect,
            opacity: opacity.clamp(VIDEO_OVERLAY_OPACITY_MIN, VIDEO_OVERLAY_OPACITY_MAX),
            capture_visible,
            ..SharedState::default()
        }));
        let running = Arc::new(AtomicBool::new(true));
        let dwm_attached = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        {
            let hwnd_raw = Arc::new(std::sync::atomic::AtomicIsize::new(0));
            let s_clone = Arc::clone(&shared);
            let r_clone = Arc::clone(&running);
            let d_clone = Arc::clone(&dwm_attached);
            let h_clone = Arc::clone(&hwnd_raw);
            let handle = std::thread::Builder::new()
                .name("gh-video-overlay".to_owned())
                .spawn(move || {
                    win32_impl::run_overlay_thread(
                        s_clone,
                        r_clone,
                        d_clone,
                        h_clone,
                        screen_offset,
                        on_command,
                        on_layout,
                    );
                })
                .ok();
            Self {
                shared,
                running,
                dwm_attached,
                hwnd_raw,
                thread: Mutex::new(handle),
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (screen_offset, on_command, on_layout);
            Self {
                shared,
                running,
                dwm_attached,
            }
        }
    }

    pub fn is_dwm_attached(&self) -> bool {
        self.dwm_attached.load(Ordering::Acquire)
    }

    pub fn raw_hwnd(&self) -> Option<isize> {
        #[cfg(windows)]
        {
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            (raw != 0).then_some(raw)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn update_telemetry(&self, telemetry: FollowPlayVideoTelemetry) {
        if let Ok(mut g) = self.shared.lock() {
            g.telemetry = telemetry;
            g.telemetry_updated_at = Instant::now();
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn update_follow_state(&self, follow: VideoFollowHudState) {
        if let Ok(mut g) = self.shared.lock()
            && g.follow_state != follow
        {
            g.follow_state = follow;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn update_game_window(&self, game_rect: RectI32, visible: bool, lease_ms: u64) {
        if let Ok(mut g) = self.shared.lock() {
            if g.game_rect != game_rect {
                g.game_rect = game_rect;
                g.dirty = true;
            }
            if visible {
                g.visible = true;
                g.lease_until = Some(Instant::now() + Duration::from_millis(lease_ms.max(400)));
            } else {
                g.visible = false;
                g.lease_until = None;
            }
        }
        self.wake_ui();
    }

    pub fn set_edit_mode(&self, enabled: bool) {
        if let Ok(mut g) = self.shared.lock()
            && g.edit_mode != enabled
        {
            g.edit_mode = enabled;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn set_capture_visible(&self, vis: bool) {
        if let Ok(mut g) = self.shared.lock()
            && g.capture_visible != vis
        {
            g.capture_visible = vis;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn set_combat_faded(&self, faded: bool) {
        if let Ok(mut g) = self.shared.lock()
            && g.combat_faded != faded
        {
            g.combat_faded = faded;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn set_opacity(&self, opacity: f64) {
        let clamped = opacity.clamp(VIDEO_OVERLAY_OPACITY_MIN, VIDEO_OVERLAY_OPACITY_MAX);
        if let Ok(mut g) = self.shared.lock()
            && (g.opacity - clamped).abs() > 1e-3
        {
            g.opacity = clamped;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn reset_layout(&self) {
        if let Ok(mut g) = self.shared.lock() {
            g.rel_rect = None;
            g.dirty = true;
        }
        self.wake_ui();
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn is_visible(&self) -> bool {
        self.shared
            .lock()
            .map(|g| g.visible || g.edit_mode)
            .unwrap_or(false)
    }

    pub fn current_telemetry(&self) -> FollowPlayVideoTelemetry {
        self.shared
            .lock()
            .map(|g| g.telemetry.clone())
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        #[cfg(windows)]
        {
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void)),
                        win32_impl::WM_APP_VO_CLOSE,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                }
            }
            if let Ok(mut slot) = self.thread.lock()
                && let Some(handle) = slot.take()
            {
                crate::layered::join_with_timeout(handle, Duration::from_millis(1200));
            }
        }
    }

    fn wake_ui(&self) {
        #[cfg(windows)]
        {
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void)),
                        win32_impl::WM_APP_VO_SYNC,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                }
            }
        }
    }
}

impl Drop for VideoOverlayController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod win32_impl {
    use super::*;
    use crate::combat_fade::COMBAT_FADE_MIN_ALPHA;
    use crate::layered::{OFFSCREEN_TEST_OFFSET, is_hud_offscreen_env, resolve_screen_offset};
    use crate::radar_map::{radar_overlaps_cv_zones, radar_rect_to_relative};
    use gh_core::WM_APP;
    use gh_win32::virtual_desktop;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::AtomicIsize;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
        DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND, DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail,
        DwmUpdateThumbnailProperties,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint,
        InvalidateRect, PAINTSTRUCT, StretchDIBits,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, VK_MENU,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, CURSOR_SHOWING, CURSORINFO, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, EnumWindows, GWL_EXSTYLE, GWLP_USERDATA, GetClientRect, GetCursorInfo,
        GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION,
        HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_BOTTOM, HWND_TOPMOST,
        IsIconic, IsWindow, IsWindowVisible, KillTimer, MA_NOACTIVATE, MSG, PostQuitMessage,
        RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WDA_EXCLUDEFROMCAPTURE,
        WDA_NONE, WM_CAPTURECHANGED, WM_DESTROY, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOVE, WM_NCCREATE, WM_NCHITTEST, WM_PAINT,
        WM_SIZE, WM_SIZING, WM_TIMER, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT,
        WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WNDCLASSW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, LWA_ALPHA,
    };
    use windows::core::{BOOL, PCWSTR, PWSTR};

    pub const WM_APP_VO_SYNC: u32 = WM_APP + 61;
    pub const WM_APP_VO_CLOSE: u32 = WM_APP + 62;
    const TIMER_VO_TICK: usize = 501;
    const TIMER_VO_ALT: usize = 502;
    const TIMER_VO_WDA: usize = 503;
    const ALT_POLL_IDLE_MS: u32 = 50;
    const ALT_POLL_FAST_MS: u32 = 16;

    const ALLOWED_BROWSER_EXES: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "firefox.exe",
        "chromium.exe",
        "coccoc.exe",
        "browser.exe",
        "arc.exe",
        "zen.exe",
        "waterfox.exe",
        "thorium.exe",
    ];

    const EX_CLICK_THROUGH: u32 = WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOOLWINDOW.0;
    const EX_INTERACTIVE: u32 = EX_CLICK_THROUGH & !WS_EX_TRANSPARENT.0;

    fn process_basename_lower(hwnd: HWND) -> Option<String> {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 {
            return None;
        }
        let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                proc,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .is_ok();
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(proc);
        }
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/'])
            .next()
            .map(|s| s.to_ascii_lowercase())
    }

    struct FindBrowserCtx {
        needle: String,
        self_hwnd: HWND,
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_browser_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut FindBrowserCtx) };
        if hwnd == ctx.self_hwnd {
            return BOOL(1);
        }
        if !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 || len > 512 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if n <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if !title.contains(&ctx.needle) {
            return BOOL(1);
        }
        if let Some(exe) = process_basename_lower(hwnd)
            && ALLOWED_BROWSER_EXES.contains(&exe.as_str())
        {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    fn find_browser_hwnd_by_token(token: &str, self_hwnd: HWND) -> Option<HWND> {
        let needle = format!("[{token}]");
        let mut ctx = FindBrowserCtx {
            needle,
            self_hwnd,
            found: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_browser_cb),
                LPARAM(&mut ctx as *mut FindBrowserCtx as isize),
            );
        }
        ctx.found
    }

    fn is_cursor_visible() -> bool {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 }
    }

    struct UiRuntime {
        hwnd: HWND,
        shared: Arc<Mutex<SharedState>>,
        running: Arc<AtomicBool>,
        dwm_attached: Arc<AtomicBool>,
        on_command: Option<VideoOverlayCommandCallback>,
        on_layout: Option<VideoOverlayLayoutCallback>,
        fonts: HudFonts,
        screen_offset: (i32, i32),
        rect: RectI32,
        shown: bool,
        interactive: bool,
        effective_alpha: f32,
        applied_alpha: u8,
        applied_wda: u32,
        src_hwnd: Option<HWND>,
        attached_token: Option<String>,
        thumb: isize,
        last_dwm_rects: Option<([i32; 4], [i32; 4])>,
        source_minimized: bool,
        hover_hit: VideoBarHit,
        dragging_scrub: bool,
        scrub_preview_s: Option<f64>,
        last_scrub_push: Instant,
        last_tick: Instant,
        last_src_scan: Instant,
        fast_timer_active: bool,
        last_render_sig: Option<u64>,
        pixmap_buf: Option<Pixmap>,
        bgra_buf: Vec<u8>,
        buf_w: i32,
        buf_h: i32,
    }

    impl UiRuntime {
        fn unregister_thumb(&mut self) {
            if self.thumb != 0 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(self.thumb);
                }
                self.thumb = 0;
            }
            self.src_hwnd = None;
            self.attached_token = None;
            self.last_dwm_rects = None;
            self.dwm_attached.store(false, Ordering::Release);
        }

        fn emit_cmd(&self, cmd: FollowPlayOverlayCommand) {
            if let Some(ref cb) = self.on_command {
                cb(cmd);
            }
        }

        fn set_interactive_style(&mut self, want: bool) {
            if self.interactive == want {
                return;
            }
            self.interactive = want;
            let ex = if want { EX_INTERACTIVE } else { EX_CLICK_THROUGH };
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }

        fn apply_alpha(&mut self, alpha: u8, force: bool) {
            if !force && self.applied_alpha == alpha {
                return;
            }
            self.applied_alpha = alpha;
            unsafe {
                let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            }
        }

        fn apply_capture_affinity(&mut self, want_visible: bool, game_rect: RectI32) {
            let overlaps_cv = radar_overlaps_cv_zones(self.rect, game_rect);
            let wda = if want_visible && !overlaps_cv {
                WDA_NONE.0
            } else {
                WDA_EXCLUDEFROMCAPTURE.0
            };
            if self.applied_wda != wda {
                self.applied_wda = wda;
                unsafe {
                    let _ = SetWindowDisplayAffinity(
                        self.hwnd,
                        windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY(wda),
                    );
                }
            }
        }

        fn sync_dwm_thumbnail(&mut self, telemetry: &FollowPlayVideoTelemetry) {
            if virtual_desktop::active().is_some() {
                self.unregister_thumb();
                self.source_minimized = false;
                return;
            }

            let Some(ref token) = telemetry.title_token else {
                self.unregister_thumb();
                self.source_minimized = false;
                return;
            };

            let token_changed = self.attached_token.as_deref() != Some(token.as_str());
            let src_valid = !token_changed
                && self
                    .src_hwnd
                    .is_some_and(|h| unsafe { IsWindow(Some(h)).as_bool() });
            if !src_valid {
                self.unregister_thumb();
                if token_changed || self.last_src_scan.elapsed() >= Duration::from_millis(350) {
                    self.last_src_scan = Instant::now();
                    if let Some(found) = find_browser_hwnd_by_token(token, self.hwnd) {
                        self.src_hwnd = Some(found);
                        self.attached_token = Some(token.clone());
                    }
                }
            }

            let Some(src) = self.src_hwnd else {
                self.source_minimized = false;
                return;
            };

            self.source_minimized = unsafe { IsIconic(src).as_bool() };
            if self.source_minimized {
                if self.thumb != 0 {
                    unsafe {
                        let _ = DwmUnregisterThumbnail(self.thumb);
                    }
                    self.thumb = 0;
                    self.last_dwm_rects = None;
                    self.dwm_attached.store(false, Ordering::Release);
                }
                return;
            }

            let mut freshly_registered = false;
            if self.thumb == 0 {
                if let Ok(th) = unsafe { DwmRegisterThumbnail(self.hwnd, src) } {
                    self.thumb = th;
                    self.last_dwm_rects = None;
                    freshly_registered = true;
                } else {
                    self.dwm_attached.store(false, Ordering::Release);
                    return;
                }
            }

            let mut cr = RECT::default();
            if unsafe { GetClientRect(src, &mut cr) }.is_err() {
                return;
            }
            let cw = (cr.right - cr.left).max(1);
            let ch = (cr.bottom - cr.top).max(1);
            let [sl, st, sr, sb] = compute_dwm_source_crop(cw, ch, telemetry);
            let layout = VideoBarLayout::compute(self.rect.width, self.rect.height, true);
            let src_arr = [sl, st, sr, sb];
            let dst_arr = [
                layout.video_dest.x,
                layout.video_dest.y,
                layout.video_dest.x + layout.video_dest.width,
                layout.video_dest.y + layout.video_dest.height,
            ];
            if !freshly_registered && self.last_dwm_rects == Some((src_arr, dst_arr)) {
                return;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT {
                    left: dst_arr[0],
                    top: dst_arr[1],
                    right: dst_arr[2],
                    bottom: dst_arr[3],
                },
                rcSource: RECT {
                    left: src_arr[0],
                    top: src_arr[1],
                    right: src_arr[2],
                    bottom: src_arr[3],
                },
                // Keep DWM thumbnail opacity at 255: SetLayeredWindowAttributes(LWA_ALPHA) already
                // scales the whole HWND (bar + thumbnail) uniformly — avoiding alpha*alpha double-dimming!
                opacity: 255,
                fVisible: BOOL(1),
                fSourceClientAreaOnly: BOOL(1),
            };
            if unsafe { DwmUpdateThumbnailProperties(self.thumb, &props) }.is_ok() {
                self.last_dwm_rects = Some((src_arr, dst_arr));
                self.dwm_attached.store(true, Ordering::Release);
            } else {
                self.unregister_thumb();
            }
        }

        fn restore_minimized_source(&mut self) {
            if let Some(src) = self.src_hwnd
                && unsafe { IsWindow(Some(src)).as_bool() && IsIconic(src).as_bool() }
            {
                unsafe {
                    let _ = ShowWindow(src, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        src,
                        Some(HWND_BOTTOM),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                self.source_minimized = false;
            }
            self.emit_cmd(FollowPlayOverlayCommand::RestoreSourceWindow);
        }

        fn sync_and_paint(&mut self) {
            let now = Instant::now();
            let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.004, 0.2);
            self.last_tick = now;

            let (
                game_rect,
                rel_rect,
                opacity,
                capture_visible,
                combat_faded,
                edit_mode,
                should_show,
                telemetry,
                telemetry_age_s,
                follow_state,
            ) = {
                let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let lease_ok = g.lease_until.is_some_and(|u| u > now);
                let show = g.edit_mode || (g.visible && lease_ok);
                g.dirty = false;
                (
                    g.game_rect,
                    g.rel_rect,
                    g.opacity,
                    g.capture_visible,
                    g.combat_faded,
                    g.edit_mode,
                    show,
                    g.telemetry.clone(),
                    now.saturating_duration_since(g.telemetry_updated_at)
                        .as_secs_f64(),
                    g.follow_state.clone(),
                )
            };

            if !should_show {
                if self.dragging_scrub {
                    self.dragging_scrub = false;
                    self.scrub_preview_s = None;
                    if virtual_desktop::active().is_none() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                }
                if self.fast_timer_active {
                    self.fast_timer_active = false;
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_VO_ALT, ALT_POLL_IDLE_MS, None);
                    }
                }
                if self.shown {
                    self.shown = false;
                    self.set_interactive_style(false);
                    unsafe {
                        let _ = ShowWindow(self.hwnd, SW_HIDE);
                    }
                    if let Some(desk) = virtual_desktop::active() {
                        desk.on_hide(self.hwnd.0 as isize);
                    }
                }
                return;
            }

            // Recompute target rect unless the user is actively moving/resizing in Edit Mode.
            let target_rect = resolve_video_overlay_rect(rel_rect, game_rect);
            if !edit_mode && self.rect != target_rect {
                self.rect = target_rect;
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        self.rect.x + self.screen_offset.0,
                        self.rect.y + self.screen_offset.1,
                        self.rect.width,
                        self.rect.height,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            }

            // Smooth Combat Auto-Fade / base opacity.
            let base_alpha = (opacity * 255.0).round().clamp(115.0, 255.0) as f32;
            let target_alpha = if combat_faded && !edit_mode && !self.dragging_scrub {
                base_alpha.min(COMBAT_FADE_MIN_ALPHA as f32)
            } else {
                base_alpha
            };
            let tau = if target_alpha < self.effective_alpha {
                0.08
            } else {
                0.14
            };
            self.effective_alpha += (target_alpha - self.effective_alpha) * (1.0 - (-dt / tau).exp());
            if (self.effective_alpha - target_alpha).abs() < 1.0 {
                self.effective_alpha = target_alpha;
            }
            let alpha_u8 = self.effective_alpha.round().clamp(40.0, 255.0) as u8;
            self.apply_alpha(alpha_u8, !self.shown);
            self.apply_capture_affinity(capture_visible, game_rect);

            if !self.shown {
                self.shown = true;
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        self.rect.x + self.screen_offset.0,
                        self.rect.y + self.screen_offset.1,
                        self.rect.width,
                        self.rect.height,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            }

            self.sync_dwm_thumbnail(&telemetry);

            // Alt-interactive gating (click-through unless Edit Mode, active drag, or Alt over bar).
            let (has_pt, local_x, local_y, cursor_vis, alt_down) =
                if let Some(desk) = virtual_desktop::active() {
                    let alt = desk.is_key_down(i32::from(VK_MENU.0));
                    match desk.cursor() {
                        Some((cx, cy)) => (true, cx - self.rect.x, cy - self.rect.y, true, alt),
                        None => (false, -1, -1, false, alt),
                    }
                } else {
                    let mut pt = POINT::default();
                    let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
                    (
                        ok,
                        pt.x - (self.rect.x + self.screen_offset.0),
                        pt.y - (self.rect.y + self.screen_offset.1),
                        is_cursor_visible(),
                        unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 },
                    )
                };
            let in_bar = has_pt
                && local_x >= 0
                && local_x < self.rect.width
                && local_y >= self.rect.height - VIDEO_OVERLAY_BAR_H - VIDEO_OVERLAY_BORDER
                && local_y < self.rect.height;
            let alt_interactive =
                edit_mode || self.dragging_scrub || (alt_down && cursor_vis && in_bar);
            self.set_interactive_style(alt_interactive);

            // Adaptive timer rate: 16ms (60 FPS) only while scrubbing, fading, or Alt-hovering;
            // drops to 50ms (20 Hz) during steady gameplay for near-zero CPU wakeups.
            let fading = (self.effective_alpha - target_alpha).abs() >= 1.0;
            let want_fast = self.dragging_scrub || fading || alt_interactive || alt_down;
            if want_fast != self.fast_timer_active {
                self.fast_timer_active = want_fast;
                let ms = if want_fast { ALT_POLL_FAST_MS } else { ALT_POLL_IDLE_MS };
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_VO_ALT, ms, None);
                }
            }

            let layout = VideoBarLayout::compute(
                self.rect.width,
                self.rect.height,
                self.source_minimized || follow_state.active || telemetry.video_res.is_some(),
            );
            self.hover_hit = if alt_interactive && !edit_mode && has_pt {
                layout.hit_test(local_x, local_y, self.source_minimized)
            } else {
                VideoBarHit::None
            };

            let render_inp = VideoOverlayRenderInput {
                width: self.rect.width,
                height: self.rect.height,
                telemetry,
                telemetry_age_s,
                follow_state,
                dwm_attached: self.thumb != 0,
                source_minimized: self.source_minimized,
                edit_mode,
                alt_interactive,
                hover_hit: self.hover_hit,
                scrub_preview_s: self.scrub_preview_s,
            };

            let sig = video_overlay_render_signature(&render_inp);
            if self.last_render_sig == Some(sig) && self.buf_w == self.rect.width && self.buf_h == self.rect.height {
                return;
            }
            self.last_render_sig = Some(sig);

            if let Some(pm) = render_video_overlay_into(&mut self.fonts, &render_inp, &mut self.pixmap_buf) {
                let bytes = pm.data();
                self.buf_w = pm.width() as i32;
                self.buf_h = pm.height() as i32;
                self.bgra_buf.resize(bytes.len(), 0);
                for (src, dst) in bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(self.bgra_buf.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = src[3];
                }
                if let Some(desk) = virtual_desktop::active() {
                    desk.on_present(
                        self.hwnd.0 as isize,
                        "GH_VideoFollowOverlay60",
                        Some((self.rect.x, self.rect.y)),
                        (self.buf_w, self.buf_h),
                        alpha_u8,
                        true,
                        self.bgra_buf.clone(),
                    );
                }
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
        }

        fn handle_lbutton_down(&mut self, lx: i32, ly: i32) {
            let (edit_mode, telemetry, follow_active) = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (g.edit_mode, g.telemetry.clone(), g.follow_state.active)
            };
            if edit_mode {
                return;
            }
            let layout = VideoBarLayout::compute(
                self.rect.width,
                self.rect.height,
                self.source_minimized || follow_active || telemetry.video_res.is_some(),
            );
            match layout.hit_test(lx, ly, self.source_minimized) {
                VideoBarHit::PlayPause => self.emit_cmd(FollowPlayOverlayCommand::PlayPause),
                VideoBarHit::Back5 => self.emit_cmd(FollowPlayOverlayCommand::SeekRel(-5.0)),
                VideoBarHit::Fwd5 => self.emit_cmd(FollowPlayOverlayCommand::SeekRel(5.0)),
                VideoBarHit::Mute => self.emit_cmd(FollowPlayOverlayCommand::ToggleMute),
                VideoBarHit::Rate => {
                    let next = next_playback_speed(telemetry.playback_rate);
                    self.emit_cmd(FollowPlayOverlayCommand::SetRate(next));
                }
                VideoBarHit::Close => self.emit_cmd(FollowPlayOverlayCommand::CloseOverlay),
                VideoBarHit::RestoreSource => self.restore_minimized_source(),
                VideoBarHit::ScrubTrack => {
                    if telemetry.duration_s > 0.0 {
                        let t_s = layout.scrub_time_for_x(lx, telemetry.duration_s);
                        self.dragging_scrub = true;
                        self.scrub_preview_s = Some(t_s);
                        self.last_scrub_push = Instant::now();
                        if virtual_desktop::active().is_none() {
                            unsafe {
                                SetCapture(self.hwnd);
                            }
                        }
                        self.emit_cmd(FollowPlayOverlayCommand::SeekTo(t_s));
                        self.sync_and_paint();
                    }
                }
                VideoBarHit::None => {}
            }
        }

        fn handle_mouse_move(&mut self, lx: i32) {
            if !self.dragging_scrub {
                return;
            }
            let (dur, follow_active, has_res) = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.telemetry.duration_s,
                    g.follow_state.active,
                    g.telemetry.video_res.is_some(),
                )
            };
            let layout = VideoBarLayout::compute(
                self.rect.width,
                self.rect.height,
                self.source_minimized || follow_active || has_res,
            );
            let t_s = layout.scrub_time_for_x(lx, dur);
            self.scrub_preview_s = Some(t_s);
            if self.last_scrub_push.elapsed() >= Duration::from_millis(33) {
                self.last_scrub_push = Instant::now();
                self.emit_cmd(FollowPlayOverlayCommand::SeekTo(t_s));
            }
            self.sync_and_paint();
        }

        fn finish_scrub_drag(&mut self) {
            if !self.dragging_scrub {
                return;
            }
            self.dragging_scrub = false;
            if virtual_desktop::active().is_none() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if let Some(t_s) = self.scrub_preview_s.take() {
                self.emit_cmd(FollowPlayOverlayCommand::SeekTo(t_s));
            }
            self.sync_and_paint();
        }

        fn persist_edit_layout(&mut self) {
            let mut wr = RECT::default();
            if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
                return;
            }
            self.rect = RectI32 {
                x: wr.left - self.screen_offset.0,
                y: wr.top - self.screen_offset.1,
                width: (wr.right - wr.left).clamp(VIDEO_OVERLAY_MIN_W, VIDEO_OVERLAY_MAX_W),
                height: (wr.bottom - wr.top).max(VIDEO_OVERLAY_BAR_H + 60),
            };
            let game_rect = {
                let g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                g.game_rect
            };
            if let Some(rel) = radar_rect_to_relative(self.rect, game_rect) {
                if let Ok(mut g) = self.shared.lock() {
                    g.rel_rect = Some(rel);
                }
                if let Some(ref cb) = self.on_layout {
                    cb(rel);
                }
            }
            self.sync_and_paint();
        }
    }

    unsafe extern "system" fn wndproc(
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

        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<UiRuntime>;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let cell = unsafe { &*ptr };

        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if let Ok(rt) = cell.try_borrow()
                    && rt.buf_w > 0
                    && rt.buf_h > 0
                    && rt.bgra_buf.len() >= (rt.buf_w as usize * rt.buf_h as usize * 4)
                {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: rt.buf_w,
                            biHeight: -rt.buf_h, // top-down
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        let _ = StretchDIBits(
                            hdc,
                            0,
                            0,
                            rt.buf_w,
                            rt.buf_h,
                            0,
                            0,
                            rt.buf_w,
                            rt.buf_h,
                            Some(rt.bgra_buf.as_ptr() as *const c_void),
                            &bmi,
                            DIB_RGB_COLORS,
                            windows::Win32::Graphics::Gdi::SRCCOPY,
                        );
                    }
                }
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let edit_mode = cell
                    .try_borrow()
                    .ok()
                    .and_then(|rt| rt.shared.lock().ok().map(|g| g.edit_mode))
                    .unwrap_or(false);
                if !edit_mode {
                    return LRESULT(HTCLIENT as isize);
                }
                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut wr = RECT::default();
                let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
                let border = 10;
                let on_l = sx - wr.left < border;
                let on_r = wr.right - sx < border;
                let on_t = sy - wr.top < border;
                let on_b = wr.bottom - sy < border;
                let hit = match (on_l, on_r, on_t, on_b) {
                    (true, _, true, _) => HTTOPLEFT,
                    (_, true, true, _) => HTTOPRIGHT,
                    (true, _, _, true) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, _, _, _) => HTLEFT,
                    (_, true, _, _) => HTRIGHT,
                    (_, _, true, _) => HTTOP,
                    (_, _, _, true) => HTBOTTOM,
                    _ => HTCAPTION,
                };
                LRESULT(hit as isize)
            }
            WM_SIZING => {
                let r = unsafe { &mut *(lparam.0 as *mut RECT) };
                let edge = wparam.0 as u32;
                let w = (r.right - r.left).clamp(VIDEO_OVERLAY_MIN_W, VIDEO_OVERLAY_MAX_W);
                let h = video_overlay_height_for_width(w);
                match edge {
                    WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT => {
                        r.left = r.right - w;
                    }
                    _ => {
                        r.right = r.left + w;
                    }
                }
                match edge {
                    WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => {
                        r.top = r.bottom - h;
                    }
                    WMSZ_BOTTOM | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT | WMSZ_LEFT | WMSZ_RIGHT => {
                        r.bottom = r.top + h;
                    }
                    _ => {
                        r.bottom = r.top + h;
                    }
                }
                LRESULT(1)
            }
            WM_SIZE | WM_MOVE => {
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    let mut wr = RECT::default();
                    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                        let new_w = (wr.right - wr.left).clamp(VIDEO_OVERLAY_MIN_W, VIDEO_OVERLAY_MAX_W);
                        let new_h = (wr.bottom - wr.top).max(VIDEO_OVERLAY_BAR_H + 60);
                        let new_rect = RectI32 {
                            x: wr.left - rt.screen_offset.0,
                            y: wr.top - rt.screen_offset.1,
                            width: new_w,
                            height: new_h,
                        };
                        if rt.rect != new_rect {
                            rt.rect = new_rect;
                            rt.last_render_sig = None;
                            rt.sync_and_paint();
                        }
                    }
                }
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    rt.persist_edit_layout();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let lx = (lparam.0 & 0xFFFF) as i16 as i32;
                let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    rt.handle_lbutton_down(lx, ly);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let lx = (lparam.0 & 0xFFFF) as i16 as i32;
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    rt.handle_mouse_move(lx);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    rt.finish_scrub_drag();
                }
                LRESULT(0)
            }
            WM_APP_VO_SYNC | WM_TIMER => {
                // Release the borrow before destroying: WM_DESTROY runs inside the call and needs it to clean up.
                let stopped = cell.try_borrow().is_ok_and(|rt| !rt.running.load(Ordering::Acquire));
                if stopped {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    if msg == WM_TIMER && wparam.0 == TIMER_VO_WDA {
                        if rt.applied_wda == WDA_EXCLUDEFROMCAPTURE.0 {
                            let _ = gh_win32::game_settings::refresh_exclude_from_capture(
                                hwnd.0 as isize,
                                true,
                            );
                        }
                    } else if msg == WM_TIMER && wparam.0 == TIMER_VO_ALT {
                        // Adaptive poll: only repaint when Alt-hovering, dragging, fading, or dirty.
                        let alt_down = if let Some(desk) = virtual_desktop::active() {
                            desk.is_key_down(i32::from(VK_MENU.0))
                        } else {
                            unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 }
                        };
                        let need_fast = rt.dragging_scrub
                            || rt.interactive
                            || alt_down
                            || rt.fast_timer_active
                            || rt
                                .shared
                                .lock()
                                .map(|g| g.combat_faded || g.dirty)
                                .unwrap_or(false);
                        if need_fast {
                            rt.sync_and_paint();
                        }
                    } else {
                        rt.sync_and_paint();
                    }
                }
                LRESULT(0)
            }
            WM_APP_VO_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Ok(mut rt) = cell.try_borrow_mut() {
                    rt.unregister_thumb();
                    if rt.shown {
                        rt.shown = false;
                        if let Some(desk) = virtual_desktop::active() {
                            desk.on_hide(hwnd.0 as isize);
                        }
                    }
                }
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_VO_TICK);
                    let _ = KillTimer(Some(hwnd), TIMER_VO_ALT);
                    let _ = KillTimer(Some(hwnd), TIMER_VO_WDA);
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn run_overlay_thread(
        shared: Arc<Mutex<SharedState>>,
        running: Arc<AtomicBool>,
        dwm_attached: Arc<AtomicBool>,
        hwnd_raw: Arc<AtomicIsize>,
        configured_offset: (i32, i32),
        on_command: Option<VideoOverlayCommandCallback>,
        on_layout: Option<VideoOverlayLayoutCallback>,
    ) {
        let offscreen = if virtual_desktop::active().is_some() {
            OFFSCREEN_TEST_OFFSET
        } else {
            resolve_screen_offset(configured_offset, is_hud_offscreen_env())
        };
        let init_rect = {
            let g = shared.lock().unwrap_or_else(|e| e.into_inner());
            resolve_video_overlay_rect(g.rel_rect, g.game_rect)
        };

        let rt = Box::new(RefCell::new(UiRuntime {
            hwnd: HWND::default(),
            shared: Arc::clone(&shared),
            running: Arc::clone(&running),
            dwm_attached: Arc::clone(&dwm_attached),
            on_command,
            on_layout,
            fonts: HudFonts::new(),
            screen_offset: offscreen,
            rect: init_rect,
            shown: false,
            interactive: false,
            effective_alpha: 255.0,
            applied_alpha: 255,
            applied_wda: u32::MAX,
            src_hwnd: None,
            attached_token: None,
            thumb: 0,
            last_dwm_rects: None,
            source_minimized: false,
            hover_hit: VideoBarHit::None,
            dragging_scrub: false,
            scrub_preview_s: None,
            last_scrub_push: Instant::now(),
            last_tick: Instant::now(),
            last_src_scan: Instant::now() - Duration::from_secs(1),
            fast_timer_active: false,
            last_render_sig: None,
            pixmap_buf: None,
            bgra_buf: Vec::new(),
            buf_w: 0,
            buf_h: 0,
        }));

        let hinst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let cls: Vec<u16> = "GH_VideoFollowOverlay60\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let ptr = Box::into_raw(rt);
        let hwnd = match unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(EX_CLICK_THROUGH),
                PCWSTR(cls.as_ptr()),
                PCWSTR(cls.as_ptr()),
                WS_POPUP,
                init_rect.x + offscreen.0,
                init_rect.y + offscreen.1,
                init_rect.width,
                init_rect.height,
                None,
                None,
                Some(hinst.into()),
                Some(ptr as *const c_void),
            )
        } {
            Ok(h) => h,
            Err(_) => {
                unsafe {
                    drop(Box::from_raw(ptr));
                }
                running.store(false, Ordering::Release);
                return;
            }
        };

        // Native Windows 11 rounded corners clip both WM_PAINT bar and DwmRegisterThumbnail.
        let corner = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const c_void,
                size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetTimer(Some(hwnd), TIMER_VO_TICK, 250, None);
            let _ = SetTimer(Some(hwnd), TIMER_VO_ALT, ALT_POLL_IDLE_MS, None);
            let _ = SetTimer(Some(hwnd), TIMER_VO_WDA, 2000, None);
        }

        {
            let cell = unsafe { &*ptr };
            if let Ok(mut guard) = cell.try_borrow_mut() {
                guard.hwnd = hwnd;
                guard.applied_wda = WDA_EXCLUDEFROMCAPTURE.0;
            }
        }
        hwnd_raw.store(hwnd.0 as isize, Ordering::Release);

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        hwnd_raw.store(0, Ordering::Release);
        running.store(false, Ordering::Release);
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radar_map::radar_overlaps_cv_zones;

    #[test]
    fn default_rect_is_16_by_9_plus_bar_and_avoids_cv_zones() {
        let game = RectI32 {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let r = compute_default_video_overlay_rect(game);
        assert!(r.width >= VIDEO_OVERLAY_MIN_W && r.width <= 560);
        assert_eq!(r.height, video_overlay_height_for_width(r.width));
        assert!(
            !radar_overlaps_cv_zones(r, game),
            "default top-right floating video must never overlap top-left minimap CV zones"
        );
    }

    #[test]
    fn compute_dwm_source_crop_strips_popup_chrome_across_dpi() {
        // Popup client 1280x780 @ 1.25x DPI: viewport 1024x576 CSS (= 1280x720 physical) -> 60px top chrome.
        let t = FollowPlayVideoTelemetry {
            video_rect_css: Some([0.0, 56.0, 1024.0, 520.0]),
            viewport_css: Some([1024.0, 576.0]),
            dpr: 1.25,
            ..Default::default()
        };
        let [l, top, r, b] = compute_dwm_source_crop(1280, 780, &t);
        assert_eq!(l, 0);
        assert_eq!(top, 60 + 70); // 60px browser chrome + 56 * 1.25 YouTube header
        assert_eq!(r, 1280);
        assert_eq!(b, 780);

        // Scrolled/clipped video (top = -20 CSS, bottom overflows ih) clamps cleanly inside viewport.
        let t_scrolled = FollowPlayVideoTelemetry {
            video_rect_css: Some([0.0, -20.0, 1024.0, 620.0]),
            viewport_css: Some([1024.0, 576.0]),
            dpr: 1.25,
            ..Default::default()
        };
        let [sl, st, sr, sb] = compute_dwm_source_crop(1280, 780, &t_scrolled);
        assert_eq!(sl, 0);
        assert_eq!(st, 60); // Clamped to top of viewport, never spills into browser title bar!
        assert_eq!(sr, 1280);
        assert_eq!(sb, 780);
    }

    #[test]
    fn scrub_bar_layout_hit_testing_and_time_mapping() {
        let layout = VideoBarLayout::compute(512, video_overlay_height_for_width(512), true);
        assert_eq!(
            layout.hit_test(
                layout.play_pause_rect.x + 4,
                layout.play_pause_rect.y + 4,
                false
            ),
            VideoBarHit::PlayPause
        );
        assert_eq!(
            layout.hit_test(layout.back5_rect.x + 4, layout.back5_rect.y + 4, false),
            VideoBarHit::Back5
        );
        assert_eq!(
            layout.hit_test(layout.fwd5_rect.x + 4, layout.fwd5_rect.y + 4, false),
            VideoBarHit::Fwd5
        );
        assert_eq!(
            layout.hit_test(layout.mute_rect.x + 4, layout.mute_rect.y + 4, false),
            VideoBarHit::Mute
        );
        assert_eq!(
            layout.hit_test(layout.rate_rect.x + 4, layout.rate_rect.y + 4, false),
            VideoBarHit::Rate
        );
        assert_eq!(
            layout.hit_test(layout.close_rect.x + 4, layout.close_rect.y + 4, false),
            VideoBarHit::Close
        );
        assert_eq!(
            layout.hit_test(layout.status_rect.x + 4, layout.status_rect.y + 4, true),
            VideoBarHit::RestoreSource
        );
        let mid_x = layout.scrub_rect.x + layout.scrub_rect.width / 2;
        let t_mid = layout.scrub_time_for_x(mid_x, 1200.0);
        assert!((t_mid - 600.0).abs() < 15.0, "expected ~600s, got {t_mid}");
        assert_eq!(format_video_time(65.0), "01:05");
        assert_eq!(format_video_time(3661.0), "1:01:01");
        assert_eq!(next_playback_speed(1.0), 1.25);
        assert_eq!(next_playback_speed(2.0), 0.75);
    }

    #[test]
    fn render_video_overlay_frame_produces_non_empty_bar_and_scrub_knob() {
        let mut fonts = HudFonts::new();
        let w = 512;
        let h = video_overlay_height_for_width(w);
        let inp = VideoOverlayRenderInput {
            width: w,
            height: h,
            telemetry: FollowPlayVideoTelemetry {
                current_time_s: 252.0,
                duration_s: 1800.0,
                paused: false,
                muted: false,
                playback_rate: 1.25,
                video_res: Some([1920, 1080]),
                ..Default::default()
            },
            telemetry_age_s: 0.0,
            follow_state: VideoFollowHudState {
                active: true,
                paused: false,
                cooldown_s: 0,
                distance_m: Some(18.0),
                is_underground: true,
                tp_hint: String::new(),
            },
            dwm_attached: true,
            source_minimized: false,
            edit_mode: false,
            alt_interactive: true,
            hover_hit: VideoBarHit::ScrubTrack,
            scrub_preview_s: Some(900.0),
        };
        let pm = render_video_overlay_frame(&mut fonts, &inp).expect("render overlay");
        assert_eq!(pm.width(), w as u32);
        assert_eq!(pm.height(), h as u32);
        // Bottom bar must contain Celestial Gold scrub fill pixels (#F5D688).
        let has_gold = pm
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 230 && px[1] > 195 && px[2] < 160 && px[3] == 255);
        assert!(has_gold, "expected Celestial Gold scrub bar fill pixels");
    }

    #[test]
    fn render_signature_dedups_steady_frames_and_reuses_pixmap_buffer() {
        let mut fonts = HudFonts::new();
        let w = 480;
        let h = video_overlay_height_for_width(w);
        let mut inp = VideoOverlayRenderInput {
            width: w,
            height: h,
            telemetry: FollowPlayVideoTelemetry {
                current_time_s: 120.1,
                duration_s: 1800.0,
                paused: false,
                muted: false,
                playback_rate: 1.0,
                video_res: Some([1920, 1080]),
                ..Default::default()
            },
            telemetry_age_s: 0.0,
            follow_state: VideoFollowHudState::default(),
            dwm_attached: true,
            source_minimized: false,
            edit_mode: false,
            alt_interactive: false,
            hover_hit: VideoBarHit::None,
            scrub_preview_s: None,
        };
        let sig_a = video_overlay_render_signature(&inp);
        // Sub-second tick within the same second produces identical signature (skips repaint).
        inp.telemetry_age_s = 0.35;
        assert_eq!(video_overlay_render_signature(&inp), sig_a);
        // Crossing into the next displayed second invalidates the signature.
        inp.telemetry_age_s = 1.05;
        assert_ne!(video_overlay_render_signature(&inp), sig_a);
        // Interactive scrubbing uses 1/60s resolution for butter-smooth 60 FPS knob motion.
        inp.scrub_preview_s = Some(300.00);
        let sig_s1 = video_overlay_render_signature(&inp);
        inp.scrub_preview_s = Some(300.05);
        assert_ne!(video_overlay_render_signature(&inp), sig_s1);

        // Reusable Pixmap buffer avoids per-frame heap allocation at steady dimensions.
        let mut slot = None;
        let ptr1 = render_video_overlay_into(&mut fonts, &inp, &mut slot)
            .expect("first render")
            .data()
            .as_ptr();
        inp.scrub_preview_s = Some(450.0);
        let ptr2 = render_video_overlay_into(&mut fonts, &inp, &mut slot)
            .expect("second render")
            .data()
            .as_ptr();
        assert_eq!(ptr1, ptr2, "steady-dimension renders must reuse the exact Pixmap buffer");
    }
}
