//! Pure-Rust zero-ONNX rotation-invariant minimap region classifier (`ADAPT_IDEA`, clean-room Rust).
//!
//! Ranks candidate maps and spatial regions/cells from a circular grayscale minimap crop in
//! `< 1 ms`, identically in both `LockDirection` and `FollowView` modes, using 4 concentric radial
//! rings of 12 rotation-invariant intensity and Sobel-gradient statistics (48-D L2-normalized).

use crate::global_relocator::terrain_raster_fingerprint;
use crate::locator::TerrainRaster;
use crate::minimap_tracker::HybridMinimapTracker;
use crate::ops::resize::resize_u8;
use crate::ops::sobel::sobel_magnitude_u8_f32;
use crate::ops::{CvResult, Interpolation};
use gh_core::npz::{NpyArray, NpyData, NpzArchive};
use ndarray::{Array2, ArrayView2, s};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

/// Descriptor dimensionality: 4 concentric radial rings × 12 rotation-invariant stats.
pub const REGION_DESC_DIM: usize = 48;
/// Version tag stored in `.npz` region classifier caches.
pub const REGION_INDEX_VERSION: i32 = 2;
/// Canonical normalized patch resolution for descriptor extraction.
pub const REGION_PATCH_SIZE: usize = 96;
/// World-unit tiling step between spatial region cells on Teyvat.
pub const REGION_CELL_STEP_W: f64 = 480.0;
/// The same on the other maps. They are small: at Teyvat's step some had a dozen cells, none of
/// them near the player, and were ranked last on their own ground.
pub const REGION_SUB_MAP_CELL_STEP_W: f64 = 120.0;
/// Normal open-world minimap span in world units (`half_span_w = 180.0`).
pub const REGION_NORMAL_SPAN_W: f64 = 360.0;
/// Dense / city zoom minimap span in world units (`half_span_w = 70.0`).
pub const REGION_CITY_SPAN_W: f64 = 140.0;
/// Spatial NMS suppression radius in world units for `rank_cells_for_map`.
pub const REGION_NMS_DIST_W: f32 = 320.0;

const NUM_RINGS: usize = 4;
const STATS_PER_RING: usize = 12;
const MIN_TILE_STD: f64 = 6.0;
const MIN_CITY_TILE_STD: f64 = 10.0;
const ICON_BRIGHT_CUTOFF: u8 = 242;
const HIGH_GRAD_THRESH: f32 = 64.0;
const TOP_CELLS_PER_MAP: usize = 3;

/// One indexed spatial cell at a specific world position and scale.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionCell {
    pub map_id: i32,
    pub center_x: f32,
    pub center_y: f32,
    pub half_span_w: f32,
    pub desc: [f32; REGION_DESC_DIM],
}

/// Ranked spatial region candidate returned by [`MinimapRegionClassifier::rank_cells_for_map`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionCellCandidate {
    pub map_id: i32,
    pub center_x: f32,
    pub center_y: f32,
    pub half_span_w: f32,
    pub score: f32,
}

/// Precomputed per-pixel ring index (`0..4`, or `255` outside `[0.20, 0.85] * r_max`) for `96×96`.
fn ring_lut_96() -> &'static [u8; REGION_PATCH_SIZE * REGION_PATCH_SIZE] {
    static LUT: OnceLock<[u8; REGION_PATCH_SIZE * REGION_PATCH_SIZE]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = [255u8; REGION_PATCH_SIZE * REGION_PATCH_SIZE];
        let c = (REGION_PATCH_SIZE - 1) as f64 * 0.5;
        let r_max = c;
        let bounds = [0.20 * r_max, 0.36 * r_max, 0.52 * r_max, 0.68 * r_max, 0.85 * r_max];
        for y in 0..REGION_PATCH_SIZE {
            let dy = y as f64 - c;
            for x in 0..REGION_PATCH_SIZE {
                let dx = x as f64 - c;
                let r = dx.hypot(dy);
                if r >= bounds[0] && r <= bounds[4] {
                    let ring = if r < bounds[1] {
                        0u8
                    } else if r < bounds[2] {
                        1u8
                    } else if r < bounds[3] {
                        2u8
                    } else {
                        3u8
                    };
                    lut[y * REGION_PATCH_SIZE + x] = ring;
                }
            }
        }
        lut
    })
}

