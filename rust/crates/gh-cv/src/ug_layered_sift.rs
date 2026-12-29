//! Pure-Rust Layered Underground SIFT + 6-DOF Affine Geometric Verifier (`ADAPT_IDEA`, clean-room Rust).
//!
//! Provides:
//! 1. Reusable deterministic 6-DOF affine RANSAC ([`estimate_affine_6dof_ransac`]) and
//!    [`AffineTransformCheck`] uniform-scale / north-up geometric validation (shared with
//!    M-Map fallback registration in Wave 2).
//! 2. Lazy, RAM-bounded per-floor quantized `u8` RootSIFT indexing from locally cached
//!    underground overlay PNGs (`UndergroundOverlaySource::get_cached_overlay_bytes`), separating
//!    tight opaque `highlight_rect` from full `crop_rect` and executing Nearby Cascade matching
//!    with full `LockDirection` and `FollowView` (`theta_map_deg = -theta_mm_to_ref`) support.

use crate::global_relocator::SCALE_FACTOR;
use crate::ops::color::bgr_px_to_gray;
use crate::ops::resize::resize_u8;
use crate::ops::sift::{SiftExtractor, quantize_rootsift_u8, to_rootsift};
use crate::ops::{Interpolation, KeyPoint};
use crate::tile_cache::{OverlayBounds, compose_underground_local_to_surface};
use gh_core::multimap::{FloorOverlayMeta, FloorOverlayRecord, MultimapDb};
use gh_core::traits::UndergroundOverlaySource;
use image::{ImageReader, Limits};
use ndarray::Array2;
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::thread::JoinHandle;

/// Minimum affine RANSAC inliers required for nearby underground cascade matches.
pub const UG_MIN_NEARBY_INLIERS: usize = 8;
/// Minimum affine RANSAC inliers required for global underground floor matches.
pub const UG_MIN_GLOBAL_INLIERS: usize = 12;
/// Maximum allowed relative scale anisotropy and axis non-orthogonality (`|sx-sy|/max` and `|cos|`).
pub const UG_SCALE_TOLERANCE: f64 = 0.10;
/// Lower bound on normalized minimap-to-world layer scale (`~115w` city zoom).
pub const UG_MIN_LAYER_SCALE: f64 = 0.90;
/// Upper bound on normalized minimap-to-world layer scale (`~422w` open-world zoom).
pub const UG_MAX_LAYER_SCALE: f64 = 3.30;
/// Expansion padding (in world units) applied to `highlight_rect` during Stage 3 nearby search.
pub const UG_NEARBY_HIGHLIGHT_PAD_W: f64 = 100.0;
/// Lowe's second-nearest-neighbor ratio threshold for quantized RootSIFT matching.
pub const UG_LOWE_RATIO: f32 = 0.78;
/// Maximum allowed rotation magnitude (degrees) in `LockDirection` (north-up) mode.
pub const UG_MAX_NORTH_UP_ROT_DEG: f64 = 10.0;
/// Default memory ceiling (24 MiB) for lazily cached underground floor feature sets.
pub const DEFAULT_UG_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;

const OPAQUE_ALPHA_MIN: u8 = 24;
const MAX_OVERLAY_DIM: u32 = 4096;
const MAX_OVERLAY_PIXELS: u64 = 4096 * 4096;
/// 64 MiB RGBA pixel budget plus 8 MiB bounded scratch headroom for PNG inflate/row buffers.
const MAX_OVERLAY_ALLOC_BYTES: u64 = MAX_OVERLAY_PIXELS * 4 + 8 * 1024 * 1024;
const CANONICAL_MM_REF_PX: f64 = 128.0;
const BASE_REPROJ_THRESH_W: f64 = 8.0;
const RANSAC_MAX_ITERS: usize = 1000;
const RANSAC_CONFIDENCE: f64 = 0.995;

#[inline]
fn wrap_deg_180(deg: f64) -> f64 {
    ((deg + 180.0).rem_euclid(360.0)) - 180.0
}

#[inline]
fn minimap_span_scale(map_id: i32) -> f64 {
    match map_id {
        // Frost Moon: 210w outdoors / 105w underground vs Teyvat 363w / 182w.
        40 => 0.577,
        _ => 1.0,
    }
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Fitted 2D 6-DOF affine transform `dst = axis_x * src.x + axis_y * src.y + (center_x, center_y)`.
///
/// When `src_pts` are centered at `(0, 0)`, `(center_x, center_y)` directly gives the mapped
/// query center; for uncentered coordinates, use [`AffineTransformCheck::transform_point`].
/// `rotation_deg` is `atan2(axis_x.1, axis_x.0)` in `(-180, 180]` (`theta_src_to_dst`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AffineTransformCheck {
    pub center_x: f64,
    pub center_y: f64,
    pub axis_x: (f64, f64),
    pub axis_y: (f64, f64),
    pub scale: f64,
    pub rotation_deg: f64,
    pub inlier_count: usize,
}

impl AffineTransformCheck {
    /// Applies the fitted affine transform to `(x, y)`.
    #[inline]
    pub fn transform_point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.axis_x.0 * x + self.axis_y.0 * y + self.center_x,
            self.axis_x.1 * x + self.axis_y.1 * y + self.center_y,
        )
    }

    /// Validates that the 2×2 linear part is a positive-orientation uniform-scale rotation
    /// within relative scale & orthogonality tolerance `tol` (rejects shear, anisotropy, mirrors).
    pub fn is_uniform_scale(&self, tol: f64) -> bool {
        if !tol.is_finite()
            || tol < 0.0
            || !self.center_x.is_finite()
            || !self.center_y.is_finite()
            || !self.axis_x.0.is_finite()
            || !self.axis_x.1.is_finite()
            || !self.axis_y.0.is_finite()
            || !self.axis_y.1.is_finite()
            || !self.scale.is_finite()
            || !self.rotation_deg.is_finite()
        {
            return false;
        }
        let sx = self.axis_x.0.hypot(self.axis_x.1);
        let sy = self.axis_y.0.hypot(self.axis_y.1);
        if sx <= 1e-9 || sy <= 1e-9 {
            return false;
        }
        let max_s = sx.max(sy);
        if (sx - sy).abs() / max_s > tol {
            return false;
        }
        let dot = self.axis_x.0 * self.axis_y.0 + self.axis_x.1 * self.axis_y.1;
        if dot.abs() / (sx * sy) > tol {
            return false;
        }
        let det = self.axis_x.0 * self.axis_y.1 - self.axis_x.1 * self.axis_y.0;
        det > 0.0
    }

    /// Validates uniform positive-orientation scale AND north-up rotation within `max_rot_deg`.
    pub fn is_north_up_uniform(&self, tol: f64, max_rot_deg: f64) -> bool {
        max_rot_deg.is_finite()
            && max_rot_deg >= 0.0
            && self.is_uniform_scale(tol)
            && self.rotation_deg.abs() <= max_rot_deg
    }
}

#[inline]
fn fit_affine_3pt(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    q0: [f64; 2],
    q1: [f64; 2],
    q2: [f64; 2],
) -> Option<[f64; 6]> {
    let dx1 = p1[0] - p0[0];
    let dy1 = p1[1] - p0[1];
    let dx2 = p2[0] - p0[0];
    let dy2 = p2[1] - p0[1];
    let det = dx1 * dy2 - dx2 * dy1;
    if !det.is_finite() || det.abs() < 1e-8 {
        return None;
    }
    let inv_det = 1.0 / det;
    let du1 = q1[0] - q0[0];
    let du2 = q2[0] - q0[0];
    let dv1 = q1[1] - q0[1];
    let dv2 = q2[1] - q0[1];

    let a = (du1 * dy2 - du2 * dy1) * inv_det;
    let b = (dx1 * du2 - dx2 * du1) * inv_det;
    let tx = q0[0] - a * p0[0] - b * p0[1];

    let c = (dv1 * dy2 - dv2 * dy1) * inv_det;
    let d = (dx1 * dv2 - dx2 * dv1) * inv_det;
    let ty = q0[1] - c * p0[0] - d * p0[1];

    let m = [a, b, tx, c, d, ty];
    if m.iter().all(|v| v.is_finite()) {
        Some(m)
    } else {
        None
    }
}

#[inline]
fn affine_err_sq(p: [f64; 2], q: [f64; 2], m: &[f64; 6]) -> f64 {
    let ex = m[0] * p[0] + m[1] * p[1] + m[2] - q[0];
    let ey = m[3] * p[0] + m[4] * p[1] + m[5] - q[1];
    ex * ex + ey * ey
}

