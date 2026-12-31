//! Geometric warps: `warp_polar_linear`, `warp_polar_log`, `get_rotation_matrix_2d`,
//! `invert_affine_transform`, and `warp_affine`.

use crate::ops::{BorderMode, CvError, CvResult, Interpolation, map_border_coord};
use ndarray::{Array2, Array3, ArrayView2, ArrayView3, Axis};
use std::cell::RefCell;
use std::sync::OnceLock;

fn sin_cos_table_512() -> &'static [(f64, f64); 512] {
    static TBL: OnceLock<[(f64, f64); 512]> = OnceLock::new();
    TBL.get_or_init(|| {
        let k_angle = (2.0 * std::f64::consts::PI) / 512.0;
        std::array::from_fn(|dy| (dy as f64 * k_angle).sin_cos())
    })
}

/// Computes 2x3 affine rotation matrix matching `cv2.getRotationMatrix2D(center, angle_ccw_deg, scale)`.
/// Positive `angle_ccw_deg` rotates counter-clockwise in image coordinates (+X right, +Y down).
pub fn get_rotation_matrix_2d(center: (f64, f64), angle_ccw_deg: f64, scale: f64) -> [f64; 6] {
    let rad = angle_ccw_deg.to_radians();
    let alpha = scale * rad.cos();
    let beta = scale * rad.sin();
    let (cx, cy) = center;
    [
        alpha,
        beta,
        (1.0 - alpha) * cx - beta * cy,
        -beta,
        alpha,
        beta * cx + (1.0 - alpha) * cy,
    ]
}