/// Extracts a 48-D L2-normalized rotation-invariant radial-ring descriptor from a circular
/// grayscale minimap or terrain patch.
pub fn extract_minimap_descriptor(gray: ArrayView2<'_, u8>) -> Option<[f32; REGION_DESC_DIM]> {
    let (h, w) = gray.dim();
    if h < 8 || w < 8 {
        return None;
    }

    let resized_owned: Option<Array2<u8>> = if h == REGION_PATCH_SIZE && w == REGION_PATCH_SIZE {
        None
    } else {
        let interp = if h > REGION_PATCH_SIZE || w > REGION_PATCH_SIZE {
            Interpolation::Area
        } else {
            Interpolation::Linear
        };
        Some(resize_u8(gray, REGION_PATCH_SIZE, REGION_PATCH_SIZE, interp).ok()?)
    };
    let patch: ArrayView2<'_, u8> = resized_owned.as_ref().map_or(gray, |a| a.view());
    let patch_contig;
    let g_s = if let Some(sl) = patch.as_slice() {
        sl
    } else {
        patch_contig = patch.to_owned();
        patch_contig.as_slice()?
    };

    let grad = sobel_magnitude_u8_f32(patch).ok()?;
    let grad_s = grad.as_slice()?;
    let lut = ring_lut_96();

    // Check whether excluding near-white UI icon pixels leaves at least 40% of annulus pixels.
    let mut total_annulus = 0usize;
    let mut non_bright = 0usize;
    let mut max_val = 0u8;
    for (&ring, &val) in lut.iter().zip(g_s.iter()) {
        if ring < NUM_RINGS as u8 {
            total_annulus += 1;
            if val < ICON_BRIGHT_CUTOFF {
                non_bright += 1;
            }
            if val > max_val {
                max_val = val;
            }
        }
    }
    if total_annulus == 0 || max_val == 0 {
        return None;
    }
    let exclude_bright = non_bright * 10 >= total_annulus * 4;

    let mut hist = [[0.0f64; 8]; NUM_RINGS];
    let mut sum_v = [0.0f64; NUM_RINGS];
    let mut sum_v2 = [0.0f64; NUM_RINGS];
    let mut sum_g = [0.0f64; NUM_RINGS];
    let mut high_g = [0u32; NUM_RINGS];
    let mut cnt = [0u32; NUM_RINGS];

    for ((&ring, &val), &gm) in lut.iter().zip(g_s.iter()).zip(grad_s.iter()) {
        if ring >= NUM_RINGS as u8 {
            continue;
        }
        if exclude_bright && val >= ICON_BRIGHT_CUTOFF {
            continue;
        }
        let r = ring as usize;
        let vf = val as f64;
        // Soft linear binning across 8 luminance bins (centers 16, 48, ..., 240) prevents
        // quantization jumps under arbitrary sub-pixel rotations.
        let pos = (vf / 32.0 - 0.5).clamp(0.0, 7.0);
        let b0 = (pos.floor() as usize).min(7);
        let frac = pos - b0 as f64;
        if b0 < 7 {
            hist[r][b0] += 1.0 - frac;
            hist[r][b0 + 1] += frac;
        } else {
            hist[r][7] += 1.0;
        }
        sum_v[r] += vf;
        sum_v2[r] += vf * vf;
        sum_g[r] += gm as f64;
        if gm >= HIGH_GRAD_THRESH {
            high_g[r] += 1;
        }
        cnt[r] += 1;
    }

    let mut desc = [0.0f32; REGION_DESC_DIM];
    let mut norm_sq = 0.0f64;

    for r in 0..NUM_RINGS {
        let base = r * STATS_PER_RING;
        let n = cnt[r];
        if n == 0 {
            continue;
        }
        let inv_n = 1.0 / (n as f64);
        for b in 0..8 {
            let v = hist[r][b] * inv_n;
            desc[base + b] = v as f32;
            norm_sq += v * v;
        }
        let mean = sum_v[r] * inv_n;
        let var = (sum_v2[r] * inv_n - mean * mean).max(0.0);
        let std = var.sqrt();
        let mean_n = mean / 255.0;
        let std_n = std / 128.0;
        let grad_n = (sum_g[r] * inv_n) / 255.0;
        let high_n = high_g[r] as f64 * inv_n;

        desc[base + 8] = mean_n as f32;
        desc[base + 9] = std_n as f32;
        desc[base + 10] = grad_n as f32;
        desc[base + 11] = high_n as f32;

        norm_sq += mean_n * mean_n + std_n * std_n + grad_n * grad_n + high_n * high_n;
    }

    if !norm_sq.is_finite() || norm_sq < 1e-12 {
        return None;
    }
    let inv_norm = (1.0 / norm_sq.sqrt()) as f32;
    for v in &mut desc {
        *v *= inv_norm;
    }
    Some(desc)
}

