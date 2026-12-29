//! Teyvat Craft v4 palette, embedded assets, and crisp `tiny-skia` vector primitives
//! shared by the pure-Rust Native World Map window (zero GPU, zero WebView2).

use image::imageops::FilterType;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapMut, PremultipliedColorU8,
    Rect, Stroke, Transform,
};

// Exact DESIGN.md ("Teyvat Craft v4 — Dark Nebula & Antique Gold") palette.
pub const OBS_GROUND: [u8; 4] = [0x1A, 0x1E, 0x28, 0xFF];
pub const OBS_SURFACE: [u8; 4] = [0x22, 0x28, 0x36, 0xE3]; // rgba(34, 40, 54, 0.89)
pub const OBS_SURFACE_SOLID: [u8; 4] = [0x22, 0x28, 0x36, 0xFF];
pub const OBS_SURFACE_HEAD: [u8; 4] = [0x1D, 0x22, 0x2E, 0xEB]; // rgba(29, 34, 46, 0.92)
pub const OBS_SURFACE_INSET: [u8; 4] = [0x15, 0x19, 0x23, 0xFF];
pub const OBS_SURFACE_RAISED: [u8; 4] = [0x2B, 0x32, 0x44, 0xFF];
pub const OBS_SURFACE_HOVER: [u8; 4] = [0x33, 0x3B, 0x50, 0xFF];
pub const HAIRLINE_GOLD: [u8; 4] = [0xD3, 0xBC, 0x8E, 0x38]; // 0.22
pub const HAIRLINE_GOLD_STRONG: [u8; 4] = [0xD3, 0xBC, 0x8E, 0x70]; // 0.44
pub const TAB_ACTIVE_WASH: [u8; 4] = [0xD3, 0xBC, 0x8E, 0x29]; // 0.16
pub const PARCHMENT_INK: [u8; 4] = [0xF2, 0xEC, 0xE0, 0xFF];
pub const PARCHMENT_SECONDARY: [u8; 4] = [0xC2, 0xBA, 0xAB, 0xFF];
pub const MUTED_INK: [u8; 4] = [0xB0, 0xA8, 0x9A, 0xFF];
pub const ANTIQUE_GOLD: [u8; 4] = [0xD3, 0xBC, 0x8E, 0xFF];
pub const BRIGHT_GOLD: [u8; 4] = [0xE4, 0xCF, 0x9F, 0xFF];
pub const GOLD_DEEP: [u8; 4] = [0xB5, 0x99, 0x63, 0xFF];
pub const DARK_INK: [u8; 4] = [0x1A, 0x1E, 0x28, 0xFF];
pub const TELEMETRY_CYAN: [u8; 4] = [0x7E, 0xE8, 0xFF, 0xFF];
pub const EMERALD_ACTIVE: [u8; 4] = [0x52, 0xC4, 0xA0, 0xFF];
pub const AMBER_STANDBY: [u8; 4] = [0xE0, 0xAB, 0x58, 0xFF];
pub const CRIMSON_OFFLINE: [u8; 4] = [0xEE, 0x82, 0x7D, 0xFF];

const BACKDROP_WEBP: &[u8] =
    include_bytes!("../../../../extension/icons/backdrop_nebula_dark.webp");
const EMBLEM_PNG: &[u8] = include_bytes!("../../../../extension/icons/icon128.png");

/// Cached scaled bitmaps owned solely while the Native World Map window is open.
pub struct ThemeAssets {
    backdrop_raw: Option<image::RgbaImage>,
    emblem_raw: Option<image::RgbaImage>,
    backdrop_scaled: Option<((u32, u32), Pixmap)>,
    emblem_scaled: Option<(u32, Pixmap)>,
}

impl Default for ThemeAssets {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeAssets {
    pub fn new() -> Self {
        let emblem_raw = image::load_from_memory(EMBLEM_PNG)
            .ok()
            .map(|img| img.to_rgba8());
        Self {
            backdrop_raw: None,
            emblem_raw,
            backdrop_scaled: None,
            emblem_scaled: None,
        }
    }

