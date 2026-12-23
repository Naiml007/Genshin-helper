//! Diamond-masked NCC zoom slider detector + linear scale law (`src/zoom_slider.py`).

use crate::image_io::{ImageReadMode, decode_image_bytes};
use crate::ops::color::{bgr_to_gray, frame_view_as_bgr_or_bgra, frame_view_to_bgr};
use crate::ops::morph::draw_filled_convex_poly_u8;
use crate::ops::ncc::{
    PreparedTemplateFft, match_template_u8_ccoeff_prepared_argmax,
    prepare_ccoeff_template_fft_u8,
};
use crate::ops::resize::resize_u8_hwc;
use crate::ops::{Interpolation, Point2i};
use gh_core::frame::FrameView;
use gh_core::ui_layout::{
    GAMEPAD_HUD_SCALE, inv_map_scale_1440, ui_scale_1440, ultrawide_hud_inset_x_px,
};
use ndarray::{Array2, Array3, ArrayView3, Axis, s};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub const RHO_MIN: f64 = 0.1250;
pub const RHO_MAX: f64 = 0.8750;
pub const RHO_SPAN: f64 = 0.7500;

pub const SCALE_T0_1440P: f64 = 1.9242;
pub const SCALE_T1_1440P: f64 = 0.3186;

pub const MODEL_A: f64 = 0.0;
pub const MODEL_B: f64 = -1.6056;
pub const MODEL_C: f64 = 1.9242;

pub const SLIDER_MIN_CCORR: f64 = 0.88;

/// With a controller the slider stands at this x (@2560x1440; 63.5 with a keyboard) and the game
/// shortens its track like the rest of its HUD. Game versions with another x did not shorten it.
const CONTROLLER_TRACK_X_1440P: f64 = 143.3;
const CONTROLLER_TRACK_X_TOL_1440P: f64 = 4.0;
/// Being at that very x says a lot, so the thumb may look less clear than for opening the map.
const CONTROLLER_TRACK_MIN_CCOEFF: f64 = 0.50;

/// Map 40 (Nod-Krai / Frost Moon) linear scale law @2560x1440 (`s_40(t) = MID - SLOPE * (t - 0.50)`).
/// Calibrated via OLS across 7 distinct zoom levels (11 frames from `sess_20261127_210311`,
/// `sess_20261127_011544`, `sess_20261127_081807`, and `Test-images/Screenshot 2026-09-20 102751.png`,
/// verified by both isometric waypoint LSQ and Sobel terrain correlation peaks):
///   t=0.4323 -> 1.0191 (old 1.0396, +2.0%), t=0.4985 -> 0.9220 (+1.7%),
///   t=0.5313 -> 0.8707 (+1.8%), t=0.5833 -> 0.7982 (+1.0%),
///   t=0.6823 -> 0.6476 (+0.9%), t=0.7448 -> 0.5617 (-0.9%), t=0.7917 -> 0.4874 (-0.6%).
/// Max relative residual across t in [0.43, 0.79]: 0.62% (<= 0.26% across [0.43, 0.59]).
pub const MAP40_SCALE_MID_1440P: f64 = 0.919;
pub const MAP40_SCALE_SLOPE_1440P: f64 = 1.474;
pub const MAP40_SCALE_MIN_1440P: f64 = 0.18;
pub const MAP40_SCALE_MAX_1440P: f64 = 1.66;

/// Map 7 (Enkanomiya) linear scale law @2560x1440 (`s_7(t) = MID - SLOPE * (t - 0.50)`).
/// Calibrated via OLS across 7 distinct zoom levels (14 frames from `sess_20261127_210209`,
/// `sess_20261127_011306`, and `sess_20261127_082307`, verified by both isometric waypoint LSQ
/// and full-resolution Sobel terrain correlation peaks):
///   t=0.2760 -> 1.0182 (old 0.9182, -9.8%),  t=0.3229 -> 0.9698 (-10.1%),
///   t=0.3333 -> 0.9620 (-10.5%),             t=0.4323 -> 0.8666 (-12.0%),
///   t=0.5000 -> 0.8028 (-13.4%),             t=0.5833 -> 0.7216 (-15.1%),
///   t=0.6823 -> 0.6248 (-17.8%).
/// At t=1.0 (max zoom-in) s_7(1.0) = 0.3196, matching Map 2's SCALE_T1_1440P (0.3186).
/// Max relative residual across t in [0.276, 0.682]: 0.22%.
pub const MAP7_SCALE_MID_1440P: f64 = 0.8013;
pub const MAP7_SCALE_SLOPE_1440P: f64 = 0.9635;
pub const MAP7_SCALE_MIN_1440P: f64 = 0.25;
pub const MAP7_SCALE_MAX_1440P: f64 = 1.35;