#[inline]
fn dot_48(a: &[f32; REGION_DESC_DIM], b: &[f32; REGION_DESC_DIM]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    for i in (0..REGION_DESC_DIM).step_by(4) {
        s0 += a[i] * b[i];
        s1 += a[i + 1] * b[i + 1];
        s2 += a[i + 2] * b[i + 2];
        s3 += a[i + 3] * b[i + 3];
    }
    (s0 + s1) + (s2 + s3)
}

fn patch_std_u8(patch: ArrayView2<'_, u8>) -> f64 {
    let n = patch.len();
    if n == 0 {
        return 0.0;
    }
    let mut sum = 0u64;
    let mut sum_sq = 0u64;
    if let Some(sl) = patch.as_slice() {
        for &v in sl {
            let x = v as u64;
            sum += x;
            sum_sq += x * x;
        }
    } else {
        for &v in patch.iter() {
            let x = v as u64;
            sum += x;
            sum_sq += x * x;
        }
    }
    let nf = n as f64;
    let mean = sum as f64 / nf;
    (sum_sq as f64 / nf - mean * mean).max(0.0).sqrt()
}

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Computes a deterministic combined fingerprint over a sorted set of `(map_id, raster_fp)`.
pub fn combined_map_fingerprints(entries: &[(i32, i64)]) -> i64 {
    let mut ordered: Vec<(i32, i64)> = entries.to_vec();
    ordered.sort_by_key(|(mid, _)| *mid);
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h = FNV_OFFSET;
    h = fnv1a_update(h, &(ordered.len() as u64).to_le_bytes());
    for (mid, rfp) in ordered {
        h = fnv1a_update(h, &mid.to_le_bytes());
        h = fnv1a_update(h, &rfp.to_le_bytes());
    }
    h as i64
}

/// Computes a deterministic combined fingerprint over a sorted set of `(map_id, &TerrainRaster)`.
pub fn combined_rasters_fingerprint(rasters: &[(i32, &TerrainRaster)]) -> i64 {
    let fps: Vec<(i32, i64)> = rasters
        .iter()
        .map(|&(mid, r)| (mid, terrain_raster_fingerprint(r.gray.view(), &r.meta)))
        .collect();
    combined_map_fingerprints(&fps)
}

/// Rotation-invariant multi-map and spatial-region classifier built from terrain rasters.
#[derive(Debug, Clone)]
pub struct MinimapRegionClassifier {
    cells: Vec<RegionCell>,
    map_ids: Vec<i32>,
    fingerprint: i64,
}

impl MinimapRegionClassifier {
    /// Constructs a classifier directly from prebuilt cells and fingerprint.
    pub fn from_parts(cells: Vec<RegionCell>, fingerprint: i64) -> Self {
        let mut map_ids: Vec<i32> = cells.iter().map(|c| c.map_id).collect();
        map_ids.sort_unstable();
        map_ids.dedup();
        Self {
            cells,
            map_ids,
            fingerprint,
        }
    }