#[inline]
fn score_affine(
    src: &[[f64; 2]],
    dst: &[[f64; 2]],
    m: &[f64; 6],
    thresh_sq: f64,
) -> (usize, f64) {
    let mut cnt = 0usize;
    let mut err_sum = 0.0f64;
    for (p, q) in src.iter().zip(dst.iter()) {
        let e2 = affine_err_sq(*p, *q, m);
        if e2 <= thresh_sq {
            cnt += 1;
            err_sum += e2;
        } else {
            err_sum += thresh_sq;
        }
    }
    (cnt, err_sum)
}

fn fit_affine_lsq(
    src: &[[f64; 2]],
    dst: &[[f64; 2]],
    indices: &[usize],
) -> Option<[f64; 6]> {
    if indices.len() < 3 {
        return None;
    }
    let k = indices.len() as f64;
    let mut mx = 0.0f64;
    let mut my = 0.0f64;
    let mut mu = 0.0f64;
    let mut mv = 0.0f64;
    for &i in indices {
        mx += src[i][0];
        my += src[i][1];
        mu += dst[i][0];
        mv += dst[i][1];
    }
    mx /= k;
    my /= k;
    mu /= k;
    mv /= k;

    let mut sxx = 0.0f64;
    let mut sxy = 0.0f64;
    let mut syy = 0.0f64;
    let mut sxu = 0.0f64;
    let mut syu = 0.0f64;
    let mut sxv = 0.0f64;
    let mut syv = 0.0f64;
    for &i in indices {
        let dx = src[i][0] - mx;
        let dy = src[i][1] - my;
        let du = dst[i][0] - mu;
        let dv = dst[i][1] - mv;
        sxx += dx * dx;
        sxy += dx * dy;
        syy += dy * dy;
        sxu += dx * du;
        syu += dy * du;
        sxv += dx * dv;
        syv += dy * dv;
    }
    let det = sxx * syy - sxy * sxy;
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    let inv_det = 1.0 / det;
    let a = (syy * sxu - sxy * syu) * inv_det;
    let b = (sxx * syu - sxy * sxu) * inv_det;
    let c = (syy * sxv - sxy * syv) * inv_det;
    let d = (sxx * syv - sxy * sxv) * inv_det;
    let tx = mu - a * mx - b * my;
    let ty = mv - c * mx - d * my;

    let m = [a, b, tx, c, d, ty];
    if m.iter().all(|v| v.is_finite()) {
        Some(m)
    } else {
        None
    }
}

fn affine_matrix_to_check(m: [f64; 6], inlier_count: usize) -> Option<AffineTransformCheck> {
    if !m.iter().all(|v| v.is_finite()) {
        return None;
    }
    let axis_x = (m[0], m[3]);
    let axis_y = (m[1], m[4]);
    let sx = axis_x.0.hypot(axis_x.1);
    let sy = axis_y.0.hypot(axis_y.1);
    let scale = 0.5 * (sx + sy);
    let rotation_deg = wrap_deg_180(axis_x.1.atan2(axis_x.0).to_degrees());
    Some(AffineTransformCheck {
        center_x: m[2],
        center_y: m[5],
        axis_x,
        axis_y,
        scale,
        rotation_deg,
        inlier_count,
    })
}