/// Map 37 (Temple of Space / Thần Điện Không Gian) linear scale law @2560x1440
/// (`s_37(t) = MID - SLOPE * (t - 0.50)`).
/// Anchored to measured real 1080p capture `01_game.png` (t=0.2578125 -> 0.9866 @1440p,
/// 4-waypoint OLS RMSE 1.30 w & full-res Sobel ZNCC 0.5421) and Genshin's universal max
/// zoom-in `SCALE_T1_1440P` (0.3186 @ t=1.0, matching Map 2 and Map 7).
pub const MAP37_SCALE_MID_1440P: f64 = 0.7686;
pub const MAP37_SCALE_SLOPE_1440P: f64 = 0.9000;
pub const MAP37_SCALE_MIN_1440P: f64 = 0.22;
pub const MAP37_SCALE_MAX_1440P: f64 = 1.30;

const ZOOM_THUMB_TEMPLATE_PNG: &[u8] = include_bytes!("../../../../assets/zoom_thumb_template.png");

/// Per-map scale multipliers relative to Map 2 (Teyvat) at the same zoom slider ratio `t`
/// (`src/zoom_slider.py::MAP_SCALE_MULTIPLIERS`).
pub const fn map_scale_multiplier(map_id: i32) -> f64 {
    match map_id {
        2 => 1.000,
        40 => 0.810,
        36 => 0.728,
        34 => 0.713,
        9 => 0.762,
        7 => 0.715,
        37 => 0.685,
        _ => 0.75,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoomSliderResult {
    pub success: bool,
    pub found: bool,
    pub ratio_t: f64,
    pub rho: f64,
    pub scale: f64,
    pub match_score: f64,
    pub score: f64,
    pub ccoeff: f64,
    pub box_coords: [i32; 4],
    pub x_track: f64,
    pub y_thumb_global: f64,
    pub total_span: f64,
}

impl ZoomSliderResult {
    /// Size of the M-Map's icons, arrow and slider relative to the keyboard layout.
    pub fn hud_scale(&self, frame_w: usize, frame_h: usize) -> f64 {
        hud_scale_for_track(self.x_track, self.ccoeff, frame_w, frame_h)
    }
}

fn hud_scale_for_track(x_track: f64, ccoeff: f64, frame_w: usize, frame_h: usize) -> f64 {
    let x = (x_track - ultrawide_hud_inset_x_px(frame_w, frame_h)) / ui_scale_1440(frame_w, frame_h);
    if ccoeff >= CONTROLLER_TRACK_MIN_CCOEFF
        && (x - CONTROLLER_TRACK_X_1440P).abs() <= CONTROLLER_TRACK_X_TOL_1440P
    {
        GAMEPAD_HUD_SCALE
    } else {
        1.0
    }
}

type PreparedFftCache = Arc<Mutex<HashMap<(usize, usize), Arc<PreparedTemplateFft>>>>;

#[derive(Debug, Clone, Copy)]
struct MaskedDiamondTap {
    y: u16,
    x: u16,
    vb: [f64; 3],
    db: [f64; 3],
}

#[derive(Debug, Clone)]
pub(crate) struct CachedDiamondTpl {
    pub tpl_h: usize,
    pub tpl_w: usize,
    pub tpl_gray: Array2<u8>,
    fft_cache: PreparedFftCache,
    masked_taps: Vec<MaskedDiamondTap>,
    n_f: f64,
    nb: f64,
    nbc: f64,
}

impl CachedDiamondTpl {
    fn get_or_prepare_fft(&self, ih: usize, iw: usize) -> Option<Arc<PreparedTemplateFft>> {
        let key = (ih, iw);
        if let Ok(guard) = self.fft_cache.lock()
            && let Some(hit) = guard.get(&key)
        {
            return Some(Arc::clone(hit));
        }
        let prep = prepare_ccoeff_template_fft_u8(self.tpl_gray.view(), ih, iw).ok()?;
        if let Ok(mut guard) = self.fft_cache.lock() {
            if guard.len() >= 16 {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&prep));
        }
        Some(prep)
    }

    /// Evaluates masked BGR `TM_CCORR_NORMED` and `TM_CCOEFF_NORMED` in a single pass
    /// directly on `roi` at `(py0, px0)` using precomputed masked template moments.
    pub(crate) fn eval_masked_bgr_ccorr_and_ccoeff(
        &self,
        roi: ArrayView3<'_, u8>,
        py0: usize,
        px0: usize,
    ) -> (f64, f64) {
        let (h, w) = (self.tpl_h, self.tpl_w);
        let (rh, rw, c) = roi.dim();
        if c < 3 || py0 + h > rh || px0 + w > rw || self.masked_taps.is_empty() {
            return (0.0, 0.0);
        }
        let mut sum_a = 0.0f64;
        let mut sum_aa = 0.0f64;
        let mut sum_ab = 0.0f64;
        let mut ab_c = 0.0f64;

        let mut cur_y = usize::MAX;
        let mut row_slice: Option<&[u8]> = None;
        let mut cur_row_view = None;

        for tap in &self.masked_taps {
            let y = py0 + tap.y as usize;
            let x = px0 + tap.x as usize;
            if y != cur_y {
                cur_y = y;
                let rv = roi.index_axis(Axis(0), y);
                row_slice = rv.to_slice();
                cur_row_view = Some(rv);
            }
            let (a0, a1, a2) = if let Some(rs) = row_slice {
                let off = x * c;
                (rs[off] as f64, rs[off + 1] as f64, rs[off + 2] as f64)
            } else {
                let rv = cur_row_view.expect("row view initialized");
                (rv[[x, 0]] as f64, rv[[x, 1]] as f64, rv[[x, 2]] as f64)
            };
            sum_a += a0 + a1 + a2;
            sum_aa += a0 * a0 + a1 * a1 + a2 * a2;
            sum_ab += a0 * tap.vb[0] + a1 * tap.vb[1] + a2 * tap.vb[2];
            ab_c += a0 * tap.db[0] + a1 * tap.db[1] + a2 * tap.db[2];
        }

        let na = sum_aa.sqrt();
        let ccorr = if na > 1e-3 && self.nb > 1e-3 {
            sum_ab / (na * self.nb)
        } else {
            0.0
        };

        let ac_sq = (sum_aa - (sum_a * sum_a) / self.n_f).max(0.0);
        let nac = ac_sq.sqrt();
        let ccoeff = if nac > 1e-3 && self.nbc > 1e-3 {
            ab_c / (nac * self.nbc)
        } else {
            0.0
        };
        (ccorr, ccoeff)
    }
}

fn synthetic_fallback_template() -> Array3<u8> {
    let mut img = Array3::<u8>::from_elem((31, 31, 3), 83u8);
    for y in 0..31isize {
        for x in 0..31isize {
            let d = (((x - 15) * (x - 15) + (y - 15) * (y - 15)) as f64).sqrt();
            if (12.0..=16.0).contains(&d) {
                img[[y as usize, x as usize, 0]] = 230;
                img[[y as usize, x as usize, 1]] = 230;
                img[[y as usize, x as usize, 2]] = 230;
            }
        }
    }
    img
}

fn base_template() -> &'static Array3<u8> {
    static BASE: OnceLock<Array3<u8>> = OnceLock::new();
    BASE.get_or_init(|| {
        decode_image_bytes(ZOOM_THUMB_TEMPLATE_PNG, ImageReadMode::Color)
            .and_then(|d| d.into_bgr())
            .unwrap_or_else(|_| synthetic_fallback_template())
    })
}

