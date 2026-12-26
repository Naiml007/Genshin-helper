//! Pure geometric zero-template Genshin Chat UI detector (`ADAPT_IDEA`, clean-room Rust).
//!
//! Detects whether the in-game Chat panel / input bar is open from a small bottom-left strip
//! using only color thresholds, 8-connected component geometry, and dark-panel backdrop contrast
//! (zero image templates, zero OCR, language-independent, aspect-ratio safe).

use crate::ops::color::{bgr_px_to_gray, frame_view_as_bgr_or_bgra};
use gh_core::frame::{FrameView, PixelFormat};
use gh_core::ui_layout::ui_scale_1440;
use ndarray::{Array3, ArrayView3, s};

/// Fraction of client width covered by the bottom chat detection strip.
const STRIP_WIDTH_FRAC: f64 = 0.62;
/// Minimum fraction of client height covered by the bottom chat detection strip.
const STRIP_MIN_HEIGHT_FRAC: f64 = 0.22;
/// Reference 1440p height covering Zone 1 (`[h - 340*s, h]`) without clipping.
const STRIP_REF_HEIGHT_1440: f64 = 340.0;

/// Reject uniformly bright strips (snowfields, white loading screens) above this ratio.
const MAX_BRIGHT_MASK_FRAC: f64 = 0.45;
/// Warm/cream Genshin UI button thresholds (BGR).
const BTN_MIN_R: u8 = 180;
const BTN_MIN_G: u8 = 165;
const BTN_MIN_B: u8 = 135;
const BTN_MAX_CHROMA_DIFF: u8 = 75;

/// Backdrop contrast thresholds around candidate buttons.
const BACKDROP_MAX_MEAN_LUMA: f64 = 145.0;
const BACKDROP_DARK_PIXEL_LUMA: u8 = 145;
const BACKDROP_MIN_DARK_FRAC: f64 = 0.50;
const BACKDROP_MIN_CONTRAST_DELTA: f64 = 45.0;
const BACKDROP_MIN_RING_SAMPLES: usize = 8;

/// Result of inspecting a frame or bottom-strip ROI for Genshin's Chat UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatUiDetection {
    pub open: bool,
    pub has_add_btn: bool,
    pub bottom_circle_count: usize,
    pub has_send_btn: bool,
}

/// Computes the small bottom-strip capture ROI `(x, y, w, h)` in client pixels covering all
/// three Chat UI structural zones across 16:9, 21:9, 16:10, and 4:3 viewports.
pub fn chat_ui_bottom_strip_roi(client_w: u32, client_h: u32) -> (u32, u32, u32, u32) {
    if client_w == 0 || client_h == 0 {
        return (0, 0, 0, 0);
    }
    let s = ui_scale_1440(client_w as usize, client_h as usize);
    let w = ((client_w as f64) * STRIP_WIDTH_FRAC)
        .ceil()
        .clamp(1.0, client_w as f64) as u32;
    let h = (STRIP_REF_HEIGHT_1440 * s)
        .ceil()
        .max((client_h as f64 * STRIP_MIN_HEIGHT_FRAC).ceil())
        .clamp(1.0, client_h as f64) as u32;
    let y = client_h.saturating_sub(h);
    (0, y, w, h)
}

#[inline]
fn is_cream_ui_pixel(b: u8, g: u8, r: u8) -> bool {
    if r < BTN_MIN_R || g < BTN_MIN_G || b < BTN_MIN_B {
        return false;
    }
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    max_c - min_c <= BTN_MAX_CHROMA_DIFF
}

#[inline]
fn read_bgr_pixel(
    strip_bgr: ArrayView3<'_, u8>,
    slice_opt: Option<&[u8]>,
    w: usize,
    c: usize,
    y: usize,
    x: usize,
) -> (u8, u8, u8) {
    if let Some(sl) = slice_opt {
        let off = (y * w + x) * c;
        (sl[off], sl[off + 1], sl[off + 2])
    } else {
        (strip_bgr[[y, x, 0]], strip_bgr[[y, x, 1]], strip_bgr[[y, x, 2]])
    }
}

