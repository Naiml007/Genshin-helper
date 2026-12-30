//! Clean minimap preprocessing (`ADAPT_IDEA` from BetterGI `MaskCalculator`, GPL-3.0 -> clean Rust math):
//! inverse-alpha de-blending for the 90-degree camera cone & radial rim vignette,
//! dynamic pin/waypoint icon masking, and radial teal cave-border interior masking.

use crate::heading360::shortest_angle_delta;
use crate::ops::resize::resize_u8_hwc_area_to_bgr3;
use ndarray::{Array2, ArrayView2, ArrayView3, s};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::OnceLock;

#[derive(Default)]
struct CleanIconScratch {
    seeds: Vec<u8>,
    white_px: Vec<u8>,
    horiz: Vec<u8>,
    near_white: Vec<u8>,
    col_cnt: Vec<u32>,
    visited: Vec<bool>,
    queue: Vec<usize>,
    comp_pts: Vec<(usize, usize)>,
    kept_pts: Vec<(usize, usize)>,
}

thread_local! {
    static CLEAN_ICON_SCRATCH: RefCell<CleanIconScratch> = RefCell::new(CleanIconScratch::default());
}

const MAX_CAVE_LUT_ENTRIES: usize = 16;

struct CavePolarLut {
    target_sz: usize,
    /// `(rad, sec)` where `sec == 255` indicates `rad < r_start` (never masked).
    entries: Vec<(f64, u8)>,
}

thread_local! {
    static CAVE_POLAR_LUTS: RefCell<VecDeque<CavePolarLut>> = const { RefCell::new(VecDeque::new()) };
}

pub(crate) fn release_thread_scratch() {
    let _ = CLEAN_ICON_SCRATCH.try_with(|cell| {
        if let Ok(mut sc) = cell.try_borrow_mut() {
            *sc = CleanIconScratch::default();
        }
    });
    let _ = CAVE_POLAR_LUTS.try_with(|cell| {
        if let Ok(mut luts) = cell.try_borrow_mut() {
            *luts = VecDeque::new();
        }
    });
}

fn cave_ray_sin_cos() -> &'static [(f64, f64); 72] {
    static TBL: OnceLock<[(f64, f64); 72]> = OnceLock::new();
    TBL.get_or_init(|| {
        let k_ang = std::f64::consts::TAU / 72.0;
        std::array::from_fn(|sec| (sec as f64 * k_ang).sin_cos())
    })
}

fn build_cave_polar_lut(target_sz: usize) -> CavePolarLut {
    const N_RAYS: usize = 72;
    let cx = (target_sz - 1) as f64 * 0.5;
    let cy = (target_sz - 1) as f64 * 0.5;
    let r_max = target_sz as f64 * 0.5;
    let r_start = 0.18 * r_max;
    let k_ang = std::f64::consts::TAU / (N_RAYS as f64);
    let mut entries = Vec::with_capacity(target_sz * target_sz);
    for y in 0..target_sz {
        let dy = y as f64 - cy;
        for x in 0..target_sz {
            let dx = x as f64 - cx;
            let rad = dx.hypot(dy);
            if rad < r_start {
                entries.push((rad, 255));
            } else {
                let theta = dx.atan2(-dy).rem_euclid(std::f64::consts::TAU);
                let sec = ((theta / k_ang).round() as usize) % N_RAYS;
                entries.push((rad, sec as u8));
            }
        }
    }
    CavePolarLut { target_sz, entries }
}