fn build_diamond_template_and_mask(target_h: usize, target_w: usize) -> (Array3<u8>, Array2<u8>) {
    let base = base_template();
    let tpl_bgr = resize_u8_hwc(base.view(), target_w, target_h, Interpolation::Area)
        .unwrap_or_else(|_| base.clone());
    let mut mask = Array2::<u8>::zeros((target_h, target_w));
    let pts = [
        Point2i {
            x: (target_w / 2) as i32,
            y: 0,
        },
        Point2i {
            x: (target_w - 1) as i32,
            y: (target_h / 2) as i32,
        },
        Point2i {
            x: (target_w / 2) as i32,
            y: (target_h - 1) as i32,
        },
        Point2i {
            x: 0,
            y: (target_h / 2) as i32,
        },
    ];
    draw_filled_convex_poly_u8(&mut mask, &pts, 255);
    (tpl_bgr, mask)
}

pub(crate) fn get_diamond_template_and_mask(
    target_h: usize,
    target_w: usize,
) -> Arc<CachedDiamondTpl> {
    type DiamondCache = OnceLock<Mutex<HashMap<(usize, usize), Arc<CachedDiamondTpl>>>>;
    static CACHE: DiamondCache = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (target_h, target_w);
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return Arc::clone(hit);
    }

    let (tpl_bgr, mask) = build_diamond_template_and_mask(target_h, target_w);
    let tpl_gray = bgr_to_gray(tpl_bgr.view()).expect("3-ch template bgr_to_gray");
    let mut sum_b = 0.0f64;
    let mut sum_bb = 0.0f64;
    let mut pts_bgr: Vec<(u16, u16, [f64; 3])> = Vec::with_capacity(target_h * target_w);
    for y in 0..target_h {
        for x in 0..target_w {
            if mask[[y, x]] == 0 {
                continue;
            }
            let b0 = tpl_bgr[[y, x, 0]] as f64;
            let b1 = tpl_bgr[[y, x, 1]] as f64;
            let b2 = tpl_bgr[[y, x, 2]] as f64;
            sum_b += b0 + b1 + b2;
            sum_bb += b0 * b0 + b1 * b1 + b2 * b2;
            pts_bgr.push((y as u16, x as u16, [b0, b1, b2]));
        }
    }
    let n_f = (pts_bgr.len() * 3) as f64;
    let mean_b = if n_f > 0.0 { sum_b / n_f } else { 0.0 };
    let nb = sum_bb.sqrt();
    let mut bc_sq = 0.0f64;
    let mut masked_taps = Vec::with_capacity(pts_bgr.len());
    for (y, x, vb) in pts_bgr {
        let db0 = vb[0] - mean_b;
        let db1 = vb[1] - mean_b;
        let db2 = vb[2] - mean_b;
        bc_sq += db0 * db0 + db1 * db1 + db2 * db2;
        masked_taps.push(MaskedDiamondTap {
            y,
            x,
            vb,
            db: [db0, db1, db2],
        });
    }
    let nbc = bc_sq.sqrt();
    let item = Arc::new(CachedDiamondTpl {
        tpl_h: target_h,
        tpl_w: target_w,
        tpl_gray,
        fft_cache: Arc::new(Mutex::new(HashMap::new())),
        masked_taps,
        n_f,
        nb,
        nbc,
    });
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&item));
    }
    item
}