/// Checks that a candidate bright button sits on a darker UI panel backdrop (rejecting bright
/// sky, clouds, or snow patches that happen to match button geometry).
#[allow(clippy::too_many_arguments)]
fn has_dark_backdrop_contrast(
    strip_bgr: ArrayView3<'_, u8>,
    slice_opt: Option<&[u8]>,
    mask: &[u8],
    sw: usize,
    sh: usize,
    c: usize,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
    pad: usize,
) -> bool {
    // 1. Compute mean luma of bright pixels belonging to the candidate button bbox.
    let mut btn_luma_sum = 0u64;
    let mut btn_count = 0u64;
    for y in min_y..=max_y {
        let row_off = y * sw;
        for x in min_x..=max_x {
            if mask[row_off + x] != 0 {
                let (b, g, r) = read_bgr_pixel(strip_bgr, slice_opt, sw, c, y, x);
                btn_luma_sum += bgr_px_to_gray(b, g, r) as u64;
                btn_count += 1;
            }
        }
    }
    if btn_count == 0 {
        return false;
    }
    let btn_mean_luma = btn_luma_sum as f64 / btn_count as f64;

    // 2. Sample perimeter ring immediately outside the component bounding box.
    let rx0 = min_x.saturating_sub(pad);
    let rx1 = (max_x + pad).min(sw - 1);
    let ry0 = min_y.saturating_sub(pad);
    let ry1 = (max_y + pad).min(sh - 1);

    let mut ring_total = 0usize;
    let mut ring_dark = 0usize;
    let mut ring_luma_sum = 0u64;

    for y in ry0..=ry1 {
        let inside_y = y >= min_y && y <= max_y;
        let row_off = y * sw;
        if inside_y {
            // Left and right vertical border strips only.
            for x in rx0..min_x {
                let (b, g, r) = read_bgr_pixel(strip_bgr, slice_opt, sw, c, y, x);
                let luma = bgr_px_to_gray(b, g, r);
                ring_total += 1;
                ring_luma_sum += luma as u64;
                if mask[row_off + x] == 0 && luma <= BACKDROP_DARK_PIXEL_LUMA {
                    ring_dark += 1;
                }
            }
            for x in (max_x + 1)..=rx1 {
                let (b, g, r) = read_bgr_pixel(strip_bgr, slice_opt, sw, c, y, x);
                let luma = bgr_px_to_gray(b, g, r);
                ring_total += 1;
                ring_luma_sum += luma as u64;
                if mask[row_off + x] == 0 && luma <= BACKDROP_DARK_PIXEL_LUMA {
                    ring_dark += 1;
                }
            }
        } else {
            // Full top and bottom horizontal border strips.
            for x in rx0..=rx1 {
                let (b, g, r) = read_bgr_pixel(strip_bgr, slice_opt, sw, c, y, x);
                let luma = bgr_px_to_gray(b, g, r);
                ring_total += 1;
                ring_luma_sum += luma as u64;
                if mask[row_off + x] == 0 && luma <= BACKDROP_DARK_PIXEL_LUMA {
                    ring_dark += 1;
                }
            }
        }
    }

    if ring_total < BACKDROP_MIN_RING_SAMPLES {
        return false;
    }
    let ring_mean_luma = ring_luma_sum as f64 / ring_total as f64;
    let ring_dark_frac = ring_dark as f64 / ring_total as f64;

    ring_mean_luma <= BACKDROP_MAX_MEAN_LUMA
        && ring_dark_frac >= BACKDROP_MIN_DARK_FRAC
        && (btn_mean_luma - ring_mean_luma) >= BACKDROP_MIN_CONTRAST_DELTA
}