    pub fn backdrop_for_size(&mut self, w: u32, h: u32) -> Option<&Pixmap> {
        let key = (w.max(1), h.max(1));
        let needs_rebuild = self
            .backdrop_scaled
            .as_ref()
            .is_none_or(|(sz, _)| *sz != key);
        if needs_rebuild {
            if self.backdrop_raw.is_none() {
                self.backdrop_raw = image::load_from_memory(BACKDROP_WEBP)
                    .ok()
                    .map(|img| img.to_rgba8());
            }
            let raw = self.backdrop_raw.as_ref()?;
            // Cover-fit nebula backdrop cleanly without distortion.
            let rw = raw.width().max(1) as f32;
            let rh = raw.height().max(1) as f32;
            let scale = (key.0 as f32 / rw).max(key.1 as f32 / rh);
            let sw = (rw * scale).ceil().max(key.0 as f32) as u32;
            let sh = (rh * scale).ceil().max(key.1 as f32) as u32;
            let resized = image::imageops::resize(raw, sw, sh, FilterType::Triangle);
            let ox = (sw.saturating_sub(key.0)) / 2;
            let oy = (sh.saturating_sub(key.1)) / 2;
            let mut pix = Pixmap::new(key.0, key.1)?;
            let out = pix.pixels_mut();
            for y in 0..key.1 {
                for x in 0..key.0 {
                    let p = resized.get_pixel(x + ox, y + oy).0;
                    // Apply DESIGN.md 0.92 opacity blended over OBS_GROUND.
                    let a = (f32::from(p[3]) / 255.0) * 0.92;
                    let r = (f32::from(p[0]) * a + f32::from(OBS_GROUND[0]) * (1.0 - a)) as u8;
                    let g = (f32::from(p[1]) * a + f32::from(OBS_GROUND[1]) * (1.0 - a)) as u8;
                    let b = (f32::from(p[2]) * a + f32::from(OBS_GROUND[2]) * (1.0 - a)) as u8;
                    out[(y * key.0 + x) as usize] = PremultipliedColorU8::from_rgba(r, g, b, 255)?;
                }
            }
            self.backdrop_scaled = Some((key, pix));
        }
        self.backdrop_scaled.as_ref().map(|(_, p)| p)
    }

    pub fn emblem_for_size(&mut self, size_px: u32) -> Option<&Pixmap> {
        let s = size_px.max(8);
        let needs_rebuild = self.emblem_scaled.as_ref().is_none_or(|(sz, _)| *sz != s);
        if needs_rebuild {
            let raw = self.emblem_raw.as_ref()?;
            let resized = image::imageops::resize(raw, s, s, FilterType::Lanczos3);
            let pix = rgba_image_to_pixmap(&resized)?;
            self.emblem_scaled = Some((s, pix));
        }
        self.emblem_scaled.as_ref().map(|(_, p)| p)
    }

    pub fn approx_bytes(&self) -> usize {
        let b0 = self.backdrop_raw.as_ref().map_or(0, |i| i.as_raw().len());
        let b1 = self.emblem_raw.as_ref().map_or(0, |i| i.as_raw().len());
        let b2 = self
            .backdrop_scaled
            .as_ref()
            .map_or(0, |(_, p)| p.data().len());
        let b3 = self
            .emblem_scaled
            .as_ref()
            .map_or(0, |(_, p)| p.data().len());
        b0 + b1 + b2 + b3
    }
}

fn rgba_image_to_pixmap(img: &image::RgbaImage) -> Option<Pixmap> {
    let mut pix = Pixmap::new(img.width(), img.height())?;
    for (dst, src) in pix.pixels_mut().iter_mut().zip(img.pixels()) {
        let [r, g, b, a] = src.0;
        let af = f32::from(a) / 255.0;
        *dst = PremultipliedColorU8::from_rgba(
            (f32::from(r) * af).round() as u8,
            (f32::from(g) * af).round() as u8,
            (f32::from(b) * af).round() as u8,
            a,
        )?;
    }
    Some(pix)
}

/// Converts tiny-skia premultiplied RGBA8 into Windows premultiplied BGRA8.
pub fn rgba_to_bgra_premul(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = rgba.to_vec();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    bgra
}

#[inline]
pub fn solid_paint(rgba: [u8; 4]) -> Paint<'static> {
    let mut p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    p.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    p
}