/// Evaluates masked BGR `TM_CCORR_NORMED` and `TM_CCOEFF_NORMED` at a single patch location
/// using the global scalar mean across all `3 * N_m` masked channel samples (matching NumPy
/// `a - a.mean()` in `src/zoom_slider.py:113-123`).
#[cfg(test)]
pub(crate) fn masked_bgr_ccorr_and_ccoeff(
    patch: ArrayView3<'_, u8>,
    tpl: ArrayView3<'_, u8>,
    mask: ndarray::ArrayView2<'_, u8>,
) -> (f64, f64) {
    let (h, w, c) = tpl.dim();
    if patch.dim() != (h, w, c) || mask.dim() != (h, w) || c < 3 {
        return (0.0, 0.0);
    }
    let mut count = 0usize;
    let mut sum_a = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut sum_aa = 0.0f64;
    let mut sum_bb = 0.0f64;
    let mut sum_ab = 0.0f64;

    for y in 0..h {
        for x in 0..w {
            if mask[[y, x]] == 0 {
                continue;
            }
            for ch in 0..3 {
                let va = patch[[y, x, ch]] as f64;
                let vb = tpl[[y, x, ch]] as f64;
                sum_a += va;
                sum_b += vb;
                sum_aa += va * va;
                sum_bb += vb * vb;
                sum_ab += va * vb;
                count += 1;
            }
        }
    }
    if count == 0 {
        return (0.0, 0.0);
    }
    let na = sum_aa.sqrt();
    let nb = sum_bb.sqrt();
    let ccorr = if na > 1e-3 && nb > 1e-3 {
        sum_ab / (na * nb)
    } else {
        0.0
    };

    let n_f = count as f64;
    let mean_a = sum_a / n_f;
    let mean_b = sum_b / n_f;
    let mut ac_sq = 0.0f64;
    let mut bc_sq = 0.0f64;
    let mut ab_c = 0.0f64;
    for y in 0..h {
        for x in 0..w {
            if mask[[y, x]] == 0 {
                continue;
            }
            for ch in 0..3 {
                let da = patch[[y, x, ch]] as f64 - mean_a;
                let db = tpl[[y, x, ch]] as f64 - mean_b;
                ac_sq += da * da;
                bc_sq += db * db;
                ab_c += da * db;
            }
        }
    }
    let nac = ac_sq.sqrt();
    let nbc = bc_sq.sqrt();
    let ccoeff = if nac > 1e-3 && nbc > 1e-3 {
        ab_c / (nac * nbc)
    } else {
        0.0
    };
    (ccorr, ccoeff)
}

pub struct ZoomSliderDetector;

impl ZoomSliderDetector {
    pub fn detect_in_roi(
        roi: ArrayView3<'_, u8>,
        full_w: usize,
        full_h: usize,
        x_start: usize,
        y_start: usize,
    ) -> Option<ZoomSliderResult> {
        let (roi_h, roi_w, channels) = roi.dim();
        if roi_h == 0 || roi_w == 0 || channels < 3 || full_h == 0 || full_w == 0 {
            return None;
        }
        let scale_ui = ui_scale_1440(full_w, full_h);
        let map_ratio = inv_map_scale_1440(full_h);

        let tpl_w = ((31.0 * scale_ui).round_ties_even() as isize).max(15) as usize;
        let tpl_h = ((31.0 * scale_ui).round_ties_even() as isize).max(15) as usize;
        if roi_h < tpl_h || roi_w < tpl_w {
            return None;
        }

        let cached = get_diamond_template_and_mask(tpl_h, tpl_w);
        // Pass `roi` (which may be contiguous 4-ch BGRA) directly to `bgr_to_gray` so it hits the
        // contiguous row slice fast path; `bgr_to_gray` ignores channel 3 identically.
        let roi_gray = bgr_to_gray(roi).ok()?;
        let (gi_h, gi_w) = roi_gray.dim();
        let prep = cached.get_or_prepare_fft(gi_h, gi_w)?;
        let (_, (px0, py0)) = match_template_u8_ccoeff_prepared_argmax(roi_gray.view(), &prep).ok()?;

        let (ccorr, ccoeff) = cached.eval_masked_bgr_ccorr_and_ccoeff(roi, py0, px0);
        if ccorr < SLIDER_MIN_CCORR {
            return None;
        }

        let thumb_cx = x_start as f64 + px0 as f64 + (tpl_w as f64 / 2.0);
        let thumb_cy = py0 as f64 + (tpl_h as f64 / 2.0);
        let y_thumb_global = y_start as f64 + thumb_cy;

        let scale_ui = scale_ui * hud_scale_for_track(thumb_cx, ccoeff, full_w, full_h);
        // MidLeft-anchored slider vertical center (`0.5 * h + 127.5 * scale_ui`), exact match at 16:9.
        let y_minus_global = 0.5 * full_h as f64 + 127.5 * scale_ui;
        let total_span = 256.0 * scale_ui;
        let rho = (y_minus_global - y_thumb_global) / total_span;
        let ratio_t = ((rho - RHO_MIN) / RHO_SPAN).clamp(0.0, 1.0);

        let scale_1440p = SCALE_T0_1440P + (SCALE_T1_1440P - SCALE_T0_1440P) * ratio_t;
        let scale_current = scale_1440p * map_ratio;

        let box_coords = [
            (thumb_cx - 22.0 * scale_ui).round_ties_even() as i32,
            (0.5 * full_h as f64 - 149.0 * scale_ui).round_ties_even() as i32,
            (thumb_cx + 22.0 * scale_ui).round_ties_even() as i32,
            (0.5 * full_h as f64 + 148.0 * scale_ui).round_ties_even() as i32,
        ];

        Some(ZoomSliderResult {
            success: true,
            found: true,
            ratio_t,
            rho,
            scale: scale_current,
            match_score: ccorr,
            score: ccorr,
            ccoeff,
            box_coords,
            x_track: thumb_cx,
            y_thumb_global,
            total_span,
        })
    }