/// Detects Genshin's Chat UI inside a BGR/BGRA bottom-strip ROI (`strip_origin_x`, `strip_origin_y`
/// in client coordinates for a `client_w × client_h` game viewport).
pub fn detect_chat_ui_in_bottom_strip(
    strip_bgr: ArrayView3<'_, u8>,
    client_w: u32,
    client_h: u32,
    strip_origin_x: u32,
    strip_origin_y: u32,
) -> ChatUiDetection {
    let (sh, sw, c) = strip_bgr.dim();
    if client_w < 320 || client_h < 200 || sh == 0 || sw == 0 || c < 3 {
        return ChatUiDetection::default();
    }

    let s = ui_scale_1440(client_w as usize, client_h as usize);
    let total_px = sh * sw;
    let mut mask = vec![0u8; total_px];
    let mut bright_count = 0usize;

    let slice_opt = strip_bgr.as_slice();
    if let Some(sl) = slice_opt {
        for (idx, px) in sl.chunks_exact(c).enumerate() {
            if is_cream_ui_pixel(px[0], px[1], px[2]) {
                mask[idx] = 1;
                bright_count += 1;
            }
        }
    } else {
        for y in 0..sh {
            let row_off = y * sw;
            for x in 0..sw {
                let b = strip_bgr[[y, x, 0]];
                let g = strip_bgr[[y, x, 1]];
                let r = strip_bgr[[y, x, 2]];
                if is_cream_ui_pixel(b, g, r) {
                    mask[row_off + x] = 1;
                    bright_count += 1;
                }
            }
        }
    }

    // Reject uniformly bright frames (snow, bright fog, white loading screens).
    if bright_count == 0 || (bright_count as f64) > (total_px as f64) * MAX_BRIGHT_MASK_FRAC {
        return ChatUiDetection::default();
    }

    let min_any_dim = (34.0 * s).max(4.0);
    let min_any_area = (min_any_dim * min_any_dim * 0.50) as usize;
    if bright_count < min_any_area {
        return ChatUiDetection::default();
    }

    let ch_f = client_h as f64;
    let strip_max_x = (strip_origin_x as usize + sw) as f64;
    let zone1_max_x = 420.0 * s;
    let zone1_min_y = ch_f - 340.0 * s;
    let zone2_min_x = 780.0 * s;
    let zone2_max_x = (1800.0 * s).min(strip_max_x);
    let zone23_min_y = ch_f - 290.0 * s;
    let zone3_min_x = 1000.0 * s;
    let zone3_max_x = zone2_max_x;

    let add_min = 36.0 * s;
    let circle_min = 34.0 * s;
    let circle_max = 125.0 * s;
    let pill_min_w = 115.0 * s;
    let pill_max_w = 350.0 * s;
    let max_any_w = pill_max_w;
    let max_any_h = circle_max;
    let pad = (4.0 * s).round().clamp(2.0, 8.0) as usize;

    let mut has_add_btn = false;
    let mut bottom_circle_count = 0usize;
    let mut has_send_btn = false;

    // In-place 8-connected flood-fill: visited mask pixels change from 1 -> 2 so the backdrop
    // contrast helper can still distinguish bright mask pixels (`!= 0`) from dark background (`0`).
    let mut stack: Vec<usize> = Vec::with_capacity(256);

    for start_y in 0..sh {
        let start_row = start_y * sw;
        for start_x in 0..sw {
            let start_idx = start_row + start_x;
            if mask[start_idx] != 1 {
                continue;
            }
            mask[start_idx] = 2;
            stack.push(start_idx);

            let mut min_x = start_x;
            let mut max_x = start_x;
            let mut min_y = start_y;
            let mut max_y = start_y;
            let mut area = 0usize;

            while let Some(idx) = stack.pop() {
                area += 1;
                let x = idx % sw;
                let y = idx / sw;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }

                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(sh - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(sw - 1);
                for ny in y0..=y1 {
                    let nrow = ny * sw;
                    for nx in x0..=x1 {
                        let nidx = nrow + nx;
                        if mask[nidx] == 1 {
                            mask[nidx] = 2;
                            stack.push(nidx);
                        }
                    }
                }
            }

            if area < min_any_area {
                continue;
            }
            let comp_w = (max_x - min_x + 1) as f64;
            let comp_h = (max_y - min_y + 1) as f64;
            if comp_w < min_any_dim || comp_h < min_any_dim || comp_w > max_any_w || comp_h > max_any_h
            {
                continue;
            }

            let aspect = comp_w / comp_h;
            let fill = area as f64 / (comp_w * comp_h);
            let cx = strip_origin_x as f64 + 0.5 * (min_x + max_x) as f64;
            let cy = strip_origin_y as f64 + 0.5 * (min_y + max_y) as f64;

            let matches_zone1 = !has_add_btn
                && cx >= 0.0
                && cx <= zone1_max_x
                && cy >= zone1_min_y
                && cy <= ch_f
                && comp_w >= add_min
                && comp_w <= circle_max
                && comp_h >= add_min
                && comp_h <= circle_max
                && (0.72..=1.30).contains(&aspect)
                && fill >= 0.55;

            let matches_zone2 = !matches_zone1
                && cx >= zone2_min_x
                && cx <= zone2_max_x
                && cy >= zone23_min_y
                && cy <= ch_f
                && comp_w >= circle_min
                && comp_w <= circle_max
                && comp_h >= circle_min
                && comp_h <= circle_max
                && (0.72..=1.30).contains(&aspect)
                && fill >= 0.55;

            let matches_zone3 = !matches_zone1
                && !matches_zone2
                && !has_send_btn
                && cx >= zone3_min_x
                && cx <= zone3_max_x
                && cy >= zone23_min_y
                && cy <= ch_f
                && comp_w >= pill_min_w
                && comp_w <= pill_max_w
                && comp_h >= circle_min
                && comp_h <= circle_max
                && (1.45..=5.50).contains(&aspect)
                && fill >= 0.60;

            if !(matches_zone1 || matches_zone2 || matches_zone3) {
                continue;
            }

            if !has_dark_backdrop_contrast(
                strip_bgr, slice_opt, &mask, sw, sh, c, min_x, max_x, min_y, max_y, pad,
            ) {
                continue;
            }

            if matches_zone1 {
                has_add_btn = true;
            } else if matches_zone2 {
                bottom_circle_count += 1;
            } else if matches_zone3 {
                has_send_btn = true;
            }
        }
    }

    let open = has_add_btn && (bottom_circle_count >= 2 || has_send_btn);
    ChatUiDetection {
        open,
        has_add_btn,
        bottom_circle_count,
        has_send_btn,
    }
}