    /// Extracts all multi-scale rotation-invariant region cells for a single terrain raster.
    pub fn build_cells_for_raster(map_id: i32, raster: &TerrainRaster) -> Vec<RegionCell> {
        let (h, w) = raster.gray.dim();
        if h < 16 || w < 16 {
            return Vec::new();
        }
        let tx_start = raster.meta[0].round_ties_even() as i32;
        let ty_start = raster.meta[1].round_ties_even() as i32;
        let native_z = raster.meta[2].round_ties_even() as i32;
        let orig_x = raster.meta[3];
        let orig_y = raster.meta[4];
        let s_src = 2.0f64.powi(native_z);
        if !s_src.is_finite() || s_src <= 0.0 {
            return Vec::new();
        }

        let min_dim = h.min(w);
        // The minimap covers less ground on some maps; cells must show as much as it does.
        let span_scale = HybridMinimapTracker::minimap_span_scale(map_id);
        let step_w = if map_id == 2 {
            REGION_CELL_STEP_W
        } else {
            REGION_SUB_MAP_CELL_STEP_W
        };
        let win_norm = (REGION_NORMAL_SPAN_W * span_scale * s_src)
            .round()
            .clamp(16.0, min_dim as f64) as usize;
        let win_city = (REGION_CITY_SPAN_W * span_scale * s_src).round() as usize;
        let step_px = (step_w * s_src).round().max(1.0) as usize;

        let mut ys: Vec<usize> = (0..=h.saturating_sub(win_norm)).step_by(step_px).collect();
        if ys.is_empty() {
            ys.push(0);
        }
        if *ys.last().unwrap() + win_norm < h {
            ys.push(h.saturating_sub(win_norm));
        }
        let mut xs: Vec<usize> = (0..=w.saturating_sub(win_norm)).step_by(step_px).collect();
        if xs.is_empty() {
            xs.push(0);
        }
        if *xs.last().unwrap() + win_norm < w {
            xs.push(w.saturating_sub(win_norm));
        }

        let mut jobs: Vec<(usize, usize)> = Vec::with_capacity(ys.len() * xs.len());
        for &y0 in &ys {
            for &x0 in &xs {
                jobs.push((y0, x0));
            }
        }

        let half_span_norm = (0.5 * (win_norm as f64) / s_src) as f32;
        let half_span_city = (0.5 * (win_city as f64) / s_src) as f32;
        let gray_view = raster.gray.view();

        let per_job: Vec<Vec<RegionCell>> = jobs
            .par_iter()
            .map(|&(y0, x0)| {
                let tile = gray_view.slice(s![y0..y0 + win_norm, x0..x0 + win_norm]);
                if patch_std_u8(tile) < MIN_TILE_STD {
                    return Vec::new();
                }
                let px_c = x0 as f64 + 0.5 * win_norm as f64 - 0.5;
                let py_c = y0 as f64 + 0.5 * win_norm as f64 - 0.5;
                let wx = ((tx_start as f64) * 256.0 + (px_c + 0.5)) / s_src - orig_x;
                let wy = ((ty_start as f64) * 256.0 + (py_c + 0.5)) / s_src - orig_y;

                let mut out = Vec::with_capacity(2);
                if let Some(desc) = extract_minimap_descriptor(tile) {
                    out.push(RegionCell {
                        map_id,
                        center_x: wx as f32,
                        center_y: wy as f32,
                        half_span_w: half_span_norm,
                        desc,
                    });
                }

                if win_city >= 16 && win_city < win_norm {
                    let off = (win_norm - win_city) / 2;
                    let cy0 = y0 + off;
                    let cx0 = x0 + off;
                    let city_tile =
                        gray_view.slice(s![cy0..cy0 + win_city, cx0..cx0 + win_city]);
                    if patch_std_u8(city_tile) >= MIN_CITY_TILE_STD
                        && let Some(cdesc) = extract_minimap_descriptor(city_tile)
                    {
                        out.push(RegionCell {
                            map_id,
                            center_x: wx as f32,
                            center_y: wy as f32,
                            half_span_w: half_span_city,
                            desc: cdesc,
                        });
                    }
                }
                out
            })
            .collect();

        let mut cells = Vec::new();
        for chunk in per_job {
            cells.extend(chunk);
        }
        cells
    }

    /// Tiles each terrain raster at `cell_step = 480w` (skipping flat tiles with `std < 6.0`)
    /// in parallel using `rayon`, extracting normal-scale (`360w`) and city-scale (`140w`)
    /// rotation-invariant descriptors in deterministic order.
    pub fn build_from_rasters(rasters: &[(i32, &TerrainRaster)]) -> Self {
        let mut ordered: Vec<(i32, &TerrainRaster)> = rasters.to_vec();
        ordered.sort_by_key(|(mid, _)| *mid);
        let fingerprint = combined_rasters_fingerprint(&ordered);

        let mut all_cells: Vec<RegionCell> = Vec::new();
        for (map_id, raster) in ordered {
            all_cells.extend(Self::build_cells_for_raster(map_id, raster));
        }

        Self::from_parts(all_cells, fingerprint)
    }

    pub fn cells(&self) -> &[RegionCell] {
        &self.cells
    }

    pub fn map_ids(&self) -> &[i32] {
        &self.map_ids
    }