    pub fn detect_slider(frame_bgr: ArrayView3<'_, u8>) -> Option<ZoomSliderResult> {
        let (h, w, c) = frame_bgr.dim();
        if h == 0 || w == 0 || c < 3 {
            return None;
        }
        let scale_ui = ui_scale_1440(w, h);
        let inset_px = ultrawide_hud_inset_x_px(w, h);
        let x_start = ((24.0 * scale_ui).floor() as usize).min(w);
        let x_end = ((165.0 * scale_ui + inset_px * 1.25).ceil() as usize).min(w);
        let y_start = (0.5 * h as f64 - 404.0 * scale_ui).max(0.0).floor() as usize;
        let y_end = (0.5 * h as f64 + 260.0 * scale_ui).min(h as f64).ceil() as usize;
        if x_end <= x_start || y_end <= y_start {
            return None;
        }
        let roi = frame_bgr.slice(s![y_start..y_end, x_start..x_end, ..]);
        Self::detect_in_roi(roi, w, h, x_start, y_start)
    }

    pub fn detect_slider_frame(frame: FrameView<'_>) -> Option<ZoomSliderResult> {
        if let Some(bgr) = frame_view_as_bgr_or_bgra(frame) {
            return Self::detect_slider(bgr);
        }
        let bgr = frame_view_to_bgr(frame).ok()?;
        Self::detect_slider(bgr.view())
    }

    /// Computes world-units-per-screen-pixel map scale for arbitrary `(frame_w, frame_h)`
    /// aspects (16:9, 21:9, 32:9, 16:10, 4:3) using Genshin's height-locked M-Map camera
    /// scale (`1440 / frame_h`).
    pub fn get_map_scale_for_dims(
        slider_res: Option<&ZoomSliderResult>,
        map_id: i32,
        _frame_w: usize,
        frame_h: usize,
    ) -> Option<f64> {
        let res = slider_res?;
        if !res.ratio_t.is_finite() {
            return None;
        }
        let t = res.ratio_t.clamp(0.0, 1.0);
        let inv_map = inv_map_scale_1440(frame_h);
        if map_id == 40 {
            let s_40 = (MAP40_SCALE_MID_1440P - MAP40_SCALE_SLOPE_1440P * (t - 0.50))
                .clamp(MAP40_SCALE_MIN_1440P, MAP40_SCALE_MAX_1440P);
            return Some(s_40 * inv_map);
        }
        if map_id == 7 {
            let s_7 = (MAP7_SCALE_MID_1440P - MAP7_SCALE_SLOPE_1440P * (t - 0.50))
                .clamp(MAP7_SCALE_MIN_1440P, MAP7_SCALE_MAX_1440P);
            return Some(s_7 * inv_map);
        }
        if map_id == 37 {
            let s_37 = (MAP37_SCALE_MID_1440P - MAP37_SCALE_SLOPE_1440P * (t - 0.50))
                .clamp(MAP37_SCALE_MIN_1440P, MAP37_SCALE_MAX_1440P);
            return Some(s_37 * inv_map);
        }
        let s_m2 = (SCALE_T0_1440P + (SCALE_T1_1440P - SCALE_T0_1440P) * t) * inv_map;
        Some(s_m2 * map_scale_multiplier(map_id))
    }