/// Deterministic seeded 6-DOF affine RANSAC (`[[a, b, tx], [c, d, ty]]`) with centered
/// least-squares refit over inliers.
pub fn estimate_affine_6dof_ransac(
    src_pts: &[[f64; 2]],
    dst_pts: &[[f64; 2]],
    reproj_thresh: f64,
    max_iters: usize,
    seed: u64,
) -> Option<AffineTransformCheck> {
    let n = src_pts.len();
    if n < 3
        || dst_pts.len() != n
        || !reproj_thresh.is_finite()
        || reproj_thresh <= 0.0
        || max_iters == 0
    {
        return None;
    }
    let thresh_sq = reproj_thresh * reproj_thresh;

    if n == 3 {
        let model = fit_affine_3pt(
            src_pts[0], src_pts[1], src_pts[2], dst_pts[0], dst_pts[1], dst_pts[2],
        )?;
        let (cnt, _) = score_affine(src_pts, dst_pts, &model, thresh_sq);
        return if cnt >= 3 {
            affine_matrix_to_check(model, cnt)
        } else {
            None
        };
    }

    let log_one_minus_conf = (1.0 - RANSAC_CONFIDENCE).ln();
    let mut rng_state = seed ^ (n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut best_model = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut best_count = 0usize;
    let mut best_err_sum = f64::INFINITY;
    let mut niters = max_iters;

    for iter in 0..max_iters {
        if iter >= niters {
            break;
        }
        let i0 = (splitmix64(&mut rng_state) as usize) % n;
        let mut i1 = (splitmix64(&mut rng_state) as usize) % (n - 1);
        if i1 >= i0 {
            i1 += 1;
        }
        let mut i2 = (splitmix64(&mut rng_state) as usize) % (n - 2);
        let (lo, hi) = if i0 < i1 { (i0, i1) } else { (i1, i0) };
        if i2 >= lo {
            i2 += 1;
        }
        if i2 >= hi {
            i2 += 1;
        }

        let Some(model) = fit_affine_3pt(
            src_pts[i0],
            src_pts[i1],
            src_pts[i2],
            dst_pts[i0],
            dst_pts[i1],
            dst_pts[i2],
        ) else {
            continue;
        };

        let (cnt, err_sum) = score_affine(src_pts, dst_pts, &model, thresh_sq);
        if cnt > best_count || (cnt == best_count && err_sum < best_err_sum) {
            best_count = cnt;
            best_err_sum = err_sum;
            best_model = model;

            let inlier_ratio = (cnt as f64) / (n as f64);
            let p_good = inlier_ratio.powi(3);
            if p_good >= 1.0 - 1e-12 {
                niters = iter + 1;
            } else if p_good > 1e-12 {
                let est = (log_one_minus_conf / (1.0 - p_good).ln()).ceil();
                if est.is_finite() && est >= 1.0 {
                    niters = niters.min(est as usize);
                }
            }
        }
    }

    if best_count < 3 {
        return None;
    }

    // Two centered LSQ polish passes over inliers.
    let mut cur_model = best_model;
    let mut cur_count = best_count;
    let mut cur_err = best_err_sum;
    let mut inliers = Vec::with_capacity(n);
    for _ in 0..2 {
        inliers.clear();
        for i in 0..n {
            if affine_err_sq(src_pts[i], dst_pts[i], &cur_model) <= thresh_sq {
                inliers.push(i);
            }
        }
        if inliers.len() < 3 {
            break;
        }
        if let Some(refit) = fit_affine_lsq(src_pts, dst_pts, &inliers) {
            let (rcnt, rerr) = score_affine(src_pts, dst_pts, &refit, thresh_sq);
            if rcnt > cur_count || (rcnt == cur_count && rerr <= cur_err) {
                cur_model = refit;
                cur_count = rcnt;
                cur_err = rerr;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if cur_count < 3 {
        return None;
    }
    affine_matrix_to_check(cur_model, cur_count)
}

/// Extracted quantized `u8` RootSIFT features and world-space rectangles for one underground floor.
#[derive(Debug, Clone)]
pub struct UgFloorLayerFeatures {
    pub map_id: i32,
    pub group_id: i64,
    pub floor_id: i64,
    /// Tight world-space bbox `[min_x, min_y, max_x, max_y]` of opaque (`alpha >= 24`) pixels.
    pub highlight_rect: [f64; 4],
    /// Full world-space bbox `[min_x, min_y, max_x, max_y]` of the overlay image.
    pub crop_rect: [f64; 4],
    pub px_per_unit: f64,
    pub pts_world: Vec<[f32; 2]>,
    pub des_u8: Vec<[u8; 128]>,
}

impl UgFloorLayerFeatures {
    /// Approximate heap footprint in bytes for LRU cache budgeting.
    pub fn approx_ram_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.pts_world.len() * std::mem::size_of::<[f32; 2]>()
            + self.des_u8.len() * std::mem::size_of::<[u8; 128]>()
    }
}

/// Successful layered underground SIFT match with Follow-View rotation (`-theta_mm_to_ref`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UgLayeredMatch {
    pub map_id: i32,
    pub group_id: i64,
    pub floor_id: i64,
    pub world_x: f64,
    pub world_y: f64,
    pub rotation_deg: f64,
    pub layer_scale: f64,
    pub inliers: usize,
}

#[inline]
fn point_in_rect(x: f64, y: f64, rect: [f64; 4], pad: f64) -> bool {
    x >= rect[0] - pad && x <= rect[2] + pad && y >= rect[1] - pad && y <= rect[3] + pad
}

#[inline]
fn map_local_px_to_world(m: &[[f64; 3]; 3], u: f64, v: f64) -> (f64, f64) {
    (
        m[0][0] * u + m[0][1] * v + m[0][2],
        m[1][0] * u + m[1][1] * v + m[1][2],
    )
}

/// Decodes a cached underground overlay PNG (enforcing `<= 4096×4096` decompression-bomb guard),
/// computes tight opaque `highlight_rect` vs full `crop_rect` honoring `OverlayBounds` /
/// `reflect_y`, and extracts quantized `u8` RootSIFT features strictly on opaque pixels.
pub fn build_floor_features_from_png(
    map_id: i32,
    group_id: i64,
    floor_id: i64,
    overlay_meta: &FloorOverlayMeta,
    png_bytes: &[u8],
) -> Option<UgFloorLayerFeatures> {
    if png_bytes.is_empty() {
        return None;
    }

    // 1. Bounded header dimension inspection before full pixel decode (decompression-bomb guard).
    let dim_reader = ImageReader::new(Cursor::new(png_bytes))
        .with_guessed_format()
        .ok()?;
    let (w_u32, h_u32) = dim_reader.into_dimensions().ok()?;
    if w_u32 == 0
        || h_u32 == 0
        || w_u32 > MAX_OVERLAY_DIM
        || h_u32 > MAX_OVERLAY_DIM
        || (w_u32 as u64).saturating_mul(h_u32 as u64) > MAX_OVERLAY_PIXELS
    {
        return None;
    }

    let mut reader = ImageReader::new(Cursor::new(png_bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_OVERLAY_DIM);
    limits.max_image_height = Some(MAX_OVERLAY_DIM);
    limits.max_alloc = Some(MAX_OVERLAY_ALLOC_BYTES);
    reader.limits(limits);
    let dyn_img = reader.decode().ok()?;

    let dec_w = dyn_img.width();
    let dec_h = dyn_img.height();
    if dec_w == 0
        || dec_h == 0
        || dec_w > MAX_OVERLAY_DIM
        || dec_h > MAX_OVERLAY_DIM
        || (dec_w as u64).saturating_mul(dec_h as u64) > MAX_OVERLAY_PIXELS
    {
        return None;
    }
    let orig_w = dec_w as usize;
    let orig_h = dec_h as usize;
    if orig_w < 8 || orig_h < 8 {
        return None;
    }

    // 2. Compute exact pixel-to-surface world transform honoring directional l_y > r_y & reflect_y.
    let bounds = OverlayBounds::from_floor_overlay_meta(overlay_meta);
    let (local_to_surface, _) =
        compose_underground_local_to_surface(&bounds, orig_w, orig_h, None, 0.0, None).ok()?;

    let span_x = (bounds.rx - bounds.lx).abs();
    let span_y = (bounds.ry - bounds.ly).abs();
    if !span_x.is_finite() || !span_y.is_finite() || span_x < 1e-6 || span_y < 1e-6 {
        return None;
    }
    let px_per_unit = 0.5 * (orig_w as f64 / span_x + orig_h as f64 / span_y);
    if !px_per_unit.is_finite() || px_per_unit <= 0.0 {
        return None;
    }

    // Full overlay crop_rect in world coords from outer pixel corners [-0.5, w - 0.5].
    let (c0x, c0y) = map_local_px_to_world(&local_to_surface, -0.5, -0.5);
    let (c1x, c1y) = map_local_px_to_world(
        &local_to_surface,
        orig_w as f64 - 0.5,
        orig_h as f64 - 0.5,
    );
    let crop_rect = [c0x.min(c1x), c0y.min(c1y), c0x.max(c1x), c0y.max(c1y)];
    if !crop_rect.iter().all(|v| v.is_finite()) {
        return None;
    }

    // 3. Extract grayscale + opaque alpha mask (alpha >= 24) and tight opaque pixel bbox.
    let mut gray = Array2::<u8>::zeros((orig_h, orig_w));
    let mut mask = Array2::<u8>::zeros((orig_h, orig_w));
    let g_s = gray.as_slice_mut()?;
    let m_s = mask.as_slice_mut()?;

    let mut min_ox = orig_w;
    let mut max_ox = 0usize;
    let mut min_oy = orig_h;
    let mut max_oy = 0usize;
    let mut any_opaque = false;

    if dyn_img.color().has_alpha() {
        let rgba = dyn_img.to_rgba8();
        let raw = rgba.as_raw();
        let expected_rgba = orig_w.checked_mul(orig_h)?.checked_mul(4)?;
        if raw.len() != expected_rgba {
            return None;
        }
        for y in 0..orig_h {
            let row_off = y * orig_w;
            for x in 0..orig_w {
                let idx = row_off + x;
                let off = idx * 4;
                let a = raw[off + 3];
                if a >= OPAQUE_ALPHA_MIN {
                    g_s[idx] = bgr_px_to_gray(raw[off + 2], raw[off + 1], raw[off]);
                    m_s[idx] = 255;
                    any_opaque = true;
                    if x < min_ox {
                        min_ox = x;
                    }
                    if x > max_ox {
                        max_ox = x;
                    }
                    if y < min_oy {
                        min_oy = y;
                    }
                    if y > max_oy {
                        max_oy = y;
                    }
                }
            }
        }
    } else {
        let luma = dyn_img.to_luma8();
        let raw_luma = luma.as_raw();
        let expected_luma = orig_w.checked_mul(orig_h)?;
        if raw_luma.len() != expected_luma {
            return None;
        }
        g_s.copy_from_slice(raw_luma);
        m_s.fill(255);
        any_opaque = true;
        min_ox = 0;
        max_ox = orig_w - 1;
        min_oy = 0;
        max_oy = orig_h - 1;
    }

    if !any_opaque {
        return None;
    }

    let (h0x, h0y) =
        map_local_px_to_world(&local_to_surface, min_ox as f64 - 0.5, min_oy as f64 - 0.5);
    let (h1x, h1y) =
        map_local_px_to_world(&local_to_surface, max_ox as f64 + 0.5, max_oy as f64 + 0.5);
    let highlight_rect = [h0x.min(h1x), h0y.min(h1y), h0x.max(h1x), h0y.max(h1y)];
    if !highlight_rect.iter().all(|v| v.is_finite()) {
        return None;
    }

    // 4. Normalize ultra-high-DPI overlays (e.g. 4000px PNGs with 4..11 px/w) before SIFT so
    //    feature extraction stays fast, compact in RAM, and within minimap SIFT scale range.
    let (work_gray, work_mask, scale_x, scale_y) =
        if px_per_unit > 2.0 && orig_w.max(orig_h) > 1024 {
            let ds = (2.0 / px_per_unit).min(1024.0 / orig_w.max(orig_h) as f64);
            let ww = ((orig_w as f64 * ds).round() as usize).clamp(64, orig_w);
            let wh = ((orig_h as f64 * ds).round() as usize).clamp(64, orig_h);
            let wg = resize_u8(gray.view(), ww, wh, Interpolation::Area).ok()?;
            let mut wm = resize_u8(mask.view(), ww, wh, Interpolation::Area).ok()?;
            for v in wm.iter_mut() {
                *v = if *v >= OPAQUE_ALPHA_MIN { 255 } else { 0 };
            }
            (wg, wm, orig_w as f64 / ww as f64, orig_h as f64 / wh as f64)
        } else {
            (gray, mask, 1.0, 1.0)
        };

    // 5. Extract RootSIFT strictly on opaque pixels, quantize to u8, and project to world coords.
    let extractor = SiftExtractor::new(0, 0.011, 15.0);
    let (kps, des) = extractor
        .detect_and_compute(work_gray.view(), Some(work_mask.view()))
        .ok()?;
    let (wh, ww) = work_mask.dim();
    let mut pts_world = Vec::with_capacity(kps.len());
    let mut des_u8 = Vec::with_capacity(kps.len());

    for (kp, d) in kps.iter().zip(des.iter()) {
        let ix = kp.x.round() as isize;
        let iy = kp.y.round() as isize;
        if ix < 0 || iy < 0 || ix >= ww as isize || iy >= wh as isize {
            continue;
        }
        if work_mask[[iy as usize, ix as usize]] == 0 {
            continue;
        }
        let orig_u = (kp.x as f64 + 0.5) * scale_x - 0.5;
        let orig_v = (kp.y as f64 + 0.5) * scale_y - 0.5;
        let (wx, wy) = map_local_px_to_world(&local_to_surface, orig_u, orig_v);
        if !wx.is_finite() || !wy.is_finite() {
            continue;
        }
        let rdes = to_rootsift(d);
        des_u8.push(quantize_rootsift_u8(&rdes, SCALE_FACTOR));
        pts_world.push([wx as f32, wy as f32]);
    }

    Some(UgFloorLayerFeatures {
        map_id,
        group_id,
        floor_id,
        highlight_rect,
        crop_rect,
        px_per_unit,
        pts_world,
        des_u8,
    })
}

/// Squared distance, or some value `>= limit` as soon as it is certain to reach `limit` (the running
/// sums never decrease).
#[inline]
fn l2_sq_128_f32_u8(q: &[f32; 128], t: &[u8; 128], limit: f32) -> f32 {
    let mut s = [0.0f32; 4];
    for (q, t) in q.as_chunks::<32>().0.iter().zip(t.as_chunks::<32>().0) {
        for (q, t) in q.as_chunks::<4>().0.iter().zip(t.as_chunks::<4>().0) {
            for i in 0..4 {
                let d = q[i] - t[i] as f32;
                s[i] += d * d;
            }
        }
        if (s[0] + s[1]) + (s[2] + s[3]) >= limit {
            break;
        }
    }
    (s[0] + s[1]) + (s[2] + s[3])
}

/// Converts query descriptors (either RootSIFT L2≈1 or raw SIFT L2≈512) into `SCALE_FACTOR`-scaled
/// RootSIFT space for zero-dequantization matching against `des_u8`.
fn prepare_scaled_query_descriptors(mm_des_f32: &[[f32; 128]]) -> Vec<[f32; 128]> {
    mm_des_f32
        .iter()
        .map(|d| {
            let l2_sq: f32 = d.iter().map(|&v| v * v).sum();
            let rdes = if l2_sq > 100.0 { to_rootsift(d) } else { *d };
            let mut scaled = [0.0f32; 128];
            for (dst, &v) in scaled.iter_mut().zip(rdes.iter()) {
                *dst = v * SCALE_FACTOR;
            }
            scaled
        })
        .collect()
}

/// Fast brute-force L2 2-NN + Lowe ratio filter directly between scaled `f32` queries and `u8`
/// floor descriptors, returning `(query_idx, train_idx)` pairs.
fn match_scaled_queries_to_u8(
    q_scaled: &[[f32; 128]],
    train_u8: &[[u8; 128]],
    ratio: f32,
) -> Vec<(usize, usize)> {
    if q_scaled.is_empty() || train_u8.len() < 2 {
        return Vec::new();
    }
    let ratio_sq = ratio * ratio;

    let match_one = |qi: usize, q: &[f32; 128]| -> Option<(usize, usize)> {
        let mut b0_d2 = f32::INFINITY;
        let mut b0_idx = 0usize;
        let mut b1_d2 = f32::INFINITY;
        for (ti, t) in train_u8.iter().enumerate() {
            let d2 = l2_sq_128_f32_u8(q, t, b1_d2);
            if d2 < b0_d2 {
                b1_d2 = b0_d2;
                b0_d2 = d2;
                b0_idx = ti;
            } else if d2 < b1_d2 {
                b1_d2 = d2;
            }
        }
        if b1_d2 > 1e-6 && b0_d2 < ratio_sq * b1_d2 {
            Some((qi, b0_idx))
        } else {
            None
        }
    };

    if q_scaled.len().saturating_mul(train_u8.len()) >= 100_000 {
        q_scaled
            .par_iter()
            .enumerate()
            .filter_map(|(qi, q)| match_one(qi, q))
            .collect()
    } else {
        q_scaled
            .iter()
            .enumerate()
            .filter_map(|(qi, q)| match_one(qi, q))
            .collect()
    }
}

fn match_floor_features(
    floor: &UgFloorLayerFeatures,
    mm_kps: &[KeyPoint],
    q_scaled: &[[f32; 128]],
    mm_size_px: usize,
    min_inliers: usize,
    allow_rotation: bool,
) -> Option<UgLayeredMatch> {
    if floor.des_u8.len() < min_inliers || q_scaled.len() < min_inliers || mm_size_px < 16 {
        return None;
    }

    let good = match_scaled_queries_to_u8(q_scaled, &floor.des_u8, UG_LOWE_RATIO);
    if good.len() < min_inliers {
        return None;
    }

    let half_c = (mm_size_px - 1) as f64 * 0.5;
    let mut src_pts = Vec::with_capacity(good.len());
    let mut dst_pts = Vec::with_capacity(good.len());
    for (qi, ti) in good {
        let kp = mm_kps[qi];
        let pt = floor.pts_world[ti];
        src_pts.push([kp.x as f64 - half_c, kp.y as f64 - half_c]);
        dst_pts.push([pt[0] as f64, pt[1] as f64]);
    }

    let span_scale = minimap_span_scale(floor.map_id);
    let reproj_thresh = BASE_REPROJ_THRESH_W * span_scale;
    let seed = (floor.map_id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (floor.group_id as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ (floor.floor_id as u64).wrapping_mul(0x94d0_49bb_1331_11eb)
        ^ (src_pts.len() as u64);

    let affine =
        estimate_affine_6dof_ransac(&src_pts, &dst_pts, reproj_thresh, RANSAC_MAX_ITERS, seed)?;
    if affine.inlier_count < min_inliers {
        return None;
    }

    let geom_ok = if allow_rotation {
        affine.is_uniform_scale(UG_SCALE_TOLERANCE)
    } else {
        affine.is_north_up_uniform(UG_SCALE_TOLERANCE, UG_MAX_NORTH_UP_ROT_DEG)
    };
    if !geom_ok {
        return None;
    }

    let span_w = affine.scale * (mm_size_px as f64);
    let layer_scale = (span_w / span_scale) / CANONICAL_MM_REF_PX;
    if !(UG_MIN_LAYER_SCALE..=UG_MAX_LAYER_SCALE).contains(&layer_scale) {
        return None;
    }

    if !point_in_rect(affine.center_x, affine.center_y, floor.crop_rect, 0.0) {
        return None;
    }

    // Follow-View convention shared with `minimap_tracker`: `theta_map_deg = -theta_mm_to_ref`.
    let rotation_deg = wrap_deg_180(-affine.rotation_deg);

    Some(UgLayeredMatch {
        map_id: floor.map_id,
        group_id: floor.group_id,
        floor_id: floor.floor_id,
        world_x: affine.center_x,
        world_y: affine.center_y,
        rotation_deg,
        layer_scale,
        inliers: affine.inlier_count,
    })
}

fn coarse_record_contains(rec: &FloorOverlayRecord, wx: f64, wy: f64, pad: f64) -> bool {
    let bounds = OverlayBounds::from_floor_overlay_meta(&rec.overlay);
    let min_x = bounds.lx.min(bounds.rx);
    let max_x = bounds.lx.max(bounds.rx);
    if wx < min_x - pad || wx > max_x + pad {
        return false;
    }
    let min_y_raw = bounds.ly.min(bounds.ry);
    let max_y_raw = bounds.ly.max(bounds.ry);
    let (min_y, max_y) = if bounds.reflect_y_hint == Some(true) {
        (-max_y_raw, -min_y_raw)
    } else {
        (min_y_raw, max_y_raw)
    };
    wy >= min_y - pad && wy <= max_y + pad
}

type FloorKey = (i32, i64, i64);

fn cached_floor_png(source: &dyn UndergroundOverlaySource, (map_id, gid, fid): FloorKey) -> Option<Vec<u8>> {
    source
        .get_cached_overlay_bytes(map_id, &format!("{gid}:{fid}"))
        .or_else(|| source.get_cached_overlay_bytes(map_id, &fid.to_string()))
}

struct CachedFloorEntry {
    features: Arc<UgFloorLayerFeatures>,
    ram_bytes: usize,
    last_used: u64,
}

/// Memory-bounded lazy LRU cache of per-floor underground RootSIFT features (`<= 24 MiB` default).
pub struct UgLayeredSiftCache {
    max_ram_bytes: usize,
    ram_bytes: usize,
    tick: u64,
    entries: HashMap<FloorKey, CachedFloorEntry>,
    /// See [`Self::set_background`].
    background: bool,
    building: Option<JoinHandle<Vec<BuiltFloor>>>,
    /// Floors of the last background build that no search has used yet.
    built: HashMap<FloorKey, Option<UgFloorLayerFeatures>>,
}

type BuiltFloor = (FloorKey, Option<UgFloorLayerFeatures>);

impl Default for UgLayeredSiftCache {
    fn default() -> Self {
        Self::new(DEFAULT_UG_CACHE_MAX_BYTES)
    }
}

impl UgLayeredSiftCache {
    pub fn new(max_ram_bytes: usize) -> Self {
        Self {
            max_ram_bytes: max_ram_bytes.max(1024 * 1024),
            ram_bytes: 0,
            tick: 0,
            entries: HashMap::new(),
            background: false,
            building: None,
            built: HashMap::new(),
        }
    }

    /// Building a floor takes from a few milliseconds to over a second. In the background, a search
    /// that lacks floors finds nothing until they are built ([`Self::is_building`]) instead of
    /// holding up its caller.
    pub fn set_background(&mut self, on: bool) {
        self.background = on;
    }

    /// Whether floors are being built right now. The next search after that has them.
    pub fn is_building(&mut self) -> bool {
        if let Some(job) = self.building.take_if(|job| job.is_finished()) {
            self.built = job.join().unwrap_or_default().into_iter().collect();
        }
        self.building.is_some()
    }

    /// Starts building the floors of `group_id` ahead of a search there (background mode only).
    pub fn prepare_group(
        &mut self,
        map_id: i32,
        group_id: i64,
        db: &MultimapDb,
        overlay_source: &dyn UndergroundOverlaySource,
    ) {
        if !self.background || self.is_building() {
            return;
        }
        let all_records = db.floor_overlays_for_map(map_id);
        let floors: Vec<_> = all_records.iter().filter(|r| i64::from(r.group_id) == group_id).collect();
        self.floors_ready(map_id, &floors, overlay_source);
    }

    /// `false` when floors are missing and a background build of them has just started.
    fn floors_ready(
        &mut self,
        map_id: i32,
        floors: &[&FloorOverlayRecord],
        overlay_source: &dyn UndergroundOverlaySource,
    ) -> bool {
        if !self.background {
            return true;
        }
        let missing: Vec<_> = floors
            .iter()
            .map(|r| ((map_id, i64::from(r.group_id), i64::from(r.floor_id)), r))
            .filter(|(key, _)| !self.entries.contains_key(key) && !self.built.contains_key(key))
            .filter_map(|(key, r)| Some((key, r.overlay.clone(), cached_floor_png(overlay_source, key)?)))
            .collect();
        if missing.is_empty() {
            return true;
        }
        let threads = (rayon::current_num_threads() / 2).max(1);
        let job = std::thread::Builder::new().name("gh-ug-floors".to_owned()).spawn(move || {
            gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest);
            let build = || {
                missing
                    .into_iter()
                    .map(|(key, meta, png)| (key, build_floor_features_from_png(key.0, key.1, key.2, &meta, &png)))
                    .collect()
            };
            // Not in the shared pool: the tracker's short jobs would queue behind these long ones.
            match rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .start_handler(|_| gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest))
                .build()
            {
                Ok(pool) => pool.install(build),
                Err(_) => build(),
            }
        });
        self.building = job.ok();
        // Without a thread the search builds them itself.
        self.building.is_none()
    }

    /// Pretends floors are being built until the returned sender is dropped.
    #[cfg(test)]
    pub(crate) fn hold_building(&mut self) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.building = Some(std::thread::spawn(move || {
            let _ = rx.recv();
            Vec::new()
        }));
        tx
    }

    #[cfg(test)]
    pub(crate) fn has_started_building(&self) -> bool {
        self.building.is_some() || !self.built.is_empty()
    }

    pub fn cached_floor_count(&self) -> usize {
        self.entries.len()
    }

    pub fn approx_ram_bytes(&self) -> usize {
        self.ram_bytes
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.ram_bytes = 0;
        self.building = None;
        self.built.clear();
    }

    /// Directly inserts prebuilt floor features into the bounded LRU cache.
    pub fn insert_floor_features(&mut self, features: UgFloorLayerFeatures) {
        let key = (features.map_id, features.group_id, features.floor_id);
        let ram = features.approx_ram_bytes();
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;
        if let Some(prev) = self.entries.remove(&key) {
            self.ram_bytes = self.ram_bytes.saturating_sub(prev.ram_bytes);
        }
        self.entries.insert(
            key,
            CachedFloorEntry {
                features: Arc::new(features),
                ram_bytes: ram,
                last_used: now,
            },
        );
        self.ram_bytes = self.ram_bytes.saturating_add(ram);
        self.evict_to_budget(key);
    }

    fn evict_to_budget(&mut self, protected_key: FloorKey) {
        while self.ram_bytes > self.max_ram_bytes && self.entries.len() > 1 {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| **k != protected_key)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(&k, _)| k);
            let Some(vk) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&vk) {
                self.ram_bytes = self.ram_bytes.saturating_sub(removed.ram_bytes);
            }
        }
    }

    /// Returns cached floor features or lazily builds them from locally cached overlay bytes
    /// (`get_cached_overlay_bytes` only — never blocks on network).
    pub fn get_or_build_floor(
        &mut self,
        map_id: i32,
        group_id: i64,
        floor_id: i64,
        overlay_meta: &FloorOverlayMeta,
        overlay_source: &dyn UndergroundOverlaySource,
    ) -> Option<Arc<UgFloorLayerFeatures>> {
        let key = (map_id, group_id, floor_id);
        if let Some(entry) = self.entries.get_mut(&key) {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
            return Some(Arc::clone(&entry.features));
        }

        let built = match self.built.remove(&key) {
            Some(built) => built?,
            None => {
                let png = cached_floor_png(overlay_source, key)?;
                build_floor_features_from_png(map_id, group_id, floor_id, overlay_meta, &png)?
            }
        };
        let ram = built.approx_ram_bytes();
        let arc = Arc::new(built);
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            key,
            CachedFloorEntry {
                features: Arc::clone(&arc),
                ram_bytes: ram,
                last_used: self.tick,
            },
        );
        self.ram_bytes = self.ram_bytes.saturating_add(ram);
        self.evict_to_budget(key);
        Some(arc)
    }

    /// Executes the 3-stage Nearby Cascade:
    /// 1. Previous `(group_id, floor_id)` AND (2) ALL sibling floors in `prev_group_id` (evaluating
    ///    every sibling and retaining the maximum-inlier match, never early-returning on a weaker
    ///    sibling; ties favor `prev_floor`).
    /// 3. Other underground groups on `map_id` whose `highlight_rect` expanded by
    ///    [`UG_NEARBY_HIGHLIGHT_PAD_W`] contains `prev_pos` (evaluating all matching floors and
    ///    picking maximum inliers).
    ///
    /// Finds nothing while floors it needs are being built, see [`Self::set_background`].
    #[allow(clippy::too_many_arguments)]
    pub fn locate_nearby(
        &mut self,
        mm_kps: &[KeyPoint],
        mm_des_f32: &[[f32; 128]],
        mm_size_px: usize,
        map_id: i32,
        prev_pos: (f64, f64),
        prev_floor: Option<(i64, i64)>,
        allow_rotation: bool,
        db: &MultimapDb,
        overlay_source: &dyn UndergroundOverlaySource,
    ) -> Option<UgLayeredMatch> {
        if mm_kps.is_empty()
            || mm_kps.len() != mm_des_f32.len()
            || mm_kps.len() < UG_MIN_NEARBY_INLIERS
            || mm_size_px < 16
            || !prev_pos.0.is_finite()
            || !prev_pos.1.is_finite()
            || self.is_building()
        {
            return None;
        }

        let all_records = db.floor_overlays_for_map(map_id);
        if all_records.is_empty() {
            return None;
        }
        let q_scaled = prepare_scaled_query_descriptors(mm_des_f32);

        // Stages 1 & 2: previous floor first, then ALL sibling floors in prev_group_id,
        // keeping the highest-inlier valid match across the entire group.
        if let Some((prev_gid, prev_fid)) = prev_floor {
            let mut prev_group_recs: Vec<&FloorOverlayRecord> = all_records
                .iter()
                .filter(|r| i64::from(r.group_id) == prev_gid)
                .collect();
            // Place prev_floor first so tie-breaks deterministically favor staying on prev_floor.
            prev_group_recs.sort_by_key(|r| {
                let is_prev = i64::from(r.floor_id) == prev_fid;
                (if is_prev { 0u8 } else { 1u8 }, r.floor_id)
            });

            if !self.floors_ready(map_id, &prev_group_recs, overlay_source) {
                return None;
            }

            let mut best_group: Option<UgLayeredMatch> = None;
            for rec in prev_group_recs {
                let gid = i64::from(rec.group_id);
                let fid = i64::from(rec.floor_id);
                let Some(feats) =
                    self.get_or_build_floor(map_id, gid, fid, &rec.overlay, overlay_source)
                else {
                    continue;
                };
                if let Some(cand) = match_floor_features(
                    &feats,
                    mm_kps,
                    &q_scaled,
                    mm_size_px,
                    UG_MIN_NEARBY_INLIERS,
                    allow_rotation,
                ) {
                    let is_better = match best_group {
                        None => true,
                        Some(cur) => cand.inliers > cur.inliers,
                    };
                    if is_better {
                        best_group = Some(cand);
                    }
                }
            }
            if best_group.is_some() {
                return best_group;
            }
        }

        // Stage 3: other underground groups on `map_id` whose `highlight_rect + 100w` contains `prev_pos`.
        let skip_gid = prev_floor.map(|(g, _)| g);
        let other_recs: Vec<&FloorOverlayRecord> = all_records
            .iter()
            .filter(|rec| {
                skip_gid != Some(i64::from(rec.group_id))
                    && coarse_record_contains(rec, prev_pos.0, prev_pos.1, UG_NEARBY_HIGHLIGHT_PAD_W)
            })
            .collect();
        if !self.floors_ready(map_id, &other_recs, overlay_source) {
            return None;
        }
        let mut best_other: Option<UgLayeredMatch> = None;
        for rec in other_recs {
            let gid = i64::from(rec.group_id);
            let fid = i64::from(rec.floor_id);
            let Some(feats) =
                self.get_or_build_floor(map_id, gid, fid, &rec.overlay, overlay_source)
            else {
                continue;
            };
            if !point_in_rect(
                prev_pos.0,
                prev_pos.1,
                feats.highlight_rect,
                UG_NEARBY_HIGHLIGHT_PAD_W,
            ) {
                continue;
            }
            if let Some(cand) = match_floor_features(
                &feats,
                mm_kps,
                &q_scaled,
                mm_size_px,
                UG_MIN_NEARBY_INLIERS,
                allow_rotation,
            ) {
                let is_better = match best_other {
                    None => true,
                    Some(cur) => cand.inliers > cur.inliers,
                };
                if is_better {
                    best_other = Some(cand);
                }
            }
        }

        best_other
    }

    /// Global fallback across locally cached underground floors on `map_id` using the stricter
    /// [`UG_MIN_GLOBAL_INLIERS`] (`12`) threshold.
    #[allow(clippy::too_many_arguments)]
    pub fn locate_global(
        &mut self,
        mm_kps: &[KeyPoint],
        mm_des_f32: &[[f32; 128]],
        mm_size_px: usize,
        map_id: i32,
        allow_rotation: bool,
        db: &MultimapDb,
        overlay_source: &dyn UndergroundOverlaySource,
    ) -> Option<UgLayeredMatch> {
        if mm_kps.is_empty()
            || mm_kps.len() != mm_des_f32.len()
            || mm_kps.len() < UG_MIN_GLOBAL_INLIERS
            || mm_size_px < 16
        {
            return None;
        }
        let all_records = db.floor_overlays_for_map(map_id);
        if all_records.is_empty() {
            return None;
        }
        let q_scaled = prepare_scaled_query_descriptors(mm_des_f32);

        let mut best: Option<UgLayeredMatch> = None;
        for rec in &all_records {
            let gid = i64::from(rec.group_id);
            let fid = i64::from(rec.floor_id);
            let Some(feats) =
                self.get_or_build_floor(map_id, gid, fid, &rec.overlay, overlay_source)
            else {
                continue;
            };
            if let Some(cand) = match_floor_features(
                &feats,
                mm_kps,
                &q_scaled,
                mm_size_px,
                UG_MIN_GLOBAL_INLIERS,
                allow_rotation,
            ) {
                let is_better = match best {
                    None => true,
                    Some(cur) => cand.inliers > cur.inliers,
                };
                if is_better {
                    best = Some(cand);
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::BorderMode;
    use crate::ops::warp::{get_rotation_matrix_2d, warp_affine_u8};
    use gh_core::multimap::{FloorEntry, MapMeta, PointGroupEntry};
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::collections::BTreeMap;

    fn encode_rgba_png(img: &RgbaImage) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        img.write_to(&mut cursor, ImageFormat::Png)
            .expect("encode rgba png");
        cursor.into_inner()
    }

    struct MemOverlaySource {
        blobs: HashMap<(i32, String), Vec<u8>>,
    }

    impl UndergroundOverlaySource for MemOverlaySource {
        fn get_overlay_bytes(
            &self,
            map_id: i32,
            floor_id: &str,
            _async_fetch: bool,
        ) -> Option<Vec<u8>> {
            self.blobs.get(&(map_id, floor_id.to_owned())).cloned()
        }

        fn get_cached_overlay_bytes(&self, map_id: i32, floor_id: &str) -> Option<Vec<u8>> {
            self.blobs.get(&(map_id, floor_id.to_owned())).cloned()
        }
    }

    #[test]
    fn affine_6dof_ransac_accepts_similarity_and_rejects_shear_anisotropy_and_mirror() {
        let make_src = || -> Vec<[f64; 2]> {
            (0..32)
                .map(|i| {
                    let x = ((i * 19) % 120) as f64 - 60.0;
                    let y = ((i * 29) % 110) as f64 - 55.0;
                    [x, y]
                })
                .collect()
        };

        // 1. Valid Follow-View similarity: 37 deg rotation, 2.5x uniform scale, with 30% outliers
        let src = make_src();
        let theta = 37.0f64.to_radians();
        let sc = 2.5f64;
        let a = sc * theta.cos();
        let b = -sc * theta.sin();
        let c = sc * theta.sin();
        let d = sc * theta.cos();
        let (tx, ty) = (-3500.25, -7120.75);
        let dst: Vec<[f64; 2]> = src
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if i < 22 {
                    [a * p[0] + b * p[1] + tx, c * p[0] + d * p[1] + ty]
                } else {
                    [p[0] * -3.0 + 999.0, p[1] * 4.0 - 888.0]
                }
            })
            .collect();

        let chk = estimate_affine_6dof_ransac(&src, &dst, 1.5, 500, 42).expect("valid similarity");
        assert!(chk.inlier_count >= 22);
        assert!(chk.is_uniform_scale(0.10));
        assert!(!chk.is_north_up_uniform(0.10, 10.0));
        assert!((chk.center_x - tx).abs() < 1e-4);
        assert!((chk.center_y - ty).abs() < 1e-4);
        assert!((chk.scale - sc).abs() < 1e-4);
        assert!((chk.rotation_deg - 37.0).abs() < 1e-3);

        // 2. Sheared transform must be rejected by is_uniform_scale
        let dst_shear: Vec<[f64; 2]> = src
            .iter()
            .map(|p| [2.0 * p[0] + 0.9 * p[1] + 10.0, 2.0 * p[1] - 5.0])
            .collect();
        let chk_shear =
            estimate_affine_6dof_ransac(&src, &dst_shear, 1.0, 200, 7).expect("fits shear");
        assert!(!chk_shear.is_uniform_scale(0.10), "shear must fail uniform check");

        // 3. Anisotropic scale (sx=2.0, sy=3.2) must be rejected
        let dst_aniso: Vec<[f64; 2]> = src
            .iter()
            .map(|p| [2.0 * p[0] + 5.0, 3.2 * p[1] - 12.0])
            .collect();
        let chk_aniso =
            estimate_affine_6dof_ransac(&src, &dst_aniso, 1.0, 200, 7).expect("fits aniso");
        assert!(!chk_aniso.is_uniform_scale(0.10), "anisotropy must fail uniform check");

        // 4. Mirror reflection (det < 0) must be rejected
        let dst_mirror: Vec<[f64; 2]> = src
            .iter()
            .map(|p| [-2.0 * p[0] + 10.0, 2.0 * p[1] + 20.0])
            .collect();
        let chk_mirror =
            estimate_affine_6dof_ransac(&src, &dst_mirror, 1.0, 200, 7).expect("fits mirror");
        assert!(!chk_mirror.is_uniform_scale(0.10), "mirror flip must fail uniform check");
    }

    fn make_textured_cave_rgba(w: u32, h: u32, margin: u32, seed_shift: usize) -> RgbaImage {
        let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 0]));
        let su = seed_shift as u32;
        for y in margin..(h - margin) {
            for x in margin..(w - margin) {
                let xf = x as f64;
                let yf = y as f64;
                let s = seed_shift as f64;
                let v = 120.0
                    + 55.0 * (xf * 0.19 + s).sin() * (yf * 0.23 - s * 0.7).cos()
                    + 35.0 * ((xf * 0.41 + yf * 0.13 + s * 1.3).sin())
                    + 25.0 * (((x + su * 7) / 11 + (y + su * 5) / 13) % 2) as f64
                    - 12.5;
                let g = v.clamp(15.0, 240.0) as u8;
                img.put_pixel(x, y, Rgba([g, g, g, 255]));
            }
        }
        img
    }

    #[test]
    fn build_floor_features_computes_tight_highlight_rect_and_honors_reflect_y() {
        let rgba = make_textured_cave_rgba(200, 160, 40, 1);
        let png_bytes = encode_rgba_png(&rgba);

        let meta_std = FloorOverlayMeta {
            url: "https://example.invalid/ov.png".to_owned(),
            l_x: -1000.0,
            l_y: 2000.0,
            r_x: -800.0,
            r_y: 2160.0,
            reflect_y: None,
            ..FloorOverlayMeta::default()
        };
        let f_std = build_floor_features_from_png(2, 10, 101, &meta_std, &png_bytes)
            .expect("build standard floor");
        assert!(!f_std.pts_world.is_empty());
        assert_eq!(f_std.pts_world.len(), f_std.des_u8.len());
        // Tight highlight_rect must be strictly inside crop_rect due to 40px transparent margins.
        assert!((f_std.crop_rect[0] - (-1000.0)).abs() < 1e-6);
        assert!((f_std.crop_rect[2] - (-800.0)).abs() < 1e-6);
        assert!((f_std.crop_rect[1] - 2000.0).abs() < 1e-6);
        assert!((f_std.crop_rect[3] - 2160.0).abs() < 1e-6);
        assert!(f_std.highlight_rect[0] > f_std.crop_rect[0] + 35.0);
        assert!(f_std.highlight_rect[2] < f_std.crop_rect[2] - 35.0);
        assert!(f_std.highlight_rect[1] > f_std.crop_rect[1] + 35.0);
        assert!(f_std.highlight_rect[3] < f_std.crop_rect[3] - 35.0);

        // With reflect_y = Some(true), Y coordinates are negated to [-2160, -2000].
        let mut meta_ref = meta_std.clone();
        meta_ref.reflect_y = Some(true);
        let f_ref = build_floor_features_from_png(2, 10, 101, &meta_ref, &png_bytes)
            .expect("build reflected floor");
        assert!((f_ref.crop_rect[1] - (-2160.0)).abs() < 1e-6);
        assert!((f_ref.crop_rect[3] - (-2000.0)).abs() < 1e-6);
        assert!((f_ref.highlight_rect[1] - (-f_std.highlight_rect[3])).abs() < 1e-6);
        assert!((f_ref.highlight_rect[3] - (-f_std.highlight_rect[1])).abs() < 1e-6);
        for pt in &f_ref.pts_world {
            assert!(
                (pt[1] as f64) >= f_ref.highlight_rect[1] - 1.0
                    && (pt[1] as f64) <= f_ref.highlight_rect[3] + 1.0,
                "keypoint y={} outside reflected highlight_rect {:?}",
                pt[1],
                f_ref.highlight_rect
            );
        }
    }

    #[test]
    fn locate_nearby_picks_max_inlier_sibling_and_recovers_follow_view_pose() {
        // Two sibling floors (F1=101, F2=102) in group G=10 sharing a left-strip partial background,
        // while the right 70% is distinct. True minimap comes from F2 rotated by +32 deg!
        let (ov_w, ov_h) = (260u32, 260u32);
        let mut f1_img = RgbaImage::from_pixel(ov_w, ov_h, Rgba([0, 0, 0, 0]));
        let mut f2_img = RgbaImage::from_pixel(ov_w, ov_h, Rgba([0, 0, 0, 0]));

        let rng_val = |x: u32, y: u32, salt: u32| -> u8 {
            // Rich multi-scale deterministic blobs/edges for abundant unique SIFT keypoints.
            let xf = x as f64;
            let yf = y as f64;
            let s = salt as f64;
            let mut acc = 128.0;
            acc += 48.0 * (xf * 0.17 + s * 0.5).sin() * (yf * 0.21 + s * 0.3).cos();
            acc += 36.0 * ((xf * 0.37 - yf * 0.29 + s * 1.7).sin());
            acc += 28.0 * ((xf * 0.09 + yf * 0.13 - s * 2.1).cos());
            let hash = x
                .wrapping_mul(374761393)
                .wrapping_add(y.wrapping_mul(668265263))
                .wrapping_add(salt.wrapping_mul(1442695041));
            let dot = if (x % 17 == 3 || x % 17 == 4) && (y % 19 == 5 || y % 19 == 6) {
                if (hash & 1) == 0 { 55.0 } else { -55.0 }
            } else {
                0.0
            };
            (acc + dot).clamp(8.0, 245.0) as u8
        };

        for y in 20..(ov_h - 20) {
            for x in 20..(ov_w - 20) {
                if x < 95 {
                    // Shared partial background strip across both siblings
                    let v = rng_val(x, y, 7);
                    f1_img.put_pixel(x, y, Rgba([v, v, v, 255]));
                    f2_img.put_pixel(x, y, Rgba([v, v, v, 255]));
                } else {
                    let v1 = rng_val(x, y, 11);
                    let v2 = rng_val(x, y, 29);
                    f1_img.put_pixel(x, y, Rgba([v1, v1, v1, 255]));
                    f2_img.put_pixel(x, y, Rgba([v2, v2, v2, 255]));
                }
            }
        }

        // World span: 520w × 520w over 260×260 px -> 0.5 px/w (1 px = 2w).
        // A 128×128 crop spans 256w -> layer_scale = 256 / 128 = 2.0 (right inside [0.90, 3.30]!).
        let overlay_meta = FloorOverlayMeta {
            url: "https://example.invalid/floor.png".to_owned(),
            l_x: -4000.0,
            l_y: -7000.0,
            r_x: -3480.0,
            r_y: -6480.0,
            ..FloorOverlayMeta::default()
        };

        let mut db = MultimapDb::default();
        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                point_groups: vec![PointGroupEntry {
                    id: 10,
                    map_id: 2,
                    name: "TestCave".to_owned(),
                    floors: vec![
                        FloorEntry {
                            id: 101,
                            floor_name: "Upper".to_owned(),
                            floor_name_short: "B1".to_owned(),
                            overlay: Some(overlay_meta.clone()),
                            index: 0,
                            ..FloorEntry::default()
                        },
                        FloorEntry {
                            id: 102,
                            floor_name: "Lower".to_owned(),
                            floor_name_short: "B2".to_owned(),
                            overlay: Some(overlay_meta.clone()),
                            index: 1,
                            ..FloorEntry::default()
                        },
                    ],
                    ..PointGroupEntry::default()
                }],
                ..MapMeta::default()
            },
        );
        db.maps = maps;

        let mut blobs = HashMap::new();
        blobs.insert((2, "10:101".to_owned()), encode_rgba_png(&f1_img));
        blobs.insert((2, "10:102".to_owned()), encode_rgba_png(&f2_img));
        let source = MemOverlaySource { blobs };

        // Generate synthetic Follow-View minimap from F2 centered at pixel (130, 130)
        // overlapping both the shared strip [66..95] and F2-unique area [95..194].
        // Rotate F2 patch CCW by +32 deg -> theta_mm_to_ref = +32 deg -> theta_map_deg = -32 deg.
        let f2_gray = Array2::from_shape_fn((ov_h as usize, ov_w as usize), |(y, x)| {
            f2_img.get_pixel(x as u32, y as u32).0[0]
        });
        let true_px = 130.0f64;
        let true_py = 130.0f64;
        let true_wx = -4000.0 + (true_px + 0.5) * 2.0;
        let true_wy = -7000.0 + (true_py + 0.5) * 2.0;

        let rot_ccw_deg = 32.0f64;
        let m_rot = get_rotation_matrix_2d((true_px, true_py), rot_ccw_deg, 1.0);
        let rotated_full = warp_affine_u8(
            f2_gray.view(),
            &m_rot,
            ov_w as usize,
            ov_h as usize,
            Interpolation::Linear,
            false,
            BorderMode::Replicate,
        )
        .expect("rotate f2");

        let mm_sz = 128usize;
        let x0 = (true_px as usize) - mm_sz / 2;
        let y0 = (true_py as usize) - mm_sz / 2;
        let mm_crop = rotated_full
            .slice(ndarray::s![y0..y0 + mm_sz, x0..x0 + mm_sz])
            .to_owned();

        let extractor = SiftExtractor::new(0, 0.011, 15.0);
        let (mm_kps, mm_des_raw) = extractor
            .detect_and_compute(mm_crop.view(), None)
            .expect("mm sift");
        let mm_des: Vec<[f32; 128]> = mm_des_raw.iter().map(to_rootsift).collect();

        let mut cache = UgLayeredSiftCache::default();
        // Start with prev_floor = Some((10, 101)) (the WRONG sibling sharing part of the view!).
        // Cascade must NOT early-return F1 and must pick F2 with higher inliers!
        let matched = cache
            .locate_nearby(
                &mm_kps,
                &mm_des,
                mm_sz,
                2,
                (true_wx, true_wy),
                Some((10, 101)),
                true,
                &db,
                &source,
            )
            .expect("expected underground match on sibling F2");

        // In the background: nothing until the floors are built, then exactly the same.
        for prepared in [false, true] {
            let mut later = UgLayeredSiftCache::default();
            later.set_background(true);
            let find = |cache: &mut UgLayeredSiftCache| {
                cache.locate_nearby(
                    &mm_kps, &mm_des, mm_sz, 2, (true_wx, true_wy), Some((10, 101)), true, &db, &source,
                )
            };
            if prepared {
                later.prepare_group(2, 10, &db, &source);
            } else {
                assert_eq!(find(&mut later), None);
            }
            assert!(later.building.is_some());
            while later.is_building() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(find(&mut later), Some(matched), "prepared={prepared}");
            assert!(later.built.is_empty() && later.cached_floor_count() == 2);
        }

        assert_eq!(matched.map_id, 2);
        assert_eq!(matched.group_id, 10);
        assert_eq!(
            matched.floor_id, 102,
            "must select true sibling floor 102 instead of early-returning 101"
        );
        assert!(matched.inliers >= UG_MIN_NEARBY_INLIERS);
        assert!(
            (matched.world_x - true_wx).abs() < 4.0 && (matched.world_y - true_wy).abs() < 4.0,
            "recovered ({:.2}, {:.2}) vs true ({:.2}, {:.2})",
            matched.world_x,
            matched.world_y,
            true_wx,
            true_wy
        );
        assert!(
            (matched.rotation_deg - (-rot_ccw_deg)).abs() < 3.0,
            "expected Follow-View rotation_deg ~ {:.1}, got {:.2}",
            -rot_ccw_deg,
            matched.rotation_deg
        );
        assert!((matched.layer_scale - 2.0).abs() < 0.15);

        // Same rotated minimap must be rejected when allow_rotation == false (Lock-North).
        let locked_res = cache.locate_nearby(
            &mm_kps,
            &mm_des,
            mm_sz,
            2,
            (true_wx, true_wy),
            Some((10, 102)),
            false,
            &db,
            &source,
        );
        assert!(
            locked_res.is_none(),
            "32 deg rotated minimap must be rejected when allow_rotation=false"
        );
    }

    #[test]
    fn decompression_bomb_and_corrupt_png_are_rejected_without_panicking() {
        let meta = FloorOverlayMeta {
            url: "https://example.invalid/bomb.png".to_owned(),
            l_x: 0.0,
            l_y: 0.0,
            r_x: 500.0,
            r_y: 500.0,
            ..FloorOverlayMeta::default()
        };

        // 1. Oversized IHDR dimensions (10000 x 10000 > 4096 x 4096)
        let mut bomb = Vec::from(*b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
        bomb.extend_from_slice(&10_000u32.to_be_bytes());
        bomb.extend_from_slice(&10_000u32.to_be_bytes());
        bomb.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(build_floor_features_from_png(2, 1, 1, &meta, &bomb).is_none());

        // 2. Empty and corrupt bytes
        assert!(build_floor_features_from_png(2, 1, 1, &meta, b"").is_none());
        assert!(build_floor_features_from_png(2, 1, 1, &meta, b"not a valid png").is_none());

        // 3. Fully transparent PNG returns None cleanly
        let empty_rgba = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        let empty_png = encode_rgba_png(&empty_rgba);
        assert!(build_floor_features_from_png(2, 1, 1, &meta, &empty_png).is_none());
    }

    #[test]
    fn stage3_respects_highlight_rect_pad_and_lru_cache_enforces_ram_budget() {
        // Group 20 has huge transparent margins: crop_rect = [0, 0, 800, 800],
        // opaque island only in [280..520, 280..520] -> highlight_rect = [280, 280, 520, 520].
        // A query at prev_pos = (40, 40) is inside crop_rect + 100w, but OUTSIDE highlight_rect + 100w
        // ([180..620]), so Stage 3 must skip it; at prev_pos = (220, 400) (within +100w of highlight_rect)
        // Stage 3 must find and match it!
        let (ov_w, ov_h) = (400u32, 400u32);
        let mut img = RgbaImage::from_pixel(ov_w, ov_h, Rgba([0, 0, 0, 0]));
        for y in 140..260 {
            for x in 140..260 {
                let xf = x as f64;
                let yf = y as f64;
                let v = 128.0
                    + 50.0 * (xf * 0.21).sin() * (yf * 0.25).cos()
                    + 35.0 * (xf * 0.39 + yf * 0.17).sin()
                    + if ((x / 7) + (y / 9)) % 2 == 0 { 24.0 } else { -24.0 };
                let g = v.clamp(12.0, 240.0) as u8;
                img.put_pixel(x, y, Rgba([g, g, g, 255]));
            }
        }
        // 400px -> 800w (1px = 2w); opaque [140..260] -> world [280..520]
        let meta = FloorOverlayMeta {
            url: "https://example.invalid/g20.png".to_owned(),
            l_x: 0.0,
            l_y: 0.0,
            r_x: 800.0,
            r_y: 800.0,
            ..FloorOverlayMeta::default()
        };

        let mut db = MultimapDb::default();
        db.maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                point_groups: vec![PointGroupEntry {
                    id: 20,
                    map_id: 2,
                    name: "IslandCave".to_owned(),
                    floors: vec![FloorEntry {
                        id: 201,
                        floor_name: "F1".to_owned(),
                        floor_name_short: "B1".to_owned(),
                        overlay: Some(meta),
                        index: 0,
                        ..FloorEntry::default()
                    }],
                    ..PointGroupEntry::default()
                }],
                ..MapMeta::default()
            },
        );
        let mut blobs = HashMap::new();
        blobs.insert((2, "20:201".to_owned()), encode_rgba_png(&img));
        let source = MemOverlaySource { blobs };

        let mm_sz = 112usize;
        let crop = Array2::from_shape_fn((mm_sz, mm_sz), |(y, x)| {
            img.get_pixel((144 + x) as u32, (144 + y) as u32).0[0]
        });
        let extractor = SiftExtractor::new(0, 0.011, 15.0);
        let (kps, des) = extractor.detect_and_compute(crop.view(), None).expect("sift");

        let mut cache = UgLayeredSiftCache::default();
        // Outside highlight_rect + 100w (highlight_rect starts at 280 -> min allowed = 180)
        let skipped = cache.locate_nearby(&kps, &des, mm_sz, 2, (40.0, 40.0), None, true, &db, &source);
        assert!(skipped.is_none(), "must reject prev_pos outside highlight_rect + 100w");

        // Inside highlight_rect + 100w (220 >= 180)
        let hit = cache
            .locate_nearby(&kps, &des, mm_sz, 2, (220.0, 400.0), None, true, &db, &source)
            .expect("must match inside highlight_rect + 100w");
        assert_eq!(hit.group_id, 20);
        assert_eq!(hit.floor_id, 201);

        // LRU eviction respects configured RAM budget
        let mut small_cache = UgLayeredSiftCache::new(1024 * 1024);
        for fid in 1..=12i64 {
            // ~544 KiB per floor (4000 descriptors × 136 bytes)
            let feats = UgFloorLayerFeatures {
                map_id: 2,
                group_id: 99,
                floor_id: fid,
                highlight_rect: [0.0, 0.0, 100.0, 100.0],
                crop_rect: [0.0, 0.0, 100.0, 100.0],
                px_per_unit: 1.0,
                pts_world: vec![[0.0, 0.0]; 4000],
                des_u8: vec![[0u8; 128]; 4000],
            };
            small_cache.insert_floor_features(feats);
        }
        assert!(
            small_cache.approx_ram_bytes() <= 1024 * 1024,
            "cache exceeded RAM budget: {} bytes",
            small_cache.approx_ram_bytes()
        );
        assert!(small_cache.cached_floor_count() <= 2);
    }

    #[test]
    fn matching_that_stops_early_finds_the_same_pairs() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        let train: Vec<[u8; 128]> = (0..300).map(|_| std::array::from_fn(|_| (next() % 90) as u8)).collect();
        // Close to one of them, with growing noise, so some pass the ratio test and some do not.
        let queries: Vec<[f32; 128]> = (0..120)
            .map(|q| {
                let t = train[next() as usize % train.len()];
                std::array::from_fn(|i| t[i] as f32 + (next() % (q + 1)) as f32 * 0.9)
            })
            .collect();
        let distance = |q: &[f32; 128], t: &[u8; 128]| {
            let mut s = [0.0f32; 4];
            for i in 0..128 {
                let d = q[i] - t[i] as f32;
                s[i % 4] += d * d;
            }
            (s[0] + s[1]) + (s[2] + s[3])
        };
        let want: Vec<(usize, usize)> = queries
            .iter()
            .enumerate()
            .filter_map(|(qi, q)| {
                let mut d: Vec<(f32, usize)> = train.iter().map(|t| distance(q, t)).zip(0..).collect();
                d.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                (d[1].0 > 1e-6 && d[0].0 < UG_LOWE_RATIO * UG_LOWE_RATIO * d[1].0).then_some((qi, d[0].1))
            })
            .collect();
        assert!((1..queries.len()).contains(&want.len()), "{} pairs", want.len());
        assert_eq!(match_scaled_queries_to_u8(&queries, &train, UG_LOWE_RATIO), want);
    }
}