/// Convenience wrapper inspecting a full client `FrameView` by slicing only the bottom-strip ROI.
/// Zero-copy for `Bgr8` and `Bgra8`; extracts only the bottom strip for `Rgba8`.
pub fn detect_chat_ui_frame(frame: FrameView<'_>) -> ChatUiDetection {
    if frame.width < 320 || frame.height < 200 {
        return ChatUiDetection::default();
    }
    let (rx, ry, rw, rh) = chat_ui_bottom_strip_roi(frame.width, frame.height);
    if rw == 0 || rh == 0 {
        return ChatUiDetection::default();
    }

    match frame.format {
        PixelFormat::Bgr8 | PixelFormat::Bgra8 => {
            let Some(view) = frame_view_as_bgr_or_bgra(frame) else {
                return ChatUiDetection::default();
            };
            let strip = view.slice(s![
                ry as usize..(ry + rh) as usize,
                rx as usize..(rx + rw) as usize,
                ..
            ]);
            detect_chat_ui_in_bottom_strip(strip, frame.width, frame.height, rx, ry)
        }
        PixelFormat::Rgba8 => {
            let w = frame.width as usize;
            let h = frame.height as usize;
            let Some(row_bytes) = w.checked_mul(4) else {
                return ChatUiDetection::default();
            };
            let Some(min_len) = (h - 1)
                .checked_mul(frame.stride)
                .and_then(|v| v.checked_add(row_bytes))
            else {
                return ChatUiDetection::default();
            };
            if frame.stride < row_bytes || frame.data.len() < min_len {
                return ChatUiDetection::default();
            }
            let rwu = rw as usize;
            let rhu = rh as usize;
            let rxu = rx as usize;
            let ryu = ry as usize;
            let mut strip = Array3::<u8>::zeros((rhu, rwu, 3));
            let dst = strip.as_slice_mut().expect("contiguous strip");
            for y in 0..rhu {
                let src_row = &frame.data[(ryu + y) * frame.stride..];
                let dst_row = &mut dst[y * rwu * 3..(y + 1) * rwu * 3];
                for x in 0..rwu {
                    let soff = (rxu + x) * 4;
                    let doff = x * 3;
                    dst_row[doff] = src_row[soff + 2]; // B
                    dst_row[doff + 1] = src_row[soff + 1]; // G
                    dst_row[doff + 2] = src_row[soff]; // R
                }
            }
            detect_chat_ui_in_bottom_strip(strip.view(), frame.width, frame.height, rx, ry)
        }
        PixelFormat::Gray8 => ChatUiDetection::default(),
    }
}