    /// 16:9 convenience wrapper; callers that have `frame_h` must prefer [`Self::get_map_scale_for_dims`].
    pub fn get_map_scale(
        slider_res: Option<&ZoomSliderResult>,
        map_id: i32,
        frame_w: usize,
    ) -> Option<f64> {
        let h_16_9 = (frame_w.max(1) * 9).div_ceil(16).max(1);
        Self::get_map_scale_for_dims(slider_res, map_id, frame_w, h_16_9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_map_scale_matches_python_constants() {
        let make_res = |t: f64| ZoomSliderResult {
            success: true,
            found: true,
            ratio_t: t,
            rho: RHO_MIN + t * RHO_SPAN,
            scale: 0.0,
            match_score: 1.0,
            score: 1.0,
            ccoeff: 1.0,
            box_coords: [0; 4],
            x_track: 0.0,
            y_thumb_global: 0.0,
            total_span: 256.0,
        };

        for (t, exp_m2, exp_40, exp_36, exp_999) in [
            (0.0, 1.9242, 1.656, 1.400_817_6, 1.443_15),
            (0.5, 1.1214, 0.919, 0.816_379_2, 0.841_05),
            (1.0, 0.3186, 0.182, 0.231_940_8, 0.238_95),
        ] {
            let r = make_res(t);
            assert!((ZoomSliderDetector::get_map_scale(Some(&r), 2, 2560).unwrap() - exp_m2).abs() < 1e-6);
            assert!((ZoomSliderDetector::get_map_scale(Some(&r), 40, 2560).unwrap() - exp_40).abs() < 1e-6);
            assert!((ZoomSliderDetector::get_map_scale(Some(&r), 36, 2560).unwrap() - exp_36).abs() < 1e-6);
            assert!((ZoomSliderDetector::get_map_scale(Some(&r), 999, 2560).unwrap() - exp_999).abs() < 1e-6);
        }

        // 1080p width scaling (2560 / 1920 = 4/3)
        let r_mid = make_res(0.5);
        let s_1080 = ZoomSliderDetector::get_map_scale(Some(&r_mid), 2, 1920).unwrap();
        assert!((s_1080 - 1.1214 * (2560.0 / 1920.0)).abs() < 1e-6);
        assert!(ZoomSliderDetector::get_map_scale(None, 2, 2560).is_none());
    }

    #[test]
    fn flat_bright_frame_rejected_by_ccoeff_or_ccorr() {
        let flat = Array3::<u8>::from_elem((1440, 2560, 3), 235u8);
        if let Some(res) = ZoomSliderDetector::detect_slider(flat.view()) {
            assert!(res.ccoeff < 0.65, "flat panel ccoeff={}", res.ccoeff);
        }
    }

    #[test]
    fn embedded_template_synthetic_frame_roundtrip() {
        // Place the real embedded 31x31 thumb into a synthetic 2560x1440 dark slider track
        // at t=0.5 (rho = 0.5 -> thumb_cy = 531.5 - 128.0 = 403.5 -> y_start=316, py0=72)
        let mut frame = Array3::<u8>::from_elem((1440, 2560, 3), 30u8);
        let tpl = base_template();
        assert_eq!(tpl.dim(), (31, 31, 3));
        let x0 = 48usize;
        let y_start = (1440.0 * 0.22) as usize; // 316
        let py0 = 72usize;
        let y0 = y_start + py0;
        for dy in 0..31 {
            for dx in 0..31 {
                for ch in 0..3 {
                    frame[[y0 + dy, x0 + dx, ch]] = tpl[[dy, dx, ch]];
                }
            }
        }
        let res = ZoomSliderDetector::detect_slider(frame.view()).expect("detect embedded template");
        assert!(res.match_score > 0.999);
        assert!(res.ccoeff > 0.999);
        assert!((res.y_thumb_global - (y0 as f64 + 15.5)).abs() < 1e-6);
    }

    /// Thumb positions measured on 1080p controller recordings, with the zoom they stand for. The
    /// thumb itself keeps its keyboard size there; only the track is shorter.
    #[test]
    fn controller_slider_is_read_on_its_own_shorter_track() {
        let tpl = crate::ops::resize::resize_u8_hwc(base_template().view(), 23, 23, Interpolation::Area)
            .unwrap();
        for (cy, t) in [(479.5, 1.0), (527.5, 0.60), (599.5, 0.0)] {
            let mut frame = Array3::<u8>::from_elem((1080, 1920, 3), 30u8);
            let (x0, y0) = (96, (cy - 11.5) as usize);
            frame.slice_mut(s![y0..y0 + 23, x0..x0 + 23, ..]).assign(&tpl);
            let res = ZoomSliderDetector::detect_slider(frame.view()).expect("controller slider");
            assert!((res.ratio_t - t).abs() < 0.02, "thumb at {cy}: {} instead of {t}", res.ratio_t);
            assert_eq!(res.hud_scale(1920, 1080), GAMEPAD_HUD_SCALE);
        }
    }

    #[test]
    fn map40_scale_matches_measured_calibration_points() {
        // 7 distinct Map 40 zoom levels @2560x1440 verified via waypoint LSQ & Sobel terrain peaks:
        // (t, measured_scale_1440p)
        let measured = [
            (0.432_292, 1.019_08),
            (0.498_540, 0.922_03),
            (0.531_250, 0.870_70),
            (0.583_333, 0.798_19),
            (0.682_292, 0.647_64),
            (0.744_792, 0.561_67),
            (0.791_667, 0.487_40),
        ];
        for (t, exp_s) in measured {
            let res = ZoomSliderResult {
                success: true,
                found: true,
                ratio_t: t,
                rho: RHO_MIN + t * RHO_SPAN,
                scale: 0.0,
                match_score: 1.0,
                score: 1.0,
                ccoeff: 1.0,
                box_coords: [0; 4],
                x_track: 0.0,
                y_thumb_global: 0.0,
                total_span: 256.0,
            };
            let got = ZoomSliderDetector::get_map_scale(Some(&res), 40, 2560)
                .expect("map 40 scale");
            let rel_err = (got - exp_s).abs() / exp_s;
            assert!(
                rel_err <= 0.01,
                "t={t:.6}: got={got:.5}, expected={exp_s:.5} (rel_err={:.3}%)",
                rel_err * 100.0
            );
        }
    }

    #[test]
    fn map7_scale_matches_measured_calibration_points() {
        // 7 distinct Map 7 (Enkanomiya) zoom levels @2560x1440 verified via waypoint LSQ &
        // full-res Sobel terrain peaks across sess_20261127_210209, 011306, and 082307:
        let measured = [
            (0.276_042, 1.018_19),
            (0.322_917, 0.969_79),
            (0.333_333, 0.961_99),
            (0.432_292, 0.866_56),
            (0.500_000, 0.802_80),
            (0.583_333, 0.721_56),
            (0.682_292, 0.624_75),
        ];
        let make_res = |t: f64| ZoomSliderResult {
            success: true,
            found: true,
            ratio_t: t,
            rho: RHO_MIN + t * RHO_SPAN,
            scale: 0.0,
            match_score: 1.0,
            score: 1.0,
            ccoeff: 1.0,
            box_coords: [0; 4],
            x_track: 0.0,
            y_thumb_global: 0.0,
            total_span: 256.0,
        };
        for (t, exp_s) in measured {
            let res = make_res(t);
            let got = ZoomSliderDetector::get_map_scale(Some(&res), 7, 2560)
                .expect("map 7 scale");
            let rel_err = (got - exp_s).abs() / exp_s;
            assert!(
                rel_err <= 0.005,
                "t={t:.6}: got={got:.5}, expected={exp_s:.5} (rel_err={:.3}%)",
                rel_err * 100.0
            );
        }

        // 1080p width scaling (2560 / 1920 = 4/3) at t=0.5
        let r_mid = make_res(0.5);
        let s_1440 = ZoomSliderDetector::get_map_scale(Some(&r_mid), 7, 2560).unwrap();
        let s_1080 = ZoomSliderDetector::get_map_scale(Some(&r_mid), 7, 1920).unwrap();
        assert!((s_1080 / s_1440 - 2560.0 / 1920.0).abs() < 1e-6);
        let exp_1080 = 0.802_80 * (2560.0 / 1920.0);
        assert!(
            (s_1080 - exp_1080).abs() / exp_1080 <= 0.005,
            "1080p scale mismatch: got={s_1080:.5}, expected={exp_1080:.5}"
        );
    }

    #[test]
    fn map37_scale_matches_measured_calibration_and_max_zoom() {
        let make_res = |t: f64| ZoomSliderResult {
            success: true,
            found: true,
            ratio_t: t,
            rho: RHO_MIN + t * RHO_SPAN,
            scale: 0.0,
            match_score: 1.0,
            score: 1.0,
            ccoeff: 1.0,
            box_coords: [0; 4],
            x_track: 0.0,
            y_thumb_global: 0.0,
            total_span: 256.0,
        };
        let r_meas = make_res(0.257_812_5);
        let s_1080 = ZoomSliderDetector::get_map_scale_for_dims(Some(&r_meas), 37, 1920, 1080)
            .expect("map 37 1080p scale");
        let s_1440 = ZoomSliderDetector::get_map_scale_for_dims(Some(&r_meas), 37, 2560, 1440)
            .expect("map 37 1440p scale");
        assert!(
            (s_1080 - 1.316_00).abs() / 1.316_00 <= 0.005,
            "1080p got={s_1080:.5}, expected ~1.31600"
        );
        assert!(
            (s_1440 - 0.986_6).abs() / 0.986_6 <= 0.005,
            "1440p got={s_1440:.5}, expected ~0.9866"
        );
        let r_max = make_res(1.0);
        let s_max = ZoomSliderDetector::get_map_scale_for_dims(Some(&r_max), 37, 2560, 1440)
            .expect("map 37 max zoom scale");
        assert!((s_max - SCALE_T1_1440P).abs() < 1e-4, "s_max={s_max}");
        let s_uw = ZoomSliderDetector::get_map_scale_for_dims(Some(&r_meas), 37, 3440, 1440)
            .expect("map 37 3440x1440 scale");
        assert!((s_uw - s_1440).abs() < 1e-9);
    }

    #[test]
    fn non_16_9_map_scale_and_slider_roundtrip() {
        let make_res = |t: f64| ZoomSliderResult {
            success: true,
            found: true,
            ratio_t: t,
            rho: RHO_MIN + t * RHO_SPAN,
            scale: 0.0,
            match_score: 1.0,
            score: 1.0,
            ccoeff: 1.0,
            box_coords: [0; 4],
            x_track: 0.0,
            y_thumb_global: 0.0,
            total_span: 256.0,
        };
        let r0 = make_res(1.0);
        let s_1440 = ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 2560, 1440).unwrap();
        let s_21x9_1440 =
            ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 3440, 1440).unwrap();
        let s_32x9_1440 =
            ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 5120, 1440).unwrap();
        assert!((s_21x9_1440 - s_1440).abs() < 1e-9);
        assert!((s_32x9_1440 - s_1440).abs() < 1e-9);