    pub fn fingerprint(&self) -> i64 {
        self.fingerprint
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Atomically persists the region classifier index to a versioned `.npz` archive.
    pub fn save_npz(&self, path: &Path) -> CvResult<()> {
        let n = self.cells.len();
        let mut cell_map_ids = Vec::with_capacity(n);
        let mut cell_centers = Vec::with_capacity(n * 3);
        let mut cell_descs = Vec::with_capacity(n * REGION_DESC_DIM);

        for c in &self.cells {
            cell_map_ids.push(c.map_id);
            cell_centers.push(c.center_x);
            cell_centers.push(c.center_y);
            cell_centers.push(c.half_span_w);
            cell_descs.extend_from_slice(&c.desc);
        }

        let mut archive = NpzArchive::new();
        archive.insert("index_version", NpyArray::scalar_i32(REGION_INDEX_VERSION));
        archive.insert(
            "fingerprint",
            NpyArray::from_i64(Vec::new(), vec![self.fingerprint])?,
        );
        archive.insert("cell_map_ids", NpyArray::from_i32(vec![n], cell_map_ids)?);
        archive.insert(
            "cell_centers",
            NpyArray::from_f32(vec![n, 3], cell_centers)?,
        );
        archive.insert(
            "cell_descs",
            NpyArray::from_f32(vec![n, REGION_DESC_DIM], cell_descs)?,
        );
        archive.write_file_atomic(path)?;
        Ok(())
    }

    /// Loads a cached `.npz` classifier index, returning `None` on version/fingerprint mismatch
    /// or corrupt/missing files.
    pub fn load_npz(path: &Path, expected_fingerprint: Option<i64>) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let arrs = NpzArchive::read_many_from_file(
            path,
            &[
                "index_version",
                "fingerprint",
                "cell_map_ids",
                "cell_centers",
                "cell_descs",
            ],
        )
        .ok()?;

        let ver = match &arrs[0].data {
            NpyData::I32(v) if !v.is_empty() => v[0],
            NpyData::I64(v) if !v.is_empty() => v[0] as i32,
            _ => return None,
        };
        if ver != REGION_INDEX_VERSION {
            return None;
        }

        let fp = match &arrs[1].data {
            NpyData::I64(v) if !v.is_empty() => v[0],
            _ => return None,
        };
        if let Some(exp) = expected_fingerprint
            && fp != exp
        {
            return None;
        }

        let NpyData::I32(map_ids_raw) = &arrs[2].data else {
            return None;
        };
        let NpyData::F32(centers_raw) = &arrs[3].data else {
            return None;
        };
        let NpyData::F32(descs_raw) = &arrs[4].data else {
            return None;
        };

        let n = map_ids_raw.len();
        if arrs[2].shape != [n]
            || arrs[3].shape != [n, 3]
            || arrs[4].shape != [n, REGION_DESC_DIM]
            || centers_raw.len() != n * 3
            || descs_raw.len() != n * REGION_DESC_DIM
        {
            return None;
        }

        let mut cells = Vec::with_capacity(n);
        for i in 0..n {
            let cx = centers_raw[i * 3];
            let cy = centers_raw[i * 3 + 1];
            let hs = centers_raw[i * 3 + 2];
            if !cx.is_finite() || !cy.is_finite() || !hs.is_finite() || hs <= 0.0 {
                return None;
            }
            let mut desc = [0.0f32; REGION_DESC_DIM];
            desc.copy_from_slice(&descs_raw[i * REGION_DESC_DIM..(i + 1) * REGION_DESC_DIM]);
            if !desc.iter().all(|v| v.is_finite()) {
                return None;
            }
            cells.push(RegionCell {
                map_id: map_ids_raw[i],
                center_x: cx,
                center_y: cy,
                half_span_w: hs,
                desc,
            });
        }
        Some(Self::from_parts(cells, fp))
    }

    /// Ranks candidate maps using a pre-extracted 48-D descriptor by averaging the top-3 matching
    /// cell cosine similarities per map (preventing large maps from drowning out small sub-maps).
    pub fn rank_maps_by_descriptor(
        &self,
        desc: &[f32; REGION_DESC_DIM],
        top_k: usize,
    ) -> Vec<(i32, f32)> {
        if top_k == 0 || self.cells.is_empty() {
            return Vec::new();
        }
        let mut per_map: BTreeMap<i32, ([f32; TOP_CELLS_PER_MAP], usize)> = BTreeMap::new();
        for cell in &self.cells {
            let sim = dot_48(desc, &cell.desc);
            let entry = per_map
                .entry(cell.map_id)
                .or_insert(([f32::NEG_INFINITY; TOP_CELLS_PER_MAP], 0));
            let (top, count) = entry;
            if *count < TOP_CELLS_PER_MAP {
                top[*count] = sim;
                *count += 1;
                // Keep small 3-element array sorted descending.
                let mut j = *count - 1;
                while j > 0 && top[j] > top[j - 1] {
                    top.swap(j, j - 1);
                    j -= 1;
                }
            } else if sim > top[TOP_CELLS_PER_MAP - 1] {
                top[TOP_CELLS_PER_MAP - 1] = sim;
                let mut j = TOP_CELLS_PER_MAP - 1;
                while j > 0 && top[j] > top[j - 1] {
                    top.swap(j, j - 1);
                    j -= 1;
                }
            }
        }

        let mut ranked: Vec<(i32, f32)> = per_map
            .into_iter()
            .filter_map(|(mid, (top, count))| {
                if count == 0 {
                    return None;
                }
                let mean = top[..count].iter().copied().sum::<f32>() / (count as f32);
                Some((mid, mean))
            })
            .collect();

        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(top_k);
        ranked
    }