/// Hysteresis debouncer requiring `stable_frames` consecutive matching detections before
/// flipping the reported `open` state (default `2` frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatUiDebouncer {
    stable_frames: u8,
    open: bool,
    pending_count: u8,
}

impl Default for ChatUiDebouncer {
    fn default() -> Self {
        Self::new(2)
    }
}

impl ChatUiDebouncer {
    pub fn new(stable_frames: u8) -> Self {
        Self {
            stable_frames: stable_frames.max(1),
            open: false,
            pending_count: 0,
        }
    }

    #[inline]
    pub fn stable_frames(&self) -> u8 {
        self.stable_frames
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Feeds one raw per-frame detection and returns the debounced `open` state.
    pub fn update(&mut self, raw_open: bool) -> bool {
        if raw_open == self.open {
            self.pending_count = 0;
        } else {
            self.pending_count = self.pending_count.saturating_add(1);
            if self.pending_count >= self.stable_frames {
                self.open = raw_open;
                self.pending_count = 0;
            }
        }
        self.open
    }

    /// Immediately clears open and pending state.
    pub fn reset(&mut self) {
        self.open = false;
        self.pending_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_core::frame::FrameBuf;

    fn fill_circle_bgr(
        img: &mut Array3<u8>,
        cx: f64,
        cy: f64,
        radius: f64,
        bgr: [u8; 3],
        with_dark_icon: bool,
    ) {
        let (h, w, _) = img.dim();
        let x0 = (cx - radius - 1.0).floor().max(0.0) as usize;
        let x1 = (cx + radius + 1.0).ceil().min((w - 1) as f64) as usize;
        let y0 = (cy - radius - 1.0).floor().max(0.0) as usize;
        let y1 = (cy + radius + 1.0).ceil().min((h - 1) as f64) as usize;
        let r2 = radius * radius;
        let icon_half = radius * 0.42;
        let icon_thick = (radius * 0.14).max(1.5);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                if dx * dx + dy * dy <= r2 {
                    let is_icon = with_dark_icon
                        && ((dx.abs() <= icon_half && dy.abs() <= icon_thick)
                            || (dy.abs() <= icon_half && dx.abs() <= icon_thick));
                    let col = if is_icon { [62, 58, 55] } else { bgr };
                    img[[y, x, 0]] = col[0];
                    img[[y, x, 1]] = col[1];
                    img[[y, x, 2]] = col[2];
                }
            }
        }
    }