pub fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rr = r.max(0.0).min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    if rr <= 0.1 {
        let rect = Rect::from_xywh(x, y, w, h)?;
        pb.push_rect(rect);
        return pb.finish();
    }
    const K: f32 = 0.552_284_8;
    let c = rr * K;
    pb.move_to(x + rr, y);
    pb.line_to(x + w - rr, y);
    pb.cubic_to(x + w - rr + c, y, x + w, y + rr - c, x + w, y + rr);
    pb.line_to(x + w, y + h - rr);
    pb.cubic_to(
        x + w,
        y + h - rr + c,
        x + w - rr + c,
        y + h,
        x + w - rr,
        y + h,
    );
    pb.line_to(x + rr, y + h);
    pb.cubic_to(x + rr - c, y + h, x, y + h - rr + c, x, y + h - rr);
    pb.line_to(x, y + rr);
    pb.cubic_to(x, y + rr - c, x + rr - c, y, x + rr, y);
    pb.close();
    pb.finish()
}

pub fn fill_rounded_rect(pm: &mut PixmapMut<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, rgba: [u8; 4]) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        pm.fill_path(&path, &solid_paint(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_rounded_rect(
    pm: &mut PixmapMut<'_>,
    rect: [f32; 4],
    r: f32,
    stroke_w: f32,
    rgba: [u8; 4],
) {
    let [x, y, w, h] = rect;
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let stroke = Stroke {
            width: stroke_w.max(0.5),
            line_join: LineJoin::Round,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pm.stroke_path(&path, &solid_paint(rgba), &stroke, Transform::identity(), None);
    }
}

pub fn draw_line(pm: &mut PixmapMut<'_>, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, rgba: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: width.max(0.5),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pm.stroke_path(&path, &solid_paint(rgba), &stroke, Transform::identity(), None);
    }
}

pub fn draw_circle(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, r: f32, fill: [u8; 4]) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r.max(0.5)) {
        pm.fill_path(&path, &solid_paint(fill), FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_circle(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, r: f32, width: f32, color: [u8; 4]) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r.max(0.5)) {
        let stroke = Stroke {
            width: width.max(0.5),
            ..Default::default()
        };
        pm.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
    }
}

/// Teyvat Craft v4 translucent obsidian sheet with 3px + 4px double hairline bevel.
pub fn draw_double_bevel_sheet(pm: &mut PixmapMut<'_>, x: f32, y: f32, w: f32, h: f32, dpi: f32) {
    fill_rounded_rect(pm, x, y, w, h, 10.0 * dpi, OBS_SURFACE);
    stroke_rounded_rect(pm, [x, y, w, h], 10.0 * dpi, 1.0 * dpi, HAIRLINE_GOLD_STRONG);
    stroke_rounded_rect(
        pm,
        [x + 3.0 * dpi, y + 3.0 * dpi, (w - 6.0 * dpi).max(1.0), (h - 6.0 * dpi).max(1.0)],
        7.5 * dpi,
        0.75 * dpi,
        [0xD3, 0xBC, 0x8E, 0x26],
    );
}