        let s_1080 = ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 1920, 1080).unwrap();
        let s_2560x1080 =
            ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 2560, 1080).unwrap();
        let s_1920x1200 =
            ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 1920, 1200).unwrap();
        let s_1440x900 =
            ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 1440, 900).unwrap();
        assert!((s_2560x1080 - s_1080).abs() < 1e-9);
        assert!((s_1920x1200 - s_1440 * (1440.0 / 1200.0)).abs() < 1e-9);
        assert!((s_1440x900 - s_1440 * (1440.0 / 900.0)).abs() < 1e-9);

        let s_4x3 = ZoomSliderDetector::get_map_scale_for_dims(Some(&r0), 2, 1600, 1200).unwrap();
        assert!((s_4x3 - s_1440 * (1440.0 / 1200.0)).abs() < 1e-9);

        // Synthetic 3440x1440 (21:9 with ultrawide safe inset, t=0.5 -> rho=0.5 -> py0=388)
        let tpl = base_template();
        let mut f_uw = Array3::<u8>::from_elem((1440, 3440, 3), 30u8);
        let x_uw = 48usize + 96usize; // base + ultrawide inset (72 canvas px)
        let y_uw = 316usize + 388usize;
        for dy in 0..31 {
            for dx in 0..31 {
                for ch in 0..3 {
                    f_uw[[y_uw + dy, x_uw + dx, ch]] = tpl[[dy, dx, ch]];
                }
            }
        }
        let res_uw = ZoomSliderDetector::detect_slider(f_uw.view()).expect("21:9 slider");
        assert!((res_uw.scale - 1.1214).abs() < 0.02, "got uw scale={}", res_uw.scale);

        let mut f_1610 = Array3::<u8>::from_elem((1200, 1920, 3), 30u8);
        let tpl_1610 = resize_u8_hwc(tpl.view(), 23, 23, Interpolation::Area).unwrap();
        let x_1610 = 36usize;
        // t=0.5 @ 0.75 scale, MidLeft center = 600: y_thumb_center = 600 + (127.5 - 0.5*256)*0.75 = 599.625 -> top 588 = 297 + 291
        let y_1610 = (0.5 * 1200.0 - 404.0 * 0.75) as usize + 291usize;
        for dy in 0..23 {
            for dx in 0..23 {
                for ch in 0..3 {
                    f_1610[[y_1610 + dy, x_1610 + dx, ch]] = tpl_1610[[dy, dx, ch]];
                }
            }
        }
        let res_1610 = ZoomSliderDetector::detect_slider(f_1610.view()).expect("16:10 slider");
        assert!(
            (res_1610.ratio_t - 0.5).abs() < 0.05,
            "16:10 ratio_t={}",
            res_1610.ratio_t
        );
        assert!(
            (res_1610.scale - 1.1214 * 1.2).abs() < 0.05,
            "16:10 scale={} (expected ~{})",
            res_1610.scale,
            1.1214 * 1.2
        );
    }

    #[test]
    fn fast_masked_diamond_ccorr_ccoeff_matches_two_pass() {
        let cached = get_diamond_template_and_mask(31, 31);
        let (tpl_bgr, mask) = build_diamond_template_and_mask(31, 31);
        let roi = Array3::from_shape_fn((64, 72, 4), |(y, x, c)| {
            ((y * 29 + x * 17 + c * 43) % 256) as u8
        });
        let (fast_c, fast_f) = cached.eval_masked_bgr_ccorr_and_ccoeff(roi.view(), 13, 19);
        let patch = roi.slice(s![13..44, 19..50, 0..3]);
        let (ref_c, ref_f) = masked_bgr_ccorr_and_ccoeff(patch, tpl_bgr.view(), mask.view());
        assert!((fast_c - ref_c).abs() < 1e-12, "ccorr {fast_c} vs {ref_c}");
        assert!((fast_f - ref_f).abs() < 1e-12, "ccoeff {fast_f} vs {ref_f}");
    }
}