    fn fill_pill_bgr(
        img: &mut Array3<u8>,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        bgr: [u8; 3],
    ) {
        let (h, w, _) = img.dim();
        let rad = 0.5 * height;
        let half_flat = (0.5 * width - rad).max(0.0);
        let x0 = (cx - 0.5 * width - 1.0).floor().max(0.0) as usize;
        let x1 = (cx + 0.5 * width + 1.0).ceil().min((w - 1) as f64) as usize;
        let y0 = (cy - rad - 1.0).floor().max(0.0) as usize;
        let y1 = (cy + rad + 1.0).ceil().min((h - 1) as f64) as usize;
        let r2 = rad * rad;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = (x as f64 - cx).abs();
                let dy = y as f64 - cy;
                let inside = if dx <= half_flat {
                    dy.abs() <= rad
                } else {
                    let ex = dx - half_flat;
                    ex * ex + dy * dy <= r2
                };
                if inside {
                    img[[y, x, 0]] = bgr[0];
                    img[[y, x, 1]] = bgr[1];
                    img[[y, x, 2]] = bgr[2];
                }
            }
        }
    }

    fn make_synthetic_chat_strip(
        client_w: u32,
        client_h: u32,
        include_send: bool,
        circle_count: usize,
    ) -> (Array3<u8>, u32, u32) {
        let (rx, ry, rw, rh) = chat_ui_bottom_strip_roi(client_w, client_h);
        let s = ui_scale_1440(client_w as usize, client_h as usize);
        let mut strip = Array3::<u8>::zeros((rh as usize, rw as usize, 3));
        // Dark translucent slate chat panel backdrop (BGR ~ [64, 52, 46]).
        for y in 0..rh as usize {
            for x in 0..rw as usize {
                strip[[y, x, 0]] = 64;
                strip[[y, x, 1]] = 52;
                strip[[y, x, 2]] = 46;
            }
        }
        // Cream UI button color (BGR: B=215, G=232, R=242 -> warm cream).
        let cream = [215, 232, 242];
        let to_local_y = |client_y: f64| client_y - ry as f64;
        let to_local_x = |client_x: f64| client_x - rx as f64;

        // Zone 1: bottom-left add-conversation circular button with '+' icon.
        fill_circle_bgr(
            &mut strip,
            to_local_x(160.0 * s),
            to_local_y(client_h as f64 - 180.0 * s),
            34.0 * s,
            cream,
            true,
        );

        // Zone 2: bottom-center emoji/sticker circle buttons.
        for i in 0..circle_count {
            let cx = (880.0 + (i as f64) * 110.0) * s;
            fill_circle_bgr(
                &mut strip,
                to_local_x(cx),
                to_local_y(client_h as f64 - 110.0 * s),
                30.0 * s,
                cream,
                true,
            );
        }

        // Zone 3: bottom pill Send button.
        if include_send {
            fill_pill_bgr(
                &mut strip,
                to_local_x(1320.0 * s),
                to_local_y(client_h as f64 - 110.0 * s),
                210.0 * s,
                64.0 * s,
                cream,
            );
        }

        (strip, rx, ry)
    }

    #[test]
    fn detects_chat_ui_across_1440p_1080p_and_21x9_ultrawide() {
        for &(cw, ch) in &[(2560u32, 1440u32), (1920, 1080), (3440, 1440)] {
            // Full layout: add + 2 circles + send pill
            let (strip, rx, ry) = make_synthetic_chat_strip(cw, ch, true, 2);
            let det = detect_chat_ui_in_bottom_strip(strip.view(), cw, ch, rx, ry);
            assert!(det.open, "expected open on {cw}x{ch}: {det:?}");
            assert!(det.has_add_btn, "missing add btn on {cw}x{ch}");
            assert_eq!(det.bottom_circle_count, 2, "circles on {cw}x{ch}");
            assert!(det.has_send_btn, "missing send btn on {cw}x{ch}");

            // Add + 2 circles without send pill still opens
            let (strip_no_send, rx, ry) = make_synthetic_chat_strip(cw, ch, false, 2);
            let det2 = detect_chat_ui_in_bottom_strip(strip_no_send.view(), cw, ch, rx, ry);
            assert!(det2.open, "expected open via add+2circles on {cw}x{ch}: {det2:?}");
            assert!(!det2.has_send_btn);

            // Add + send pill without circles still opens
            let (strip_send_only, rx, ry) = make_synthetic_chat_strip(cw, ch, true, 0);
            let det3 = detect_chat_ui_in_bottom_strip(strip_send_only.view(), cw, ch, rx, ry);
            assert!(det3.open, "expected open via add+send on {cw}x{ch}: {det3:?}");
            assert_eq!(det3.bottom_circle_count, 0);
        }
    }

    #[test]
    fn rejects_dark_terrain_and_bright_snow_and_no_backdrop_contrast() {
        let (cw, ch) = (2560u32, 1440u32);
        let (rx, ry, rw, rh) = chat_ui_bottom_strip_roi(cw, ch);

        // 1. Dark textured terrain (no bright cream buttons)
        let dark = Array3::from_shape_fn((rh as usize, rw as usize, 3), |(y, x, c)| {
            ((x * 13 + y * 7 + c * 29) % 90) as u8
        });
        let det_dark = detect_chat_ui_in_bottom_strip(dark.view(), cw, ch, rx, ry);
        assert!(!det_dark.open);

        // 2. Uniformly bright snow / white loading screen (>45% bright mask)
        let snow = Array3::from_elem((rh as usize, rw as usize, 3), 235u8);
        let det_snow = detect_chat_ui_in_bottom_strip(snow.view(), cw, ch, rx, ry);
        assert!(!det_snow.open);
        assert!(!det_snow.has_add_btn);

        // 3. Button-sized cream blobs on a bright daylight sky backdrop (fails dark backdrop guard)
        let mut sky = Array3::<u8>::zeros((rh as usize, rw as usize, 3));
        for y in 0..rh as usize {
            for x in 0..rw as usize {
                // Bright cyan-ish daylight sky: luma ~175, outside cream mask (B=210, G=180, R=130)
                sky[[y, x, 0]] = 210;
                sky[[y, x, 1]] = 180;
                sky[[y, x, 2]] = 130;
            }
        }
        let cream = [215, 232, 242];
        fill_circle_bgr(&mut sky, 160.0, rh as f64 - 180.0, 34.0, cream, false);
        fill_circle_bgr(&mut sky, 880.0, rh as f64 - 110.0, 30.0, cream, false);
        fill_circle_bgr(&mut sky, 990.0, rh as f64 - 110.0, 30.0, cream, false);
        fill_pill_bgr(&mut sky, 1320.0, rh as f64 - 110.0, 210.0, 64.0, cream);
        let det_sky = detect_chat_ui_in_bottom_strip(sky.view(), cw, ch, rx, ry);
        assert!(!det_sky.open, "bright sky backdrop must not false-positive: {det_sky:?}");
    }

    #[test]
    fn detect_chat_ui_frame_handles_bgr_and_rgba_views() {
        let (cw, ch) = (1920u32, 1080u32);
        let (strip, rx, ry) = make_synthetic_chat_strip(cw, ch, true, 2);
        let (sh, sw, _) = strip.dim();

        let mut bgr_frame = FrameBuf::new_zeroed(cw, ch, PixelFormat::Bgr8);
        let mut rgba_frame = FrameBuf::new_zeroed(cw, ch, PixelFormat::Rgba8);
        for y in 0..sh {
            for x in 0..sw {
                let fy = ry as usize + y;
                let fx = rx as usize + x;
                let b = strip[[y, x, 0]];
                let g = strip[[y, x, 1]];
                let r = strip[[y, x, 2]];

                let boff = fy * bgr_frame.stride + fx * 3;
                bgr_frame.data[boff] = b;
                bgr_frame.data[boff + 1] = g;
                bgr_frame.data[boff + 2] = r;

                let roff = fy * rgba_frame.stride + fx * 4;
                rgba_frame.data[roff] = r;
                rgba_frame.data[roff + 1] = g;
                rgba_frame.data[roff + 2] = b;
                rgba_frame.data[roff + 3] = 255;
            }
        }

        let det_bgr = detect_chat_ui_frame(bgr_frame.as_view());
        let det_rgba = detect_chat_ui_frame(rgba_frame.as_view());
        assert!(det_bgr.open);
        assert_eq!(det_bgr, det_rgba);
    }

    #[test]
    fn debouncer_rejects_single_frame_glitch_and_accepts_stable_transition_and_reset() {
        let mut db = ChatUiDebouncer::default();
        assert_eq!(db.stable_frames(), 2);
        assert!(!db.is_open());

        // 1-frame positive glitch rejected
        assert!(!db.update(true));
        assert!(!db.is_open());
        assert!(!db.update(false));
        assert!(!db.is_open());

        // 2 consecutive true frames open
        assert!(!db.update(true));
        assert!(db.update(true));
        assert!(db.is_open());

        // 1-frame negative glitch rejected
        assert!(db.update(false));
        assert!(db.is_open());
        assert!(db.update(true));
        assert!(db.is_open());

        // 2 consecutive false frames close
        assert!(db.update(false));
        assert!(!db.update(false));
        assert!(!db.is_open());

        // Reset clears immediately from open state
        assert!(!db.update(true));
        assert!(db.update(true));
        assert!(db.is_open());
        db.reset();
        assert!(!db.is_open());
        assert!(!db.update(true));
    }
}