/// Fast direct pixel-span alpha blend for thin hairline borders & corner brackets (~0.03 ms
/// at 2560x1440 vs ~2.5 ms stroking a full-screen rounded vector path).
fn blend_span_rect(pm: &mut PixmapMut<'_>, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;
    let cx0 = x0.max(0);
    let cy0 = y0.max(0);
    let cx1 = x1.min(pw);
    let cy1 = y1.min(ph);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let a = u32::from(rgba[3]);
    let inv = 255 - a;
    let sr = (u32::from(rgba[0]) * a + 128) >> 8;
    let sg = (u32::from(rgba[1]) * a + 128) >> 8;
    let sb = (u32::from(rgba[2]) * a + 128) >> 8;
    let stride = pm.width() as usize * 4;
    let data = pm.data_mut();
    for y in cy0..cy1 {
        let row = &mut data[y as usize * stride + cx0 as usize * 4..y as usize * stride + cx1 as usize * 4];
        for px in row.as_chunks_mut::<4>().0 {
            px[0] = (sr + ((u32::from(px[0]) * inv + 128) >> 8)).min(255) as u8;
            px[1] = (sg + ((u32::from(px[1]) * inv + 128) >> 8)).min(255) as u8;
            px[2] = (sb + ((u32::from(px[2]) * inv + 128) >> 8)).min(255) as u8;
            px[3] = (a + ((u32::from(px[3]) * inv + 128) >> 8)).min(255) as u8;
        }
    }
}

/// Outer antique-gold filigree border + 4 symmetrical L-shaped corner brackets.
pub fn draw_filigree_frame(pm: &mut PixmapMut<'_>, w: f32, h: f32, dpi: f32) {
    let wi = w.round() as i32;
    let hi = h.round() as i32;
    let inset = (3.0 * dpi).round().max(2.0) as i32;
    let bw = dpi.round().max(1.0) as i32;
    let frame_col = [0xD3, 0xBC, 0x8E, 0x42];
    // Top, bottom, left, right hairline border
    blend_span_rect(pm, inset, inset, wi - inset, inset + bw, frame_col);
    blend_span_rect(pm, inset, hi - inset - bw, wi - inset, hi - inset, frame_col);
    blend_span_rect(pm, inset, inset + bw, inset + bw, hi - inset - bw, frame_col);
    blend_span_rect(pm, wi - inset - bw, inset + bw, wi - inset, hi - inset - bw, frame_col);

    // 4 symmetrical L-shaped corner brackets
    let len = (14.0 * dpi).round().max(8.0) as i32;
    let c_in = (5.5 * dpi).round().max(4.0) as i32;
    let sw = (1.5 * dpi).round().max(1.0) as i32;
    let col = [0xE4, 0xCF, 0x9F, 0xB8];
    // Top-left
    blend_span_rect(pm, c_in, c_in, c_in + len, c_in + sw, col);
    blend_span_rect(pm, c_in, c_in + sw, c_in + sw, c_in + len, col);
    // Top-right
    blend_span_rect(pm, wi - c_in - len, c_in, wi - c_in, c_in + sw, col);
    blend_span_rect(pm, wi - c_in - sw, c_in + sw, wi - c_in, c_in + len, col);
    // Bottom-left
    blend_span_rect(pm, c_in, hi - c_in - sw, c_in + len, hi - c_in, col);
    blend_span_rect(pm, c_in, hi - c_in - len, c_in + sw, hi - c_in - sw, col);
    // Bottom-right
    blend_span_rect(pm, wi - c_in - len, hi - c_in - sw, wi - c_in, hi - c_in, col);
    blend_span_rect(pm, wi - c_in - sw, hi - c_in - len, wi - c_in, hi - c_in - sw, col);
}

/// Subtle 0.06-opacity Constellation Rosette watermark centered behind panels.
pub fn draw_rosette_watermark(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, radius: f32, dpi: f32) {
    let col = [0xD3, 0xBC, 0x8E, 0x12]; // ~0.07 subtle glint
    stroke_circle(pm, cx, cy, radius, 1.0 * dpi, col);
    stroke_circle(pm, cx, cy, radius * 0.62, 0.9 * dpi, col);
    let mut pb = PathBuilder::new();
    for i in 0..16 {
        let ang = (i as f32) * std::f32::consts::PI / 8.0;
        let r = if i % 2 == 0 { radius } else { radius * 0.34 };
        let px = cx + ang.cos() * r;
        let py = cy + ang.sin() * r;
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: 1.0 * dpi,
            ..Default::default()
        };
        pm.stroke_path(&path, &solid_paint(col), &stroke, Transform::identity(), None);
    }
}