    /// Ranks candidate maps directly from a circular grayscale minimap crop.
    pub fn rank_maps(&self, gray: ArrayView2<'_, u8>, top_k: usize) -> Vec<(i32, f32)> {
        let Some(desc) = extract_minimap_descriptor(gray) else {
            return Vec::new();
        };
        self.rank_maps_by_descriptor(&desc, top_k)
    }

    /// Ranks spatial cells inside `map_id` using a pre-extracted 48-D descriptor with `320w`
    /// spatial NMS so returned candidates cover distinct regions.
    pub fn rank_cells_for_map_by_descriptor(
        &self,
        desc: &[f32; REGION_DESC_DIM],
        map_id: i32,
        top_k: usize,
    ) -> Vec<RegionCellCandidate> {
        if top_k == 0 || self.cells.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<RegionCellCandidate> = self
            .cells
            .iter()
            .filter(|c| c.map_id == map_id)
            .map(|c| RegionCellCandidate {
                map_id: c.map_id,
                center_x: c.center_x,
                center_y: c.center_y,
                half_span_w: c.half_span_w,
                score: dot_48(desc, &c.desc),
            })
            .collect();

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.center_x.total_cmp(&b.center_x))
                .then_with(|| a.center_y.total_cmp(&b.center_y))
                .then_with(|| a.half_span_w.total_cmp(&b.half_span_w))
        });

        let nms_sq = REGION_NMS_DIST_W * REGION_NMS_DIST_W;
        let mut out: Vec<RegionCellCandidate> = Vec::with_capacity(top_k);
        for cand in scored {
            let suppressed = out.iter().any(|kept| {
                let dx = cand.center_x - kept.center_x;
                let dy = cand.center_y - kept.center_y;
                dx * dx + dy * dy < nms_sq
            });
            if !suppressed {
                out.push(cand);
                if out.len() >= top_k {
                    break;
                }
            }
        }
        out
    }

    /// Ranks spatial cells inside `map_id` directly from a circular grayscale minimap crop.
    pub fn rank_cells_for_map(
        &self,
        gray: ArrayView2<'_, u8>,
        map_id: i32,
        top_k: usize,
    ) -> Vec<RegionCellCandidate> {
        let Some(desc) = extract_minimap_descriptor(gray) else {
            return Vec::new();
        };
        self.rank_cells_for_map_by_descriptor(&desc, map_id, top_k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::BorderMode;
    use crate::ops::warp::{get_rotation_matrix_2d, warp_affine_u8};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_cv_region_clf_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn rotate_patch_deg(src: &Array2<u8>, angle_deg: f64) -> Array2<u8> {
        let (h, w) = src.dim();
        let m = get_rotation_matrix_2d(((w - 1) as f64 * 0.5, (h - 1) as f64 * 0.5), angle_deg, 1.0);
        warp_affine_u8(
            src.view(),
            &m,
            w,
            h,
            Interpolation::Linear,
            false,
            BorderMode::Replicate,
        )
        .expect("warp_affine_u8")
    }

    #[test]
    fn descriptor_is_rotation_invariant_across_90_180_270_and_37_degrees() {
        let patch = Array2::from_shape_fn((128, 128), |(y, x)| {
            let cx = x as f64 - 63.5;
            let cy = y as f64 - 63.5;
            let r = cx.hypot(cy);
            let ang = cy.atan2(cx);
            let radial = (r * 0.28).sin() * 55.0 + (r * 0.11).cos() * 35.0;
            let angular = (ang * 3.0 + r * 0.09).cos() * 32.0 + (ang * 5.0 - r * 0.05).sin() * 20.0;
            let ridge = ((cx * 0.17).sin() * (cy * 0.21).cos()) * 25.0;
            (115.0 + radial + angular + ridge).clamp(10.0, 225.0) as u8
        });

        let d0 = extract_minimap_descriptor(patch.view()).expect("base descriptor");
        let l2: f32 = d0.iter().map(|v| v * v).sum();
        assert!((l2 - 1.0).abs() < 1e-4, "expected unit L2 norm, got {l2}");

        for &deg in &[90.0, 180.0, 270.0, 37.0, -133.0] {
            let rot = rotate_patch_deg(&patch, deg);
            let dr = extract_minimap_descriptor(rot.view()).expect("rotated descriptor");
            let sim = dot_48(&d0, &dr);
            assert!(
                sim >= 0.95,
                "rotation {deg} deg cosine similarity {sim:.4} < 0.95"
            );
        }
    }

    fn make_distinct_map_raster(map_kind: usize) -> TerrainRaster {
        let (h, w) = (360usize, 360usize);
        let gray = Array2::from_shape_fn((h, w), |(y, x)| {
            let xf = x as f64;
            let yf = y as f64;
            let v = match map_kind {
                // Map A: dark low-contrast rolling hills
                0 => 48.0 + 22.0 * (xf * 0.08).sin() * (yf * 0.07).cos() + 10.0 * (xf * 0.02 + yf * 0.03).sin(),
                // Map B: spatially varying sharp high-contrast regions so cell position is unique
                1 => {
                    let base = 85.0 + 95.0 * (xf / w as f64) * 0.65 + 45.0 * (yf / h as f64);
                    let freq = 0.22 + 0.18 * (xf / w as f64);
                    let ripples = (xf * freq).sin() * (yf * (0.20 + 0.15 * (yf / h as f64))).cos();
                    let cliff = if ((x + y) / 9) % 3 == 0 { 28.0 } else { -18.0 };
                    base + ripples * 38.0 + cliff * ((xf / w as f64) + 0.3)
                }
                // Map C: bright plateau with fine vertical/horizontal checkerboard ruins
                _ => {
                    let checker = if ((x / 5) + (y / 5)) % 2 == 0 { 35.0 } else { -35.0 };
                    182.0 + checker + 12.0 * (yf * 0.14).cos()
                }
            };
            v.clamp(5.0, 235.0) as u8
        });
        // z = -2 (0.25 px/w), origin (0, 0), tx0=0, ty0=0 -> 360px = 1440w
        TerrainRaster {
            gray,
            meta: [0.0, 0.0, -2.0, 0.0, 0.0],
        }
    }

    #[test]
    fn discriminates_three_maps_and_recovers_cell_under_rotation() {
        let r_a = make_distinct_map_raster(0);
        let r_b = make_distinct_map_raster(1);
        let r_c = make_distinct_map_raster(2);
        let clf = MinimapRegionClassifier::build_from_rasters(&[(2, &r_a), (7, &r_b), (36, &r_c)]);
        assert_eq!(clf.map_ids(), &[2, 7, 36]);
        assert!(!clf.is_empty());

        // Crop a 90x90 (360w) minimap centered at pixel (240, 240) -> world (960, 960) on Map B (id=7)
        let crop = r_b.gray.slice(s![195..285, 195..285]).to_owned();
        let rotated = rotate_patch_deg(&crop, 47.0);

        let map_ranks = clf.rank_maps(rotated.view(), 3);
        assert!(!map_ranks.is_empty());
        assert_eq!(
            map_ranks[0].0, 7,
            "expected Map B (7) ranked #1, got {map_ranks:?}"
        );

        let true_wx = (240.0 + 0.5) / 0.25;
        let true_wy = (240.0 + 0.5) / 0.25;
        let cell_ranks = clf.rank_cells_for_map(rotated.view(), 7, 5);
        assert!(!cell_ranks.is_empty());
        // Verify 320w spatial NMS invariant across all returned candidates
        for i in 0..cell_ranks.len() {
            for j in (i + 1)..cell_ranks.len() {
                let d = (cell_ranks[i].center_x - cell_ranks[j].center_x)
                    .hypot(cell_ranks[i].center_y - cell_ranks[j].center_y);
                assert!(
                    d >= REGION_NMS_DIST_W - 1e-3,
                    "NMS violated: cells {i} and {j} only {d:.1}w apart"
                );
            }
        }
        let hit_top3 = cell_ranks.iter().take(3).any(|c| {
            let dist = ((c.center_x as f64 - true_wx).powi(2)
                + (c.center_y as f64 - true_wy).powi(2))
            .sqrt();
            dist <= 360.0
        });
        assert!(
            hit_top3,
            "expected true ({true_wx}, {true_wy}) within top-3 cells, got {cell_ranks:?}"
        );

        // Input raster ordering must not affect fingerprint or cell ordering
        let clf_reordered =
            MinimapRegionClassifier::build_from_rasters(&[(36, &r_c), (2, &r_a), (7, &r_b)]);
        assert_eq!(clf_reordered.fingerprint(), clf.fingerprint());
        assert_eq!(clf_reordered.cells().len(), clf.cells().len());
        assert_eq!(clf_reordered.cells()[0], clf.cells()[0]);
    }

    #[test]
    fn sub_maps_are_sampled_near_every_spot_and_at_their_own_minimap_zoom() {
        let raster = make_distinct_map_raster(1); // 1440w x 1440w
        let farthest_cell = |map_id: i32| {
            let cells = MinimapRegionClassifier::build_cells_for_raster(map_id, &raster);
            let mut worst = 0.0f32;
            for y in (200..=1240).step_by(40) {
                for x in (200..=1240).step_by(40) {
                    let near = cells
                        .iter()
                        .map(|c| (c.center_x - x as f32).hypot(c.center_y - y as f32))
                        .fold(f32::INFINITY, f32::min);
                    worst = worst.max(near);
                }
            }
            (worst, cells.iter().map(|c| c.half_span_w).fold(0.0, f32::max))
        };
        assert!(farthest_cell(7).0 < 90.0, "Enkanomiya: {:?}", farthest_cell(7));
        assert_eq!(farthest_cell(7).1, 180.0);
        // Frost Moon's minimap shows 0.577 of the ground Teyvat's does.
        assert!((farthest_cell(40).1 - 104.0).abs() < 2.0);
    }

    #[test]
    fn npz_roundtrip_fingerprint_invalidation_and_query_speed_on_2000_cells() {
        let dir = make_temp_dir("npz_bench");
        let cache_path = dir.join("region_index.npz");

        // Build 2,000 synthetic cells across 7 maps
        let mut cells = Vec::with_capacity(2000);
        let mut state = 0x1234_5678_9abc_def0u64;
        for i in 0..2000usize {
            let mut desc = [0.0f32; REGION_DESC_DIM];
            let mut norm_sq = 0.0f32;
            for slot in &mut desc {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let v = ((state >> 40) as f32) / ((1u64 << 24) as f32);
                *slot = v;
                norm_sq += v * v;
            }
            let inv = 1.0 / norm_sq.sqrt();
            for slot in &mut desc {
                *slot *= inv;
            }
            cells.push(RegionCell {
                map_id: [2, 7, 9, 34, 36, 37, 40][i % 7],
                center_x: ((i % 50) as f32) * 480.0 - 5000.0,
                center_y: ((i / 50) as f32) * 480.0 - 5000.0,
                half_span_w: 180.0,
                desc,
            });
        }
        let fp = 0x55aa_1234_5678_0001i64;
        let clf = MinimapRegionClassifier::from_parts(cells, fp);

        // Save + load round-trip
        clf.save_npz(&cache_path).expect("save_npz");
        let loaded = MinimapRegionClassifier::load_npz(&cache_path, Some(fp))
            .expect("load_npz with matching fingerprint");
        assert_eq!(loaded.len(), 2000);
        assert_eq!(loaded.fingerprint(), fp);
        assert_eq!(loaded.cells()[0], clf.cells()[0]);
        assert_eq!(loaded.cells()[1999], clf.cells()[1999]);

        // Fingerprint mismatch invalidates cleanly
        assert!(MinimapRegionClassifier::load_npz(&cache_path, Some(fp ^ 1)).is_none());

        // Query speed check on 2,000 cells (< 5 ms even in debug builds)
        let query = Array2::from_shape_fn((96, 96), |(y, x)| {
            ((x * 19 + y * 31 + (x * y) % 47) % 220 + 15) as u8
        });
        let desc = extract_minimap_descriptor(query.view()).expect("query desc");
        let t0 = Instant::now();
        let maps = loaded.rank_maps_by_descriptor(&desc, 2);
        let top_cells = loaded.rank_cells_for_map_by_descriptor(&desc, maps[0].0, 5);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(maps.len(), 2);
        assert!(!top_cells.is_empty());
        assert!(
            elapsed_ms < 5.0,
            "rank_maps + rank_cells_for_map on 2000 cells took {elapsed_ms:.3} ms (expected < 5 ms)"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