/// Mathematically inverts Genshin's translucent white 90-degree camera view cone and outer
/// dark radial vignette on a grayscale minimap square inside the `[0.16, 0.88]` annulus.
pub fn deblend_camera_cone_and_vignette_u8(
    gray: ArrayView2<'_, u8>,
    cone_cw_deg: Option<f64>,
) -> Array2<u8> {
    let (h, w) = gray.dim();
    let mut out = gray.to_owned();
    if h < 8 || w < 8 {
        return out;
    }
    let cx = (w - 1) as f64 * 0.5;
    let cy = (h - 1) as f64 * 0.5;
    let r_max = h.min(w) as f64 * 0.5;
    let r_in_guard_sq = (0.1599 * r_max) * (0.1599 * r_max);
    let r_out_guard_sq = (0.8801 * r_max) * (0.8801 * r_max);
    let cone_ang = cone_cw_deg.filter(|a| a.is_finite());
    let cone_trig = cone_ang.map(|c| {
        let (sin_c, cos_c) = c.to_radians().sin_cos();
        let cos_45_5 = (45.5f64).to_radians().cos();
        (c, sin_c, cos_c, cos_45_5)
    });

    let out_s = out.as_slice_mut().expect("contiguous out");
    if let Some(gs) = gray.as_slice() {
        for y in 0..h {
            let dy = y as f64 - cy;
            let dy_sq = dy * dy;
            let row_off = y * w;
            let g_row = &gs[row_off..row_off + w];
            let o_row = &mut out_s[row_off..row_off + w];
            for x in 0..w {
                let dx = x as f64 - cx;
                let d2 = dx * dx + dy_sq;
                if d2 < r_in_guard_sq || d2 > r_out_guard_sq {
                    continue;
                }
                let r = d2.sqrt();
                let r_norm = r / r_max;
                if !(0.16..=0.88).contains(&r_norm) {
                    continue;
                }
                let mut v = g_row[x] as f64;
                if let Some((c_deg, sin_c, cos_c, cos_lim)) = cone_trig
                    && (dx * sin_c - dy * cos_c) >= r * cos_lim
                {
                    let px_deg = dx.atan2(-dy).to_degrees();
                    let d_ang = shortest_angle_delta(px_deg, c_deg).abs();
                    if d_ang <= 45.0 {
                        let a_rad = (0.44 - 0.50 * r_norm).clamp(0.0, 0.40);
                        let taper = if d_ang <= 38.0 {
                            1.0
                        } else {
                            (45.0 - d_ang) / 7.0
                        };
                        let a = (a_rad * taper).clamp(0.0, 0.45);
                        v = ((v - 255.0 * a) / (1.0 - a)).clamp(0.0, 255.0);
                    }
                }
                if r_norm > 0.74 {
                    let t = ((r_norm - 0.74) / 0.16).clamp(0.0, 1.0);
                    let vig = (1.0 - 0.27 * t).max(0.70);
                    v = (v / vig).clamp(0.0, 255.0);
                }
                o_row[x] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    } else {
        for y in 0..h {
            let dy = y as f64 - cy;
            let dy_sq = dy * dy;
            let o_row = &mut out_s[y * w..(y + 1) * w];
            for x in 0..w {
                let dx = x as f64 - cx;
                let d2 = dx * dx + dy_sq;
                if d2 < r_in_guard_sq || d2 > r_out_guard_sq {
                    continue;
                }
                let r = d2.sqrt();
                let r_norm = r / r_max;
                if !(0.16..=0.88).contains(&r_norm) {
                    continue;
                }
                let mut v = gray[[y, x]] as f64;
                if let Some((c_deg, sin_c, cos_c, cos_lim)) = cone_trig
                    && (dx * sin_c - dy * cos_c) >= r * cos_lim
                {
                    let px_deg = dx.atan2(-dy).to_degrees();
                    let d_ang = shortest_angle_delta(px_deg, c_deg).abs();
                    if d_ang <= 45.0 {
                        let a_rad = (0.44 - 0.50 * r_norm).clamp(0.0, 0.40);
                        let taper = if d_ang <= 38.0 {
                            1.0
                        } else {
                            (45.0 - d_ang) / 7.0
                        };
                        let a = (a_rad * taper).clamp(0.0, 0.45);
                        v = ((v - 255.0 * a) / (1.0 - a)).clamp(0.0, 255.0);
                    }
                }
                if r_norm > 0.74 {
                    let t = ((r_norm - 0.74) / 0.16).clamp(0.0, 1.0);
                    let vig = (1.0 - 0.27 * t).max(0.70);
                    v = (v / vig).clamp(0.0, 255.0);
                }
                o_row[x] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Masks neutral white pins/quest icons and saturated cyan teleport waypoints (`0`),
/// leaving terrain pixels active (`255`) with a 1-px morphological guard against icon halos.
/// When `include_white` is false, only saturated cyan waypoint markers are masked (preserving
/// neutral white terrain landmarks for Sobel edge matching).
pub fn compute_minimap_icon_mask_with_white(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
) -> Array2<u8> {
    compute_minimap_icon_mask_with_halo(bgr, target_sz, include_white, false)
}

fn compute_minimap_icon_mask_from_resized(
    src: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
    expand_compact_icon_halos: bool,
) -> Array2<u8> {
    let mut raw = Array2::<u8>::from_elem((target_sz, target_sz), 255u8);
    let do_halo = expand_compact_icon_halos && target_sz >= 24;

    if !do_halo {
        {
            let raw_s = raw.as_slice_mut().expect("contiguous raw");
            if let Some(ss) = src.as_slice() {
                for (dst, px) in raw_s.iter_mut().zip(ss.as_chunks::<3>().0) {
                    let b = px[0];
                    let g = px[1];
                    let r = px[2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    let is_white_icon = include_white && cmax >= 210 && (cmax - cmin) <= 38;
                    let is_cyan_icon =
                        b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
                    if is_white_icon || is_cyan_icon {
                        *dst = 0;
                    }
                }
            } else {
                for y in 0..target_sz {
                    let row = &mut raw_s[y * target_sz..(y + 1) * target_sz];
                    for (x, dst) in row.iter_mut().enumerate() {
                        let b = src[[y, x, 0]];
                        let g = src[[y, x, 1]];
                        let r = src[[y, x, 2]];
                        let cmax = b.max(g).max(r);
                        let cmin = b.min(g).min(r);
                        let is_white_icon = include_white && cmax >= 210 && (cmax - cmin) <= 38;
                        let is_cyan_icon =
                            b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
                        if is_white_icon || is_cyan_icon {
                            *dst = 0;
                        }
                    }
                }
            }
        }

        let mut out = raw.clone();
        let raw_s = raw.as_slice().expect("contiguous raw");
        let out_s = out.as_slice_mut().expect("contiguous out");
        for y in 0..target_sz {
            let off = y * target_sz;
            for x in 0..target_sz {
                let idx = off + x;
                if raw_s[idx] == 0 {
                    continue;
                }
                let up = y == 0 || raw_s[idx - target_sz] != 0;
                let dn = y + 1 >= target_sz || raw_s[idx + target_sz] != 0;
                let lf = x == 0 || raw_s[idx - 1] != 0;
                let rt = x + 1 >= target_sz || raw_s[idx + 1] != 0;
                if !(up && dn && lf && rt) {
                    out_s[idx] = 0;
                }
            }
        }
        return out;
    }

    CLEAN_ICON_SCRATCH.with(|cell| {
        let sc = &mut *cell.borrow_mut();
        let n_px = target_sz * target_sz;
        let cx = (target_sz - 1) as f64 * 0.5;
        let r_max = target_sz as f64 * 0.5;
        let r_min_sq = (0.18 * r_max) * (0.18 * r_max);
        sc.seeds.clear();
        sc.seeds.resize(n_px, 0);
        sc.white_px.clear();
        sc.white_px.resize(n_px, 0);

        let mut any_seed = false;
        {
            let raw_s = raw.as_slice_mut().expect("contiguous raw");
            let CleanIconScratch {
                white_px, seeds, ..
            } = sc;
            if let Some(ss) = src.as_slice() {
                for y in 0..target_sz {
                    let dy = y as f64 - cx;
                    let dy_sq = dy * dy;
                    let row_off = y * target_sz;
                    let r_row = &mut raw_s[row_off..row_off + target_sz];
                    let w_row = &mut white_px[row_off..row_off + target_sz];
                    let s_row = &mut seeds[row_off..row_off + target_sz];
                    let px_row = &ss[row_off * 3..(row_off + target_sz) * 3];
                    for (x, px) in px_row.as_chunks::<3>().0.iter().enumerate() {
                        let b = px[0];
                        let g = px[1];
                        let r = px[2];
                        let cmax = b.max(g).max(r);
                        let cmin = b.min(g).min(r);
                        let is_white_icon = include_white && cmax >= 210 && (cmax - cmin) <= 38;
                        let is_cyan_icon =
                            b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
                        if is_white_icon || is_cyan_icon {
                            r_row[x] = 0;
                        }
                        if cmax >= 215 && (cmax - cmin) <= 45 {
                            w_row[x] = 1;
                        }
                        if b >= 175 && r <= 135 {
                            let is_blue_quest =
                                b >= 185 && g <= 210 && b.saturating_sub(r) >= 70;
                            if is_cyan_icon || is_blue_quest {
                                let dx = x as f64 - cx;
                                if dx * dx + dy_sq >= r_min_sq {
                                    s_row[x] = 1;
                                    any_seed = true;
                                }
                            }
                        }
                    }
                }
            } else {
                for y in 0..target_sz {
                    let dy = y as f64 - cx;
                    let dy_sq = dy * dy;
                    let row_off = y * target_sz;
                    for x in 0..target_sz {
                        let b = src[[y, x, 0]];
                        let g = src[[y, x, 1]];
                        let r = src[[y, x, 2]];
                        let cmax = b.max(g).max(r);
                        let cmin = b.min(g).min(r);
                        let idx = row_off + x;
                        let is_white_icon = include_white && cmax >= 210 && (cmax - cmin) <= 38;
                        let is_cyan_icon =
                            b >= 175 && g >= 175 && r <= 125 && b.max(g).saturating_sub(r) >= 75;
                        if is_white_icon || is_cyan_icon {
                            raw_s[idx] = 0;
                        }
                        if cmax >= 215 && (cmax - cmin) <= 45 {
                            white_px[idx] = 1;
                        }
                        if b >= 175 && r <= 135 {
                            let is_blue_quest =
                                b >= 185 && g <= 210 && b.saturating_sub(r) >= 70;
                            if is_cyan_icon || is_blue_quest {
                                let dx = x as f64 - cx;
                                if dx * dx + dy_sq >= r_min_sq {
                                    seeds[idx] = 1;
                                    any_seed = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3x3 cross erosion of valid terrain pixels dilates masked icons by 1 px cleanly.
        let mut out = raw.clone();
        let raw_s = raw.as_slice().expect("contiguous raw");
        let out_s = out.as_slice_mut().expect("contiguous out");
        for y in 0..target_sz {
            let off = y * target_sz;
            for x in 0..target_sz {
                let idx = off + x;
                if raw_s[idx] == 0 {
                    continue;
                }
                let up = y == 0 || raw_s[idx - target_sz] != 0;
                let dn = y + 1 >= target_sz || raw_s[idx + target_sz] != 0;
                let lf = x == 0 || raw_s[idx - 1] != 0;
                let rt = x + 1 >= target_sz || raw_s[idx + 1] != 0;
                if !(up && dn && lf && rt) {
                    out_s[idx] = 0;
                }
            }
        }

        if !any_seed {
            return out;
        }

        // Separable Chebyshev dilation of bright-white icon outlines (row-major).
        let nw_r = ((target_sz as f64 * 0.025).round() as usize).max(2);
        sc.horiz.clear();
        sc.horiz.resize(n_px, 0);
        sc.near_white.clear();
        sc.near_white.resize(n_px, 0);
        sc.col_cnt.clear();
        sc.col_cnt.resize(target_sz, 0);
        {
            let CleanIconScratch {
                white_px,
                horiz,
                near_white,
                col_cnt,
                ..
            } = sc;
            for y in 0..target_sz {
                let row_off = y * target_sz;
                let w_row = &white_px[row_off..row_off + target_sz];
                let h_row = &mut horiz[row_off..row_off + target_sz];
                let mut sum = 0u32;
                for &wv in &w_row[..=(nw_r.min(target_sz - 1))] {
                    sum += wv as u32;
                }
                for x in 0..target_sz {
                    if sum > 0 {
                        h_row[x] = 1;
                    }
                    if x >= nw_r {
                        sum -= w_row[x - nw_r] as u32;
                    }
                    let x_add = x + nw_r + 1;
                    if x_add < target_sz {
                        sum += w_row[x_add] as u32;
                    }
                }
            }
            for y0 in 0..=(nw_r.min(target_sz - 1)) {
                let h_row = &horiz[y0 * target_sz..(y0 + 1) * target_sz];
                for (c, &hv) in col_cnt.iter_mut().zip(h_row.iter()) {
                    *c += hv as u32;
                }
            }
            for y in 0..target_sz {
                let nw_row = &mut near_white[y * target_sz..(y + 1) * target_sz];
                for (nw, &c) in nw_row.iter_mut().zip(col_cnt.iter()) {
                    if c > 0 {
                        *nw = 1;
                    }
                }
                if y >= nw_r {
                    let rem_row = &horiz[(y - nw_r) * target_sz..(y - nw_r + 1) * target_sz];
                    for (c, &hv) in col_cnt.iter_mut().zip(rem_row.iter()) {
                        *c -= hv as u32;
                    }
                }
                let y_add = y + nw_r + 1;
                if y_add < target_sz {
                    let add_row = &horiz[y_add * target_sz..(y_add + 1) * target_sz];
                    for (c, &hv) in col_cnt.iter_mut().zip(add_row.iter()) {
                        *c += hv as u32;
                    }
                }
            }
        }

        // 8-connected component BFS keeping only compact UI icons bordered by white.
        let max_dim = ((target_sz as f64 * 0.12).round() as usize).max(4);
        let max_area = (((n_px as f64) * 0.008).round() as usize).max(8);
        sc.visited.clear();
        sc.visited.resize(n_px, false);
        sc.kept_pts.clear();

        let CleanIconScratch {
            seeds,
            near_white,
            visited,
            queue,
            comp_pts,
            kept_pts,
            ..
        } = sc;

        for start_y in 0..target_sz {
            for start_x in 0..target_sz {
                let start_idx = start_y * target_sz + start_x;
                if seeds[start_idx] == 0 || visited[start_idx] {
                    continue;
                }
                visited[start_idx] = true;
                queue.clear();
                comp_pts.clear();
                queue.push(start_idx);

                let mut min_x = start_x;
                let mut max_x = start_x;
                let mut min_y = start_y;
                let mut max_y = start_y;
                let mut touches_white = false;

                let mut head = 0usize;
                while head < queue.len() {
                    let cur = queue[head];
                    head += 1;
                    let cy = cur / target_sz;
                    let cx_p = cur % target_sz;
                    comp_pts.push((cy, cx_p));
                    min_x = min_x.min(cx_p);
                    max_x = max_x.max(cx_p);
                    min_y = min_y.min(cy);
                    max_y = max_y.max(cy);
                    if near_white[cur] != 0 {
                        touches_white = true;
                    }

                    for dy in -1isize..=1 {
                        let ny = cy as isize + dy;
                        if ny < 0 || ny >= target_sz as isize {
                            continue;
                        }
                        for dx in -1isize..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = cx_p as isize + dx;
                            if nx < 0 || nx >= target_sz as isize {
                                continue;
                            }
                            let nidx = ny as usize * target_sz + nx as usize;
                            if seeds[nidx] != 0 && !visited[nidx] {
                                visited[nidx] = true;
                                queue.push(nidx);
                            }
                        }
                    }
                }

                let bw = max_x - min_x + 1;
                let bh = max_y - min_y + 1;
                let area = comp_pts.len();
                if bw <= max_dim && bh <= max_dim && area <= max_area && touches_white {
                    kept_pts.extend_from_slice(comp_pts);
                }
            }
        }

        if !kept_pts.is_empty() {
            let rad = ((target_sz as f64 * 0.042).round() as isize).max(2);
            let rad_sq = rad * rad;
            for &(py, px) in kept_pts.iter() {
                for dy in -rad..=rad {
                    let ny = py as isize + dy;
                    if ny < 0 || ny >= target_sz as isize {
                        continue;
                    }
                    for dx in -rad..=rad {
                        if dx * dx + dy * dy > rad_sq {
                            continue;
                        }
                        let nx = px as isize + dx;
                        if nx >= 0 && nx < target_sz as isize {
                            out_s[ny as usize * target_sz + nx as usize] = 0;
                        }
                    }
                }
            }
        }

        out
    })
}

/// Variant of [`compute_minimap_icon_mask_with_white`] that optionally expands halos around
/// compact cyan/blue UI icons (waypoints, statues, domains, quest diamonds) that border bright
/// white outlines, without masking large blue water/ice or standalone white snow terrain.
pub fn compute_minimap_icon_mask_with_halo(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
    expand_compact_icon_halos: bool,
) -> Array2<u8> {
    if target_sz == 0 || bgr.dim().2 < 3 || bgr.is_empty() {
        return Array2::from_elem((target_sz, target_sz), 255u8);
    }
    let (h, w, c) = bgr.dim();
    let owned_resized;
    let src = if h == target_sz && w == target_sz {
        if c > 3 {
            bgr.slice(s![.., .., 0..3])
        } else {
            bgr
        }
    } else if let Ok(r) = resize_u8_hwc_area_to_bgr3(bgr, target_sz, target_sz) {
        owned_resized = r;
        owned_resized.view()
    } else {
        return Array2::from_elem((target_sz, target_sz), 255u8);
    };
    compute_minimap_icon_mask_from_resized(src, target_sz, include_white, expand_compact_icon_halos)
}

/// Masks both neutral white pins and saturated cyan waypoints (`0`) for photometric floor scoring.
pub fn compute_minimap_icon_mask(bgr: ArrayView3<'_, u8>, target_sz: usize) -> Array2<u8> {
    compute_minimap_icon_mask_with_white(bgr, target_sz, true)
}

#[inline]
fn is_teal_cave_border(b: u8, g: u8, r: u8) -> bool {
    (140..=220).contains(&b)
        && (150..=225).contains(&g)
        && (40..=120).contains(&r)
        && b.saturating_sub(r) >= 40
        && g.saturating_sub(r) >= 50
}

fn compute_radial_cave_interior_mask_from_resized(
    src: ArrayView3<'_, u8>,
    target_sz: usize,
) -> Option<(Array2<u8>, f64)> {
    const N_RAYS: usize = 72;
    let cx = (target_sz - 1) as f64 * 0.5;
    let cy = (target_sz - 1) as f64 * 0.5;
    let r_max = target_sz as f64 * 0.5;
    let r_start = 0.18 * r_max;
    let r_end = 0.90 * r_max;
    let rays_sc = cave_ray_sin_cos();

    let mut ray_r: [Option<f64>; N_RAYS] = [None; N_RAYS];
    let mut hits = 0usize;
    if let Some(ss) = src.as_slice() {
        for ((&(sin_a, cos_a), slot), _) in rays_sc.iter().zip(ray_r.iter_mut()).zip(0..N_RAYS) {
            let mut r = r_start;
            while r <= r_end {
                let ix = (cx + r * sin_a).round() as isize;
                let iy = (cy - r * cos_a).round() as isize;
                if ix >= 0 && iy >= 0 && (ix as usize) < target_sz && (iy as usize) < target_sz {
                    let p = (iy as usize * target_sz + ix as usize) * 3;
                    if is_teal_cave_border(ss[p], ss[p + 1], ss[p + 2]) {
                        *slot = Some(r);
                        hits += 1;
                        break;
                    }
                }
                r += 0.75;
            }
        }
    } else {
        for (&(sin_a, cos_a), slot) in rays_sc.iter().zip(ray_r.iter_mut()) {
            let mut r = r_start;
            while r <= r_end {
                let ix = (cx + r * sin_a).round() as isize;
                let iy = (cy - r * cos_a).round() as isize;
                if ix >= 0 && iy >= 0 && (ix as usize) < target_sz && (iy as usize) < target_sz {
                    let b = src[[iy as usize, ix as usize, 0]];
                    let g = src[[iy as usize, ix as usize, 1]];
                    let r_ch = src[[iy as usize, ix as usize, 2]];
                    if is_teal_cave_border(b, g, r_ch) {
                        *slot = Some(r);
                        hits += 1;
                        break;
                    }
                }
                r += 0.75;
            }
        }
    }

    let hit_frac = hits as f64 / (N_RAYS as f64);
    if hit_frac < 0.20 {
        return None;
    }

    let mut caps = [r_end; N_RAYS];
    for sec in 0..N_RAYS {
        if let Some(r) = ray_r[sec] {
            caps[sec] = r + 2.0;
        } else {
            let prev = ray_r[(sec + N_RAYS - 1) % N_RAYS];
            let next = ray_r[(sec + 1) % N_RAYS];
            if let (Some(rp), Some(rn)) = (prev, next) {
                caps[sec] = 0.5 * (rp + rn) + 2.0;
            }
        }
    }

    let mut mask = Array2::<u8>::from_elem((target_sz, target_sz), 255u8);
    let mask_s = mask.as_slice_mut().expect("contiguous cave mask");
    CAVE_POLAR_LUTS.with(|cell| {
        let mut luts = cell.borrow_mut();
        let lut_pos = luts.iter().position(|l| l.target_sz == target_sz);
        let idx = if let Some(pos) = lut_pos {
            if pos + 1 != luts.len() {
                let entry = luts.remove(pos).expect("valid pos");
                luts.push_back(entry);
            }
            luts.len() - 1
        } else {
            if luts.len() >= MAX_CAVE_LUT_ENTRIES {
                luts.pop_front();
            }
            luts.push_back(build_cave_polar_lut(target_sz));
            luts.len() - 1
        };
        let entries = &luts[idx].entries;
        for (dst, &(rad, sec)) in mask_s.iter_mut().zip(entries.iter()) {
            if sec != 255 && rad > caps[sec as usize] {
                *dst = 0;
            }
        }
    });
    Some((mask, hit_frac))
}

/// Scans `72` polar rays (`5°` step) for Genshin's underground teal cave-island outline
/// (`ADAPT_IDEA` from BetterGI `CreatBgMask`). Returns `Some((mask, hit_frac))` where pixels
/// beyond `r_hit + 2 px` are masked (`0`), or `None` when fewer than `20%` of rays hit.
pub fn compute_radial_cave_interior_mask(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
) -> Option<(Array2<u8>, f64)> {
    if target_sz < 16 || bgr.dim().2 < 3 || bgr.is_empty() {
        return None;
    }
    let (h, w, c) = bgr.dim();
    let owned_resized;
    let src = if h == target_sz && w == target_sz {
        if c > 3 {
            bgr.slice(s![.., .., 0..3])
        } else {
            bgr
        }
    } else {
        owned_resized = resize_u8_hwc_area_to_bgr3(bgr, target_sz, target_sz).ok()?;
        owned_resized.view()
    };
    compute_radial_cave_interior_mask_from_resized(src, target_sz)
}

/// Computes both the icon mask and optional radial cave mask sharing a single resized `target_sz` crop.
pub fn compute_minimap_icon_and_cave_masks(
    bgr: ArrayView3<'_, u8>,
    target_sz: usize,
    include_white: bool,
    expand_compact_icon_halos: bool,
    compute_cave: bool,
) -> (Array2<u8>, Option<(Array2<u8>, f64)>) {
    if target_sz == 0 || bgr.dim().2 < 3 || bgr.is_empty() {
        return (Array2::from_elem((target_sz, target_sz), 255u8), None);
    }
    let (h, w, c) = bgr.dim();
    let owned_resized;
    let src = if h == target_sz && w == target_sz {
        if c > 3 {
            bgr.slice(s![.., .., 0..3])
        } else {
            bgr
        }
    } else if let Ok(r) = resize_u8_hwc_area_to_bgr3(bgr, target_sz, target_sz) {
        owned_resized = r;
        owned_resized.view()
    } else {
        return (Array2::from_elem((target_sz, target_sz), 255u8), None);
    };
    let icon_m = compute_minimap_icon_mask_from_resized(
        src,
        target_sz,
        include_white,
        expand_compact_icon_halos,
    );
    let cave = if compute_cave && target_sz >= 16 {
        compute_radial_cave_interior_mask_from_resized(src, target_sz)
    } else {
        None
    };
    (icon_m, cave)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array3;

    #[test]
    fn deblend_camera_cone_recovers_underlying_terrain_luma() {
        let sz = 100usize;
        let orig = Array2::from_shape_fn((sz, sz), |(y, x)| {
            ((80 + ((x * 5 + y * 3) % 70)) as u8).clamp(40, 180)
        });
        let cone_cw_deg = 45.0_f64;
        let cx = (sz - 1) as f64 * 0.5;
        let cy = (sz - 1) as f64 * 0.5;
        let r_max = sz as f64 * 0.5;

        let mut blended = orig.clone();
        for y in 0..sz {
            for x in 0..sz {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let r_norm = dx.hypot(dy) / r_max;
                if (0.16..=0.88).contains(&r_norm) {
                    let mut v = orig[[y, x]] as f64;
                    if r_norm > 0.74 {
                        let t = ((r_norm - 0.74) / 0.16).clamp(0.0, 1.0);
                        v *= (1.0 - 0.27 * t).max(0.70);
                    }
                    let px_deg = dx.atan2(-dy).to_degrees();
                    let d_ang = shortest_angle_delta(px_deg, cone_cw_deg).abs();
                    if d_ang <= 38.0 {
                        let a = (0.44 - 0.50 * r_norm).clamp(0.0, 0.40);
                        v = (1.0 - a) * v + 255.0 * a;
                    }
                    blended[[y, x]] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        let recovered = deblend_camera_cone_and_vignette_u8(blended.view(), Some(cone_cw_deg));
        let mut mae = 0.0;
        let mut cnt = 0usize;
        for y in 0..sz {
            for x in 0..sz {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let r_norm = dx.hypot(dy) / r_max;
                let d_ang = shortest_angle_delta(dx.atan2(-dy).to_degrees(), cone_cw_deg).abs();
                if (0.20..=0.84).contains(&r_norm) && d_ang <= 35.0 {
                    mae += (recovered[[y, x]] as f64 - orig[[y, x]] as f64).abs();
                    cnt += 1;
                }
            }
        }
        mae /= cnt.max(1) as f64;
        assert!(mae < 2.0, "expected de-blend MAE < 2.0, got {mae:.3}");
    }

    #[test]
    fn icon_mask_zeroes_white_and_cyan_pins_and_cave_mask_clips_outside_ring() {
        let sz = 100usize;
        let mut bgr = Array3::from_elem((sz, sz, 3), 90u8);
        // Paint synthetic neutral white pin near (25, 25) and cyan WP near (70, 30)
        for y in 23..28usize {
            for x in 23..28usize {
                bgr[[y, x, 0]] = 240;
                bgr[[y, x, 1]] = 242;
                bgr[[y, x, 2]] = 245;
            }
        }
        for y in 28..33usize {
            for x in 68..73usize {
                bgr[[y, x, 0]] = 235;
                bgr[[y, x, 1]] = 215;
                bgr[[y, x, 2]] = 45;
            }
        }
        let icon_m = compute_minimap_icon_mask(bgr.view(), sz);
        assert_eq!(icon_m[[25, 25]], 0);
        assert_eq!(icon_m[[30, 70]], 0);
        assert_eq!(icon_m[[50, 15]], 255);

        // Plain terrain without teal border returns None
        assert!(compute_radial_cave_interior_mask(bgr.view(), sz).is_none());

        // Paint circular teal cave border ring at r = 28 px
        let cx = 49.5_f64;
        let cy = 49.5_f64;
        for y in 0..sz {
            for x in 0..sz {
                let rad = (x as f64 - cx).hypot(y as f64 - cy);
                if (rad - 28.0).abs() <= 1.2 {
                    bgr[[y, x, 0]] = 185;
                    bgr[[y, x, 1]] = 190;
                    bgr[[y, x, 2]] = 70;
                }
            }
        }
        let (cave_m, hit_frac) =
            compute_radial_cave_interior_mask(bgr.view(), sz).expect("teal cave ring");
        assert!(hit_frac > 0.9, "hit_frac={hit_frac}");
        assert_eq!(cave_m[[50, 50]], 255);
        assert_eq!(cave_m[[10, 50]], 0, "outside cave ring must be masked");
    }

    #[test]
    fn compact_icon_halo_masks_waypoint_teardrop_without_masking_ocean_or_snow() {
        let sz = 182usize;
        let mut bgr = Array3::from_elem((sz, sz, 3), 85u8);

        // (a) Cyan core + white teardrop waypoint near (45, 45)
        for y in 39..=51usize {
            for x in 41..=49usize {
                bgr[[y, x, 0]] = 232;
                bgr[[y, x, 1]] = 235;
                bgr[[y, x, 2]] = 238;
            }
        }
        for y in 44..=46usize {
            for x in 44..=46usize {
                bgr[[y, x, 0]] = 240;
                bgr[[y, x, 1]] = 220;
                bgr[[y, x, 2]] = 50;
            }
        }

        // (b) Blue quest diamond with white border near (135, 45)
        for y in 40..=50usize {
            for x in 130..=140usize {
                let d = (x as isize - 135).abs() + (y as isize - 45).abs();
                if (3..=5).contains(&d) {
                    bgr[[y, x, 0]] = 235;
                    bgr[[y, x, 1]] = 235;
                    bgr[[y, x, 2]] = 238;
                } else if d <= 2 {
                    bgr[[y, x, 0]] = 225;
                    bgr[[y, x, 1]] = 165;
                    bgr[[y, x, 2]] = 70;
                }
            }
        }

        // (c) Large blue ocean patch (x in 20..160, y in 120..170)
        for y in 120..170usize {
            for x in 20..160usize {
                bgr[[y, x, 0]] = 195;
                bgr[[y, x, 1]] = 160;
                bgr[[y, x, 2]] = 80;
            }
        }

        // (d) Large white snow/marble patch (x in 115..165, y in 70..115)
        for y in 70..115usize {
            for x in 115..165usize {
                bgr[[y, x, 0]] = 235;
                bgr[[y, x, 1]] = 235;
                bgr[[y, x, 2]] = 235;
            }
        }

        let mask = compute_minimap_icon_mask_with_halo(bgr.view(), sz, false, true);
        // Teardrop white body/halo around waypoint & quest diamond must be masked (0)
        assert_eq!(mask[[45, 45]], 0);
        assert_eq!(mask[[40, 45]], 0);
        assert_eq!(mask[[50, 45]], 0);
        assert_eq!(mask[[45, 135]], 0);
        assert_eq!(mask[[41, 135]], 0);
        // Ocean and snow centers must remain unmasked (255)
        assert_eq!(mask[[145, 90]], 255);
        assert_eq!(mask[[92, 140]], 255);

        // Parity check for fused compute_minimap_icon_and_cave_masks vs separate calls
        let bgr_large = Array3::from_shape_fn((210, 210, 3), |(y, x, c)| {
            bgr[[(y * sz) / 210, (x * sz) / 210, c]]
        });
        let (fused_icon, fused_cave) =
            compute_minimap_icon_and_cave_masks(bgr_large.view(), 144, false, true, true);
        let ref_icon = compute_minimap_icon_mask_with_halo(bgr_large.view(), 144, false, true);
        let ref_cave = compute_radial_cave_interior_mask(bgr_large.view(), 144);
        assert_eq!(fused_icon, ref_icon);
        assert_eq!(fused_cave, ref_cave);
    }
}