/// Small 4-point star status icon (emerald/amber/crimson/gold).
pub fn draw_four_point_star(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, r: f32, color: [u8; 4]) {
    let inner = r * 0.34;
    let mut pb = PathBuilder::new();
    let pts = [
        (cx, cy - r),
        (cx + inner, cy - inner),
        (cx + r, cy),
        (cx + inner, cy + inner),
        (cx, cy + r),
        (cx - inner, cy + inner),
        (cx - r, cy),
        (cx - inner, cy - inner),
    ];
    for (i, (px, py)) in pts.iter().enumerate() {
        if i == 0 {
            pb.move_to(*px, *py);
        } else {
            pb.line_to(*px, *py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pm.fill_path(&path, &solid_paint(color), FillRule::Winding, Transform::identity(), None);
    }
}

/// Concentric medallion toggle switch matching DESIGN.md (`38x20` compact default).
pub fn draw_concentric_switch(
    pm: &mut PixmapMut<'_>,
    rect: [f32; 4],
    on: bool,
    hovered: bool,
    dpi: f32,
) {
    let [x, y, w, h] = rect;
    let track = if on {
        if hovered { BRIGHT_GOLD } else { ANTIQUE_GOLD }
    } else if hovered {
        OBS_SURFACE_HOVER
    } else {
        OBS_SURFACE_INSET
    };
    let border = if on { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG };
    fill_rounded_rect(pm, x, y, w, h, h * 0.5, track);
    stroke_rounded_rect(pm, [x, y, w, h], h * 0.5, 1.0 * dpi, border);
    let knob_r = (h - 5.0 * dpi).max(4.0 * dpi) * 0.5;
    let cx = if on {
        x + w - 2.5 * dpi - knob_r
    } else {
        x + 2.5 * dpi + knob_r
    };
    let cy = y + h * 0.5;
    let knob_fill = if on { DARK_INK } else { PARCHMENT_SECONDARY };
    draw_circle(pm, cx, cy, knob_r, knob_fill);
    draw_circle(pm, cx, cy, knob_r * 0.44, if on { BRIGHT_GOLD } else { OBS_SURFACE_SOLID });
}

/// Rounded category checkbox with gold checkmark.
pub fn draw_checkbox(
    pm: &mut PixmapMut<'_>,
    x: f32,
    y: f32,
    size: f32,
    checked: bool,
    hovered: bool,
    dpi: f32,
) {
    let fill = if checked {
        ANTIQUE_GOLD
    } else if hovered {
        OBS_SURFACE_HOVER
    } else {
        OBS_SURFACE_INSET
    };
    let border = if checked {
        BRIGHT_GOLD
    } else if hovered {
        HAIRLINE_GOLD_STRONG
    } else {
        HAIRLINE_GOLD
    };
    fill_rounded_rect(pm, x, y, size, size, 4.0 * dpi, fill);
    stroke_rounded_rect(pm, [x, y, size, size], 4.0 * dpi, 1.0 * dpi, border);
    if checked {
        let mut pb = PathBuilder::new();
        pb.move_to(x + size * 0.24, y + size * 0.53);
        pb.line_to(x + size * 0.44, y + size * 0.72);
        pb.line_to(x + size * 0.77, y + size * 0.30);
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 2.0 * dpi,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            pm.stroke_path(&path, &solid_paint(DARK_INK), &stroke, Transform::identity(), None);
        }
    }
}

/// Volume slider with concentric gold medallion thumb.
pub fn draw_slider(
    pm: &mut PixmapMut<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pct: f32,
    dpi: f32,
) {
    let p = pct.clamp(0.0, 1.0);
    let track_h = 5.0 * dpi;
    let ty = y + (h - track_h) * 0.5;
    fill_rounded_rect(pm, x, ty, w, track_h, track_h * 0.5, OBS_SURFACE_INSET);
    stroke_rounded_rect(pm, [x, ty, w, track_h], track_h * 0.5, 0.75 * dpi, HAIRLINE_GOLD);
    let fill_w = (w * p).max(0.0);
    if fill_w > 1.0 {
        fill_rounded_rect(pm, x, ty, fill_w, track_h, track_h * 0.5, ANTIQUE_GOLD);
    }
    let tx = x + fill_w;
    let cy = y + h * 0.5;
    draw_circle(pm, tx, cy, 7.5 * dpi, OBS_SURFACE_SOLID);
    stroke_circle(pm, tx, cy, 7.5 * dpi, 1.75 * dpi, BRIGHT_GOLD);
    draw_circle(pm, tx, cy, 3.0 * dpi, ANTIQUE_GOLD);
}

/// Gold-accented vertical scrollbar thumb.
pub fn draw_scrollbar(
    pm: &mut PixmapMut<'_>,
    track: [f32; 4],
    scroll_y: f32,
    max_scroll: f32,
    content_visible: f32,
    dpi: f32,
) {
    let [track_x, track_y, track_w, track_h] = track;
    if max_scroll <= 1.0 || track_h <= 20.0 {
        return;
    }
    fill_rounded_rect(pm, track_x, track_y, track_w, track_h, track_w * 0.5, [0x15, 0x19, 0x23, 0x80]);
    let total = content_visible + max_scroll;
    let thumb_h = ((content_visible / total) * track_h).clamp(24.0 * dpi, track_h);
    let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let thumb_y = track_y + (track_h - thumb_h) * ratio;
    fill_rounded_rect(pm, track_x, thumb_y, track_w, thumb_h, track_w * 0.5, [0xD3, 0xBC, 0x8E, 0xAA]);
}

/// Minimal vector gear icon (`⚙`) drawn cleanly in `tiny-skia` (avoids OS emoji font fallback).
pub fn draw_gear_icon(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, r: f32, color: [u8; 4], dpi: f32) {
    let teeth = 8;
    let mut pb = PathBuilder::new();
    for i in 0..(teeth * 2) {
        let ang = (i as f32) * std::f32::consts::PI / teeth as f32;
        let rr = if i % 2 == 0 { r } else { r * 0.72 };
        let px = cx + ang.cos() * rr;
        let py = cy + ang.sin() * rr;
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: 1.3 * dpi,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pm.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
    }
    stroke_circle(pm, cx, cy, r * 0.34, 1.3 * dpi, color);
}

/// Minimal vector reticle / center-on-player icon (`◎`).
pub fn draw_recenter_icon(pm: &mut PixmapMut<'_>, cx: f32, cy: f32, r: f32, color: [u8; 4], dpi: f32) {
    stroke_circle(pm, cx, cy, r * 0.62, 1.4 * dpi, color);
    draw_circle(pm, cx, cy, r * 0.22, color);
    let sw = 1.3 * dpi;
    draw_line(pm, cx, cy - r, cx, cy - r * 0.72, sw, color);
    draw_line(pm, cx, cy + r * 0.72, cx, cy + r, sw, color);
    draw_line(pm, cx - r, cy, cx - r * 0.72, cy, sw, color);
    draw_line(pm, cx + r * 0.72, cy, cx + r, cy, sw, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emblem_uses_official_cat_mascot_logo() {
        assert_eq!(
            EMBLEM_PNG,
            include_bytes!("../../../../extension/icons/icon128.png")
        );
        let mut theme = ThemeAssets::new();
        let emblem = theme.emblem_for_size(26).expect("cat mascot emblem must decode");
        assert_eq!(emblem.width(), 26);
        assert_eq!(emblem.height(), 26);
    }
}