/// Inverts a 2x3 affine matrix `[a, b, tx, c, d, ty]` matching `cv2.invertAffineTransform`.
pub fn invert_affine_transform(m: &[f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[4] - m[1] * m[3];
    if det.abs() <= 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let a = m[4] * inv;
    let b = -m[1] * inv;
    let c = -m[3] * inv;
    let d = m[0] * inv;
    let tx = -(a * m[2] + b * m[5]);
    let ty = -(c * m[2] + d * m[5]);
    Some([a, b, tx, c, d, ty])
}

#[inline]
fn sample_u8_2d(
    src: ArrayView2<'_, u8>,
    sx: f64,
    sy: f64,
    interp: Interpolation,
    border: BorderMode,
) -> u8 {
    let (h, w) = src.dim();
    let const_v = match border {
        BorderMode::Constant(v) => v,
        _ => 0.0,
    };
    let fetch = |ix: isize, iy: isize| -> f64 {
        match (map_border_coord(ix, w, border), map_border_coord(iy, h, border)) {
            (Some(px), Some(py)) => src[[py, px]] as f64,
            _ => const_v as f64,
        }
    };
    if matches!(interp, Interpolation::Nearest) {
        let ix = sx.round() as isize;
        let iy = sy.round() as isize;
        return fetch(ix, iy).round().clamp(0.0, 255.0) as u8;
    }
    // Linear (also used when Area/Cubic fallback is requested in warp_affine)
    let x0 = sx.floor() as isize;
    let y0 = sy.floor() as isize;
    let ax = sx - x0 as f64;
    let ay = sy - y0 as f64;
    let v00 = fetch(x0, y0);
    let v10 = fetch(x0 + 1, y0);
    let v01 = fetch(x0, y0 + 1);
    let v11 = fetch(x0 + 1, y0 + 1);
    let top = v00 + ax * (v10 - v00);
    let bot = v01 + ax * (v11 - v01);
    (top + ay * (bot - top)).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn sample_u8_hwc(
    src: ArrayView3<'_, u8>,
    sx: f64,
    sy: f64,
    ch: usize,
    interp: Interpolation,
    border: BorderMode,
) -> u8 {
    let (h, w, _) = src.dim();
    let const_v = match border {
        BorderMode::Constant(v) => v as f64,
        _ => 0.0,
    };
    let fetch = |ix: isize, iy: isize| -> f64 {
        match (map_border_coord(ix, w, border), map_border_coord(iy, h, border)) {
            (Some(px), Some(py)) => src[[py, px, ch]] as f64,
            _ => const_v,
        }
    };
    if matches!(interp, Interpolation::Nearest) {
        return fetch(sx.round() as isize, sy.round() as isize)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    let x0 = sx.floor() as isize;
    let y0 = sy.floor() as isize;
    let ax = sx - x0 as f64;
    let ay = sy - y0 as f64;
    let v00 = fetch(x0, y0);
    let v10 = fetch(x0 + 1, y0);
    let v01 = fetch(x0, y0 + 1);
    let v11 = fetch(x0 + 1, y0 + 1);
    let top = v00 + ax * (v10 - v00);
    let bot = v01 + ax * (v11 - v01);
    (top + ay * (bot - top)).round().clamp(0.0, 255.0) as u8
}

/// Applies a 2x3 affine transformation to a 2D `u8` image.
/// When `inverse_map` is `true` (`WARP_INVERSE_MAP`), `m` maps `dst -> src`; otherwise `m` is inverted.
/// Note: `Interpolation::Area` falls back to `Linear` matching OpenCV `cv2.warpAffine`.
pub fn warp_affine_u8(
    src: ArrayView2<'_, u8>,
    m: &[f64; 6],
    dst_w: usize,
    dst_h: usize,
    interp: Interpolation,
    inverse_map: bool,
    border: BorderMode,
) -> CvResult<Array2<u8>> {
    let (h, w) = src.dim();
    if h == 0 || w == 0 || dst_w == 0 || dst_h == 0 {
        return Err(CvError::EmptyInput("warp_affine_u8 empty".into()));
    }
    let inv_m = if inverse_map {
        *m
    } else {
        invert_affine_transform(m).ok_or_else(|| CvError::InvalidArgument("singular affine".into()))?
    };
    let eff_interp = match interp {
        Interpolation::Area => Interpolation::Linear,
        other => other,
    };
    let src_contig;
    let s = if let Some(sl) = src.as_slice() {
        sl
    } else {
        src_contig = src.to_owned();
        src_contig.as_slice().unwrap()
    };
    let mut out = Array2::<u8>::zeros((dst_h, dst_w));
    let out_s = out.as_slice_mut().expect("contiguous");
    let w_lim = (w as isize) - 1;
    let h_lim = (h as isize) - 1;
    let linear = matches!(eff_interp, Interpolation::Linear);
    if linear && inv_m[1] == 0.0 && inv_m[3] == 0.0 {
        let mut x_stack = [(0usize, 0.0f64, 0.0f64, false); 512];
        let mut x_heap;
        let x_lut: &mut [(usize, f64, f64, bool)] = if dst_w <= 512 {
            &mut x_stack[..dst_w]
        } else {
            x_heap = vec![(0usize, 0.0f64, 0.0f64, false); dst_w];
            &mut x_heap
        };
        for (dx, slot) in x_lut.iter_mut().enumerate() {
            let sx = inv_m[0] * (dx as f64) + inv_m[2];
            if sx >= 0.0 {
                let x0 = sx.floor() as isize;
                if x0 < w_lim {
                    *slot = (x0 as usize, sx - x0 as f64, sx, true);
                    continue;
                }
            }
            *slot = (0, 0.0, sx, false);
        }
        for dy in 0..dst_h {
            let sy = inv_m[4] * (dy as f64) + inv_m[5];
            let out_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
            if sy >= 0.0 {
                let y0 = sy.floor() as isize;
                if y0 < h_lim {
                    let uy = y0 as usize;
                    let ay = sy - y0 as f64;
                    let r0 = &s[uy * w..(uy + 1) * w];
                    let r1 = &s[(uy + 1) * w..(uy + 2) * w];
                    for (dst_px, &(ux, ax, sx, interior_x)) in out_row.iter_mut().zip(x_lut.iter()) {
                        if interior_x {
                            let v00 = r0[ux] as f64;
                            let v10 = r0[ux + 1] as f64;
                            let v01 = r1[ux] as f64;
                            let v11 = r1[ux + 1] as f64;
                            let top = v00 + ax * (v10 - v00);
                            let bot = v01 + ax * (v11 - v01);
                            *dst_px = (top + ay * (bot - top)).round().clamp(0.0, 255.0) as u8;
                        } else {
                            *dst_px = sample_u8_2d(src, sx, sy, eff_interp, border);
                        }
                    }
                    continue;
                }
            }
            for (dst_px, &(_, _, sx, _)) in out_row.iter_mut().zip(x_lut.iter()) {
                *dst_px = sample_u8_2d(src, sx, sy, eff_interp, border);
            }
        }
        return Ok(out);
    }
    for dy in 0..dst_h {
        let fy = dy as f64;
        let out_row = &mut out_s[dy * dst_w..(dy + 1) * dst_w];
        for (dx, dst_px) in out_row.iter_mut().enumerate() {
            let fx = dx as f64;
            let sx = inv_m[0] * fx + inv_m[1] * fy + inv_m[2];
            let sy = inv_m[3] * fx + inv_m[4] * fy + inv_m[5];
            if linear && sx >= 0.0 && sy >= 0.0 {
                let x0 = sx.floor() as isize;
                let y0 = sy.floor() as isize;
                if x0 < w_lim && y0 < h_lim {
                    let ux = x0 as usize;
                    let uy = y0 as usize;
                    let ax = sx - x0 as f64;
                    let ay = sy - y0 as f64;
                    let i00 = uy * w + ux;
                    let v00 = s[i00] as f64;
                    let v10 = s[i00 + 1] as f64;
                    let v01 = s[i00 + w] as f64;
                    let v11 = s[i00 + w + 1] as f64;
                    let top = v00 + ax * (v10 - v00);
                    let bot = v01 + ax * (v11 - v01);
                    *dst_px = (top + ay * (bot - top)).round().clamp(0.0, 255.0) as u8;
                    continue;
                }
            }
            *dst_px = sample_u8_2d(src, sx, sy, eff_interp, border);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
pub(crate) struct PolarAnnulusSpec {
    pub dst_w: usize,
    pub dst_h: usize,
    pub rad_range: (usize, usize),
    pub center: (f64, f64),
    pub max_radius: f64,
    pub interp: Interpolation,
}

fn warp_polar_annulus_u8_write(
    src: ArrayView2<'_, u8>,
    spec: PolarAnnulusSpec,
    dst_s: &mut [u8],
) -> CvResult<()> {
    let PolarAnnulusSpec {
        dst_w,
        dst_h,
        rad_range: (r_start, r_end),
        center,
        max_radius,
        interp,
    } = spec;
    let (h, w) = src.dim();
    if h == 0
        || w == 0
        || dst_w == 0
        || dst_h == 0
        || max_radius <= 0.0
        || r_start >= r_end
        || r_end > dst_w
    {
        return Err(CvError::EmptyInput(
            "warp_polar_annulus_u8 invalid dims".into(),
        ));
    }
    let out_w = r_end - r_start;
    let needed = dst_h * out_w;
    if dst_s.len() < needed {
        return Err(CvError::InvalidArgument(
            "warp_polar_annulus_u8 dst slice too small".into(),
        ));
    }
    let (cx, cy) = center;
    let k_angle = (2.0 * std::f64::consts::PI) / dst_h as f64;
    let k_mag = max_radius / dst_w as f64;
    let mut rho_stack = [0.0f64; 128];
    let rho_vec;
    let rhos: &[f64] = if out_w <= 128 {
        for (i, d) in rho_stack[..out_w].iter_mut().enumerate() {
            *d = (r_start + i) as f64 * k_mag;
        }
        &rho_stack[..out_w]
    } else {
        rho_vec = (r_start..r_end).map(|dx| dx as f64 * k_mag).collect::<Vec<_>>();
        &rho_vec
    };
    let sc_tbl = (dst_h == 512 || dst_h == 128).then(sin_cos_table_512);
    let sc_step = if dst_h == 128 { 4 } else { 1 };
    let w_lim = (w - 1) as f64;
    let h_lim = (h - 1) as f64;
    let nearest = matches!(interp, Interpolation::Nearest);

    if let Some(s) = src.as_slice() {
        for dy in 0..dst_h {
            let (sin_p, cos_p) = match sc_tbl {
                Some(t) => t[dy * sc_step],
                None => (dy as f64 * k_angle).sin_cos(),
            };
            let row = &mut dst_s[dy * out_w..(dy + 1) * out_w];
            for (ox, &rho) in rhos.iter().enumerate() {
                let sx = cx + rho * cos_p;
                let sy = cy + rho * sin_p;
                if nearest {
                    let ix = sx.round() as isize;
                    let iy = sy.round() as isize;
                    row[ox] = if ix >= 0 && ix < w as isize && iy >= 0 && iy < h as isize {
                        s[iy as usize * w + ix as usize]
                    } else {
                        0
                    };
                } else if sx >= 0.0 && sx < w_lim && sy >= 0.0 && sy < h_lim {
                    let x0 = sx as usize;
                    let y0 = sy as usize;
                    let ax = (sx - x0 as f64) as f32;
                    let ay = (sy - y0 as f64) as f32;
                    let i00 = y0 * w + x0;
                    let v00 = s[i00] as f32;
                    let v10 = s[i00 + 1] as f32;
                    let v01 = s[i00 + w] as f32;
                    let v11 = s[i00 + w + 1] as f32;
                    let top = v00 + ax * (v10 - v00);
                    let bot = v01 + ax * (v11 - v01);
                    row[ox] = (top + ay * (bot - top) + 0.5) as u8;
                } else {
                    row[ox] = sample_u8_2d(src, sx, sy, interp, BorderMode::Constant(0.0));
                }
            }
        }
    } else {
        for dy in 0..dst_h {
            let (sin_p, cos_p) = match sc_tbl {
                Some(t) => t[dy * sc_step],
                None => (dy as f64 * k_angle).sin_cos(),
            };
            let row = &mut dst_s[dy * out_w..(dy + 1) * out_w];
            for (ox, &rho) in rhos.iter().enumerate() {
                let sx = cx + rho * cos_p;
                let sy = cy + rho * sin_p;
                if nearest {
                    let ix = sx.round() as isize;
                    let iy = sy.round() as isize;
                    row[ox] = if ix >= 0 && ix < w as isize && iy >= 0 && iy < h as isize {
                        src[[iy as usize, ix as usize]]
                    } else {
                        0
                    };
                } else if sx >= 0.0 && sx < w_lim && sy >= 0.0 && sy < h_lim {
                    let x0 = sx as usize;
                    let y0 = sy as usize;
                    let ax = (sx - x0 as f64) as f32;
                    let ay = (sy - y0 as f64) as f32;
                    let v00 = src[[y0, x0]] as f32;
                    let v10 = src[[y0, x0 + 1]] as f32;
                    let v01 = src[[y0 + 1, x0]] as f32;
                    let v11 = src[[y0 + 1, x0 + 1]] as f32;
                    let top = v00 + ax * (v10 - v00);
                    let bot = v01 + ax * (v11 - v01);
                    row[ox] = (top + ay * (bot - top) + 0.5) as u8;
                } else {
                    row[ox] = sample_u8_2d(src, sx, sy, interp, BorderMode::Constant(0.0));
                }
            }
        }
    }
    Ok(())
}

/// Polar remap (`WARP_POLAR_LINEAR | INTER_LINEAR`) on 2D `u8` restricted to radial slice `rad_range = (r_start, r_end)`
/// out of `dst_w` total radial bins, avoiding wasted work outside the annulus.
pub fn warp_polar_annulus_u8(
    src: ArrayView2<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    rad_range: (usize, usize),
    center: (f64, f64),
    max_radius: f64,
    interp: Interpolation,
) -> CvResult<Array2<u8>> {
    let (r_start, r_end) = rad_range;
    if r_start >= r_end || r_end > dst_w || dst_h == 0 {
        return Err(CvError::EmptyInput(
            "warp_polar_annulus_u8 invalid dims".into(),
        ));
    }
    let out_w = r_end - r_start;
    let mut out = Array2::<u8>::zeros((dst_h, out_w));
    let dst_s = out.as_slice_mut().expect("contiguous");
    warp_polar_annulus_u8_write(
        src,
        PolarAnnulusSpec {
            dst_w,
            dst_h,
            rad_range,
            center,
            max_radius,
            interp,
        },
        dst_s,
    )?;
    Ok(out)
}

/// Caller-buffer variant of [`warp_polar_annulus_u8`] writing directly into `dst`.
pub(crate) fn warp_polar_annulus_u8_into(
    src: ArrayView2<'_, u8>,
    spec: PolarAnnulusSpec,
    dst: &mut [u8],
) -> CvResult<()> {
    let (r_start, r_end) = spec.rad_range;
    if r_start >= r_end || r_end > spec.dst_w || spec.dst_h == 0 {
        return Err(CvError::EmptyInput(
            "warp_polar_annulus_u8 invalid dims".into(),
        ));
    }
    let out_w = r_end - r_start;
    let needed = spec.dst_h * out_w;
    if dst.len() != needed {
        return Err(CvError::InvalidArgument(
            "warp_polar_annulus_u8_into dst len mismatch".into(),
        ));
    }
    warp_polar_annulus_u8_write(src, spec, dst)
}

const CONE_POLAR_H: usize = 512;
const CONE_POLAR_R0: usize = 26;
const CONE_POLAR_R1: usize = 102;
const CONE_POLAR_W: usize = CONE_POLAR_R1 - CONE_POLAR_R0;
const CONE_DST_W: usize = 128;

#[derive(Clone, Copy)]
struct ConeWarpEntry {
    x0: u16,
    y0: u16,
    ax: f32,
    ay: f32,
}

struct ConeWarpLut {
    h: usize,
    w: usize,
    entries: Vec<ConeWarpEntry>,
    fallbacks: Vec<(usize, f64, f64)>,
}

thread_local! {
    static CONE_WARP_LUT: RefCell<Option<ConeWarpLut>> = const { RefCell::new(None) };
}

pub(crate) fn release_thread_scratch() {
    let _ = CONE_WARP_LUT.try_with(|cell| {
        if let Ok(mut lut) = cell.try_borrow_mut() {
            *lut = None;
        }
    });
}

fn build_cone_warp_lut(h: usize, w: usize) -> ConeWarpLut {
    let cx = w as f64 * 0.5;
    let cy = h as f64 * 0.5;
    let max_radius = (h.min(w) as f64) * 0.5;
    let k_mag = max_radius / CONE_DST_W as f64;
    let rhos: [f64; CONE_POLAR_W] = std::array::from_fn(|ox| (CONE_POLAR_R0 + ox) as f64 * k_mag);
    let sc_tbl = sin_cos_table_512();
    let w_lim = (w - 1) as f64;
    let h_lim = (h - 1) as f64;
    let mut entries = Vec::with_capacity(CONE_POLAR_H * CONE_POLAR_W);
    let mut fallbacks = Vec::new();
    for (dy, &(sin_p, cos_p)) in sc_tbl.iter().enumerate() {
        for (ox, &rho) in rhos.iter().enumerate() {
            let sx = cx + rho * cos_p;
            let sy = cy + rho * sin_p;
            if sx >= 0.0 && sx < w_lim && sy >= 0.0 && sy < h_lim {
                let x0 = sx as usize;
                let y0 = sy as usize;
                entries.push(ConeWarpEntry {
                    x0: x0 as u16,
                    y0: y0 as u16,
                    ax: (sx - x0 as f64) as f32,
                    ay: (sy - y0 as f64) as f32,
                });
            } else {
                entries.push(ConeWarpEntry {
                    x0: u16::MAX,
                    y0: u16::MAX,
                    ax: 0.0,
                    ay: 0.0,
                });
                fallbacks.push((dy * CONE_POLAR_W + ox, sx, sy));
            }
        }
    }
    ConeWarpLut {
        h,
        w,
        entries,
        fallbacks,
    }
}

/// Specialized 3- or 4-channel BGR/BGRA -> 3-channel BGR polar annulus warp for camera-cone extraction
/// (`dst_w = 128, dst_h = 512, rad_range = (26, 102), center = (w*0.5, h*0.5), max_radius = min(h,w)*0.5`).
/// Reads BGRA directly without slicing/copying channels and caches the `(h, w)` bilinear remap LUT in TLS.
pub(crate) fn warp_polar_annulus_cone_bgr3_into(
    src: ArrayView3<'_, u8>,
    dst: &mut [u8; CONE_POLAR_H * CONE_POLAR_W * 3],
) -> bool {
    let (h, w, c) = src.dim();
    if (c != 3 && c != 4)
        || h < 2
        || w < 2
        || h > u16::MAX as usize
        || w > u16::MAX as usize
    {
        return false;
    }
    CONE_WARP_LUT.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.as_ref().is_none_or(|l| l.h != h || l.w != w) {
            *borrow = Some(build_cone_warp_lut(h, w));
        }
        let lut = borrow.as_ref().expect("cone warp lut populated");

        #[inline(always)]
        fn write_bilinear_3(
            dst_px: &mut [u8; 3],
            r0: &[u8],
            r1: &[u8],
            x0: usize,
            ax: f32,
            ay: f32,
            px_stride: usize,
        ) {
            let p0 = x0 * px_stride;
            let p1 = p0 + px_stride;
            let top0 = r0[p0] as f32 + ax * (r0[p1] as f32 - r0[p0] as f32);
            let bot0 = r1[p0] as f32 + ax * (r1[p1] as f32 - r1[p0] as f32);
            dst_px[0] = (top0 + ay * (bot0 - top0) + 0.5) as u8;

            let top1 = r0[p0 + 1] as f32 + ax * (r0[p1 + 1] as f32 - r0[p0 + 1] as f32);
            let bot1 = r1[p0 + 1] as f32 + ax * (r1[p1 + 1] as f32 - r1[p0 + 1] as f32);
            dst_px[1] = (top1 + ay * (bot1 - top1) + 0.5) as u8;

            let top2 = r0[p0 + 2] as f32 + ax * (r0[p1 + 2] as f32 - r0[p0 + 2] as f32);
            let bot2 = r1[p0 + 2] as f32 + ax * (r1[p1 + 2] as f32 - r1[p0 + 2] as f32);
            dst_px[2] = (top2 + ay * (bot2 - top2) + 0.5) as u8;
        }

        let dst_chunks = dst.as_chunks_mut::<3>().0;
        if let Some(s) = src.as_slice() {
            let row_stride = w * c;
            if c == 3 {
                for (dst_px, e) in dst_chunks.iter_mut().zip(lut.entries.iter()) {
                    if e.x0 == u16::MAX {
                        continue;
                    }
                    let y0 = e.y0 as usize * row_stride;
                    let r0 = &s[y0..y0 + row_stride];
                    let r1 = &s[y0 + row_stride..y0 + 2 * row_stride];
                    write_bilinear_3(dst_px, r0, r1, e.x0 as usize, e.ax, e.ay, 3);
                }
            } else {
                for (dst_px, e) in dst_chunks.iter_mut().zip(lut.entries.iter()) {
                    if e.x0 == u16::MAX {
                        continue;
                    }
                    let y0 = e.y0 as usize * row_stride;
                    let r0 = &s[y0..y0 + row_stride];
                    let r1 = &s[y0 + row_stride..y0 + 2 * row_stride];
                    write_bilinear_3(dst_px, r0, r1, e.x0 as usize, e.ax, e.ay, 4);
                }
            }
        } else {
            let strides = src.strides();
            let can_row_slice = strides[1] == c as isize && strides[2] == 1 && h <= 1024;
            if can_row_slice {
                let mut rows: [Option<&[u8]>; 1024] = [None; 1024];
                for (y, slot) in rows[..h].iter_mut().enumerate() {
                    *slot = src.index_axis(Axis(0), y).to_slice();
                }
                if rows[..h].iter().all(|r| r.is_some()) {
                    for (dst_px, e) in dst_chunks.iter_mut().zip(lut.entries.iter()) {
                        if e.x0 == u16::MAX {
                            continue;
                        }
                        let y0 = e.y0 as usize;
                        let r0 = rows[y0].unwrap();
                        let r1 = rows[y0 + 1].unwrap();
                        write_bilinear_3(dst_px, r0, r1, e.x0 as usize, e.ax, e.ay, c);
                    }
                } else {
                    for (dst_px, e) in dst_chunks.iter_mut().zip(lut.entries.iter()) {
                        if e.x0 == u16::MAX {
                            continue;
                        }
                        let x0 = e.x0 as usize;
                        let y0 = e.y0 as usize;
                        for (ch, slot) in dst_px.iter_mut().enumerate() {
                            let top = src[[y0, x0, ch]] as f32
                                + e.ax * (src[[y0, x0 + 1, ch]] as f32 - src[[y0, x0, ch]] as f32);
                            let bot = src[[y0 + 1, x0, ch]] as f32
                                + e.ax
                                    * (src[[y0 + 1, x0 + 1, ch]] as f32
                                        - src[[y0 + 1, x0, ch]] as f32);
                            *slot = (top + e.ay * (bot - top) + 0.5) as u8;
                        }
                    }
                }
            } else {
                for (dst_px, e) in dst_chunks.iter_mut().zip(lut.entries.iter()) {
                    if e.x0 == u16::MAX {
                        continue;
                    }
                    let x0 = e.x0 as usize;
                    let y0 = e.y0 as usize;
                    for (ch, slot) in dst_px.iter_mut().enumerate() {
                        let top = src[[y0, x0, ch]] as f32
                            + e.ax * (src[[y0, x0 + 1, ch]] as f32 - src[[y0, x0, ch]] as f32);
                        let bot = src[[y0 + 1, x0, ch]] as f32
                            + e.ax * (src[[y0 + 1, x0 + 1, ch]] as f32 - src[[y0 + 1, x0, ch]] as f32);
                        *slot = (top + e.ay * (bot - top) + 0.5) as u8;
                    }
                }
            }
        }

        for &(idx, sx, sy) in &lut.fallbacks {
            for (ch, slot) in dst_chunks[idx].iter_mut().enumerate() {
                *slot = sample_u8_hwc(src, sx, sy, ch, Interpolation::Linear, BorderMode::Constant(0.0));
            }
        }
        true
    })
}

/// Polar remap (`WARP_POLAR_LINEAR | INTER_LINEAR`) on 2D `u8` matching `cv2.warpPolar`:
/// `rho = x * max_radius / dst_w`, `phi = y * 2pi / dst_h`, `phi = 0` at `+X`, CW in image coords.
pub fn warp_polar_linear_u8(
    src: ArrayView2<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    center: (f64, f64),
    max_radius: f64,
    interp: Interpolation,
) -> CvResult<Array2<u8>> {
    warp_polar_annulus_u8(src, dst_w, dst_h, (0, dst_w), center, max_radius, interp)
}

/// Polar remap (`WARP_POLAR_LINEAR | INTER_LINEAR`) restricted to radial slice `rad_range = (r_start, r_end)`
/// out of `dst_w` total radial bins, avoiding wasted work outside the annulus.
pub fn warp_polar_annulus_u8_hwc(
    src: ArrayView3<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    rad_range: (usize, usize),
    center: (f64, f64),
    max_radius: f64,
    interp: Interpolation,
) -> CvResult<Array3<u8>> {
    let (r_start, r_end) = rad_range;
    let (h, w, c) = src.dim();
    if h == 0 || w == 0 || c == 0 || dst_w == 0 || dst_h == 0 || max_radius <= 0.0 || r_start >= r_end || r_end > dst_w {
        return Err(CvError::EmptyInput("warp_polar_annulus_u8_hwc invalid dims".into()));
    }
    let src_contig;
    let s = if let Some(sl) = src.as_slice() {
        sl
    } else {
        src_contig = src.to_owned();
        src_contig.as_slice().unwrap()
    };
    let out_w = r_end - r_start;
    let (cx, cy) = center;
    let k_angle = (2.0 * std::f64::consts::PI) / dst_h as f64;
    let k_mag = max_radius / dst_w as f64;
    let mut rho_stack = [0.0f64; 128];
    let rho_vec;
    let rhos: &[f64] = if out_w <= 128 {
        for (i, d) in rho_stack[..out_w].iter_mut().enumerate() {
            *d = (r_start + i) as f64 * k_mag;
        }
        &rho_stack[..out_w]
    } else {
        rho_vec = (r_start..r_end).map(|dx| dx as f64 * k_mag).collect::<Vec<_>>();
        &rho_vec
    };
    let sc_tbl = (dst_h == 512 || dst_h == 128).then(sin_cos_table_512);
    let sc_step = if dst_h == 128 { 4 } else { 1 };
    let w_lim = (w - 1) as f64;
    let h_lim = (h - 1) as f64;
    let row_stride = w * c;
    let nearest = matches!(interp, Interpolation::Nearest);
    let mut out = Array3::<u8>::zeros((dst_h, out_w, c));
    let dst_s = out.as_slice_mut().unwrap();

    if c == 3 && !nearest {
        for dy in 0..dst_h {
            let (sin_p, cos_p) = match sc_tbl {
                Some(t) => t[dy * sc_step],
                None => (dy as f64 * k_angle).sin_cos(),
            };
            let out_row = &mut dst_s[dy * out_w * 3..(dy + 1) * out_w * 3];
            for (ox, &rho) in rhos.iter().enumerate() {
                let sx = cx + rho * cos_p;
                let sy = cy + rho * sin_p;
                let out_px = &mut out_row[ox * 3..ox * 3 + 3];
                if sx >= 0.0 && sx < w_lim && sy >= 0.0 && sy < h_lim {
                    let x0 = sx as usize;
                    let y0 = sy as usize;
                    let ax = (sx - x0 as f64) as f32;
                    let ay = (sy - y0 as f64) as f32;
                    let i00 = y0 * row_stride + x0 * 3;
                    let i01 = i00 + row_stride;
                    let top0 = s[i00] as f32 + ax * (s[i00 + 3] as f32 - s[i00] as f32);
                    let bot0 = s[i01] as f32 + ax * (s[i01 + 3] as f32 - s[i01] as f32);
                    out_px[0] = (top0 + ay * (bot0 - top0) + 0.5) as u8;

                    let top1 = s[i00 + 1] as f32 + ax * (s[i00 + 4] as f32 - s[i00 + 1] as f32);
                    let bot1 = s[i01 + 1] as f32 + ax * (s[i01 + 4] as f32 - s[i01 + 1] as f32);
                    out_px[1] = (top1 + ay * (bot1 - top1) + 0.5) as u8;

                    let top2 = s[i00 + 2] as f32 + ax * (s[i00 + 5] as f32 - s[i00 + 2] as f32);
                    let bot2 = s[i01 + 2] as f32 + ax * (s[i01 + 5] as f32 - s[i01 + 2] as f32);
                    out_px[2] = (top2 + ay * (bot2 - top2) + 0.5) as u8;
                } else {
                    for (ch, dst_v) in out_px.iter_mut().enumerate() {
                        *dst_v = sample_u8_hwc(src, sx, sy, ch, interp, BorderMode::Constant(0.0));
                    }
                }
            }
        }
        return Ok(out);
    }

    for dy in 0..dst_h {
        let (sin_p, cos_p) = match sc_tbl {
            Some(t) => t[dy * sc_step],
            None => (dy as f64 * k_angle).sin_cos(),
        };
        let out_row = &mut dst_s[dy * out_w * c..(dy + 1) * out_w * c];
        for (ox, &rho) in rhos.iter().enumerate() {
            let sx = cx + rho * cos_p;
            let sy = cy + rho * sin_p;
            let out_px = &mut out_row[ox * c..(ox + 1) * c];
            if !nearest && sx >= 0.0 && sx < w_lim && sy >= 0.0 && sy < h_lim {
                let x0 = sx as usize;
                let y0 = sy as usize;
                let ax = (sx - x0 as f64) as f32;
                let ay = (sy - y0 as f64) as f32;
                let i00 = y0 * row_stride + x0 * c;
                let i10 = i00 + c;
                let i01 = i00 + row_stride;
                let i11 = i01 + c;
                for ch in 0..c {
                    let v00 = s[i00 + ch] as f32;
                    let v10 = s[i10 + ch] as f32;
                    let v01 = s[i01 + ch] as f32;
                    let v11 = s[i11 + ch] as f32;
                    let top = v00 + ax * (v10 - v00);
                    let bot = v01 + ax * (v11 - v01);
                    out_px[ch] = (top + ay * (bot - top) + 0.5) as u8;
                }
            } else {
                for (ch, dst_v) in out_px.iter_mut().enumerate() {
                    *dst_v = sample_u8_hwc(src, sx, sy, ch, interp, BorderMode::Constant(0.0));
                }
            }
        }
    }
    Ok(out)
}

/// Polar remap (`WARP_POLAR_LINEAR | INTER_LINEAR`) on 3D `(H, W, C)` `u8` matching `cv2.warpPolar`.
pub fn warp_polar_linear_u8_hwc(
    src: ArrayView3<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    center: (f64, f64),
    max_radius: f64,
    interp: Interpolation,
) -> CvResult<Array3<u8>> {
    warp_polar_annulus_u8_hwc(src, dst_w, dst_h, (0, dst_w), center, max_radius, interp)
}

/// Log-polar remap (`WARP_POLAR_LOG`) on 2D `u8`:
/// `rho = exp(x * ln(max_radius) / dst_w) - 1`, `phi = y * 2pi / dst_h`.
pub fn warp_polar_log_u8(
    src: ArrayView2<'_, u8>,
    dst_w: usize,
    dst_h: usize,
    center: (f64, f64),
    max_radius: f64,
    interp: Interpolation,
) -> CvResult<Array2<u8>> {
    let (h, w) = src.dim();
    if h == 0 || w == 0 || dst_w == 0 || dst_h == 0 || max_radius <= 1.0 {
        return Err(CvError::EmptyInput("warp_polar_log_u8 invalid dims".into()));
    }
    let (cx, cy) = center;
    let k_angle = (2.0 * std::f64::consts::PI) / dst_h as f64;
    let k_mag = max_radius.ln() / dst_w as f64;
    let mut out = Array2::<u8>::zeros((dst_h, dst_w));
    for dy in 0..dst_h {
        let phi = dy as f64 * k_angle;
        let (sin_p, cos_p) = phi.sin_cos();
        for dx in 0..dst_w {
            let rho = (dx as f64 * k_mag).exp() - 1.0;
            let sx = cx + rho * cos_p;
            let sy = cy + rho * sin_p;
            out[[dy, dx]] = sample_u8_2d(src, sx, sy, interp, BorderMode::Constant(0.0));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_matrix_and_inverse_roundtrip() {
        let m = get_rotation_matrix_2d((50.0, 50.0), 37.0, 1.0);
        let inv = invert_affine_transform(&m).unwrap();
        // M * inv should map (12, 34) back to (12, 34)
        let x1 = m[0] * 12.0 + m[1] * 34.0 + m[2];
        let y1 = m[3] * 12.0 + m[4] * 34.0 + m[5];
        let x2 = inv[0] * x1 + inv[1] * y1 + inv[2];
        let y2 = inv[3] * x1 + inv[4] * y1 + inv[5];
        assert!((x2 - 12.0).abs() < 1e-6);
        assert!((y2 - 34.0).abs() < 1e-6);
    }

    #[test]
    fn warp_polar_east_ray_aligns_at_phi_zero() {
        let mut img = Array2::<u8>::zeros((64, 64));
        for x in 32..60 {
            img[[32, x]] = 200;
        }
        let polar = warp_polar_linear_u8(
            img.view(),
            32,
            64,
            (32.0, 32.0),
            32.0,
            Interpolation::Linear,
        )
        .unwrap();
        // phi = 0 is row 0 (+X East)
        assert!(polar[[0, 16]] > 150);
        assert_eq!(polar[[32, 16]], 0);
    }

    #[test]
    fn warp_polar_log_starts_at_center_minus_one() {
        let mut img = Array2::<u8>::zeros((256, 256));
        for y in 0..256 {
            for x in 0..256 {
                img[[y, x]] = x as u8;
            }
        }
        let logp = warp_polar_log_u8(
            img.view(),
            64,
            180,
            (128.0, 128.0),
            100.0,
            Interpolation::Nearest,
        )
        .unwrap();
        // At phi=0 (row 0), dx=0 has rho = exp(0) - 1 = 0 -> sx = 128
        assert_eq!(logp[[0, 0]], 128);
        // At dx=32, rho = sqrt(100) - 1 = 9 -> sx = 137
        assert_eq!(logp[[0, 32]], 137);
    }

    #[test]
    fn warp_affine_and_polar_fast_paths_match_sample_u8_exact() {
        let img = Array2::from_shape_fn((64, 64), |(y, x)| ((y * 19 + x * 37) % 256) as u8);
        let m = get_rotation_matrix_2d((31.5, 31.5), 23.5, 1.0);
        let inv_m = invert_affine_transform(&m).unwrap();
        let warped = warp_affine_u8(
            img.view(),
            &m,
            64,
            64,
            Interpolation::Linear,
            false,
            BorderMode::Replicate,
        )
        .unwrap();
        for dy in 0..64 {
            for dx in 0..64 {
                let sx = inv_m[0] * dx as f64 + inv_m[1] * dy as f64 + inv_m[2];
                let sy = inv_m[3] * dx as f64 + inv_m[4] * dy as f64 + inv_m[5];
                let ref_px = sample_u8_2d(
                    img.view(),
                    sx,
                    sy,
                    Interpolation::Linear,
                    BorderMode::Replicate,
                );
                assert_eq!(warped[[dy, dx]], ref_px, "({dy},{dx})");
            }
        }
        let hwc = Array3::from_shape_fn((96, 96, 3), |(y, x, c)| {
            ((y * 29 + x * 43 + c * 71) % 256) as u8
        });
        let p_fast = warp_polar_annulus_u8_hwc(
            hwc.view(),
            128,
            512,
            (26, 102),
            (48.0, 48.0),
            48.0,
            Interpolation::Linear,
        )
        .unwrap();
        assert_eq!(p_fast.dim(), (512, 76, 3));
        // Spot-check row 137 against direct trigonometric sample
        let phi = 137.0 * ((2.0 * std::f64::consts::PI) / 512.0);
        let (sin_p, cos_p) = phi.sin_cos();
        let rho = 40.0 * (48.0 / 128.0);
        let sx = 48.0 + rho * cos_p;
        let sy = 48.0 + rho * sin_p;
        for ch in 0..3 {
            let x0 = sx as usize;
            let y0 = sy as usize;
            let ax = (sx - x0 as f64) as f32;
            let ay = (sy - y0 as f64) as f32;
            let top = hwc[[y0, x0, ch]] as f32
                + ax * (hwc[[y0, x0 + 1, ch]] as f32 - hwc[[y0, x0, ch]] as f32);
            let bot = hwc[[y0 + 1, x0, ch]] as f32
                + ax * (hwc[[y0 + 1, x0 + 1, ch]] as f32 - hwc[[y0 + 1, x0, ch]] as f32);
            let exp_px = (top + ay * (bot - top) + 0.5) as u8;
            assert_eq!(p_fast[[137, 40 - 26, ch]], exp_px);
        }

        // Parity: warp_polar_annulus_cone_bgr3_into (BGR3, BGRA4, strided rectangular crop)
        let mut cone_buf = [0u8; 512 * 76 * 3];
        let bgr_sq = Array3::from_shape_fn((180, 180, 3), |(y, x, c)| {
            ((y * 17 + x * 31 + c * 53) % 256) as u8
        });
        assert!(warp_polar_annulus_cone_bgr3_into(bgr_sq.view(), &mut cone_buf));
        let ref_sq = warp_polar_annulus_u8_hwc(
            bgr_sq.view(),
            128,
            512,
            (26, 102),
            (90.0, 90.0),
            90.0,
            Interpolation::Linear,
        )
        .unwrap();
        assert_eq!(&cone_buf[..], ref_sq.as_slice().unwrap());

        let bgra_full = Array3::from_shape_fn((300, 360, 4), |(y, x, c)| {
            ((y * 23 + x * 19 + c * 41) % 256) as u8
        });
        let crop_bgra = bgra_full.slice(ndarray::s![40..180, 50..191, ..]);
        assert!(warp_polar_annulus_cone_bgr3_into(crop_bgra, &mut cone_buf));
        let ref_crop = warp_polar_annulus_u8_hwc(
            bgra_full.slice(ndarray::s![40..180, 50..191, 0..3]),
            128,
            512,
            (26, 102),
            (141.0 * 0.5, 140.0 * 0.5),
            70.0,
            Interpolation::Linear,
        )
        .unwrap();
        assert_eq!(&cone_buf[..], ref_crop.as_slice().unwrap());

        // Parity: warp_polar_annulus_u8_into with dst_h == 128
        let gray_sq = Array2::from_shape_fn((64, 64), |(y, x)| ((y * 13 + x * 7) % 256) as u8);
        let ref_128 = warp_polar_annulus_u8(
            gray_sq.view(),
            24,
            128,
            (9, 24),
            (31.5, 31.5),
            30.0,
            Interpolation::Linear,
        )
        .unwrap();
        let mut buf_128 = [0u8; 128 * 15];
        warp_polar_annulus_u8_into(
            gray_sq.view(),
            PolarAnnulusSpec {
                dst_w: 24,
                dst_h: 128,
                rad_range: (9, 24),
                center: (31.5, 31.5),
                max_radius: 30.0,
                interp: Interpolation::Linear,
            },
            &mut buf_128,
        )
        .unwrap();
        assert_eq!(&buf_128[..], ref_128.as_slice().unwrap());

        // Parity: axis-aligned warp_affine_u8 against sample_u8_2d (forward, inverse, Y-reflect, borders)
        let src_aff = Array2::from_shape_fn((97, 113), |(y, x)| ((y * 19 + x * 37) % 256) as u8);
        let mats = [
            ([0.85, 0.0, -3.25, 0.0, 0.85, 4.75], true),
            ([1.37, 0.0, 12.4, 0.0, -1.37, 88.2], true),
            ([0.5, 0.0, 5.0, 0.0, 0.5, -2.0], false),
        ];
        for (m, inv_map) in mats {
            let dst_w = 120usize;
            let dst_h = 104usize;
            let got = warp_affine_u8(
                src_aff.view(),
                &m,
                dst_w,
                dst_h,
                Interpolation::Linear,
                inv_map,
                BorderMode::Constant(0.0),
            )
            .unwrap();
            let eff_m = if inv_map {
                m
            } else {
                invert_affine_transform(&m).unwrap()
            };
            for dy in 0..dst_h {
                for dx in 0..dst_w {
                    let sx = eff_m[0] * dx as f64 + eff_m[1] * dy as f64 + eff_m[2];
                    let sy = eff_m[3] * dx as f64 + eff_m[4] * dy as f64 + eff_m[5];
                    let exp = sample_u8_2d(
                        src_aff.view(),
                        sx,
                        sy,
                        Interpolation::Linear,
                        BorderMode::Constant(0.0),
                    );
                    assert_eq!(got[[dy, dx]], exp, "axis-aligned warp mismatch at ({dx},{dy})");
                }
            }
        }
    }
}
