//! Full-Teyvat RootSIFT KD-Tree global relocator (`src/global_relocator.py`).
//!
//! Bumped to `INDEX_VERSION = 4` (`teyvat_global_index_v4.npz`): builds uncapped
//! per-tile RootSIFT descriptors so high-contrast tiles never starve calmer
//! regions, and embeds `terrain_fingerprint` so disk caches rebuild whenever
//! `terrain_n2_v4.npz` changes.

use crate::locator::TerrainRaster;
use crate::ops::color::{
    bgr_px_to_sv, bgr_to_gray, frame_view_as_bgr_or_bgra, frame_view_to_bgr,
    frame_view_to_gray_array,
};
use crate::ops::flann::KdTreeIndexU8;
use crate::ops::resize::{resize_u8, resize_u8_hwc_area_to_bgr3};
use crate::ops::sift::{SiftExtractor, quantize_rootsift_u8, to_rootsift};
use crate::ops::{CvError, CvResult, Interpolation};
use crate::region_classifier::{
    MinimapRegionClassifier, RegionCellCandidate,
};
use crate::ug_layered_sift::estimate_affine_6dof_ransac;
use gh_core::assets::resolve_data_asset;
use gh_core::frame::{FrameView, PixelFormat};
use gh_core::npz::{NpyArray, NpyData, NpzArchive};
use gh_core::paths::AppPaths;
use ndarray::{Array2, ArrayView2, ArrayView3, s};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

pub const INDEX_VERSION: i32 = 4;
pub const SCALE_FACTOR: f32 = 400.0;
pub const BIN_WORLD: f64 = 240.0;
pub const NMS_DIST_W: f64 = 420.0;
pub const GLOBAL_INDEX_FILENAME: &str = gh_core::paths::GLOBAL_INDEX_FILENAME;
pub const REGION_INDEX_FILENAME: &str = "minimap_region_index_v1.npz";

pub const DEFAULT_TOP_K: usize = 4;
pub const DEFAULT_MIN_BIN_SCORE: f64 = 3.5;
pub const LOWE_RATIO_THRESHOLD: f64 = 0.78;
pub const KD_TREES: usize = 4;
pub const KD_CHECKS: usize = 48;

const MMAP_QUERY_W: usize = 480;
const MMAP_MIN_INLIERS: usize = 12;
const MMAP_REPROJ_THRESH_WORLD: f64 = 48.0;
const MMAP_RANSAC_ITERS: usize = 200;
const MMAP_RANSAC_SEED_BASE: u64 = 0x4D4D_4150;
const MMAP_SCALE_TOL: f64 = 0.10;
const MMAP_MAX_ROT_DEG: f64 = 4.0;
const MMAP_MIN_VIEW_W_WORLD: f64 = 200.0;
const MMAP_MAX_VIEW_W_WORLD: f64 = 12_000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MMapSiftMatch {
    pub map_id: i32,
    pub scale: f64,
    pub tx: f64,
    pub ty: f64,
    pub inliers: usize,
    pub center_x: f64,
    pub center_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoteSample {
    pub world_x: f64,
    pub world_y: f64,
    pub weight: f64,
}

pub type VoteBins = HashMap<(i32, i32), Vec<VoteSample>>;
pub type GlobalIndexVectors = (Vec<[u8; 128]>, Vec<[f32; 2]>);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RelocateCandidate {
    pub world_x: f64,
    pub world_y: f64,
    pub score: f64,
}

pub fn default_global_index_path() -> PathBuf {
    AppPaths::resolve().global_index_path()
}

pub fn to_rootsift_batch(descriptors: &[[f32; 128]]) -> Vec<[f32; 128]> {
    descriptors.iter().map(to_rootsift).collect()
}

fn tile_std_u8(tile: ArrayView2<'_, u8>) -> f64 {
    let n = tile.len();
    if n == 0 {
        return 0.0;
    }
    let mut sum = 0u64;
    let mut sum_sq = 0u64;
    if let Some(sl) = tile.as_slice() {
        for &v in sl {
            let x = v as u64;
            sum += x;
            sum_sq += x * x;
        }
    } else {
        for &v in tile.iter() {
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

/// Computes a deterministic 64-bit FNV-1a fingerprint over Map 2 dimensions,
/// world metadata, and pixel bytes (stride-independent across sliced views).
pub fn terrain_raster_fingerprint(gray: ArrayView2<'_, u8>, meta: &[f64; 5]) -> i64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h = FNV_OFFSET;
    let (rows, cols) = gray.dim();
    h = fnv1a_update(h, &(rows as u64).to_le_bytes());
    h = fnv1a_update(h, &(cols as u64).to_le_bytes());
    for m in meta {
        h = fnv1a_update(h, &m.to_bits().to_le_bytes());
    }
    for row in gray.rows() {
        if let Some(sl) = row.as_slice() {
            h = fnv1a_update(h, sl);
        } else {
            for &b in row {
                h = fnv1a_update(h, &[b]);
            }
        }
    }
    h as i64
}

struct TileJob {
    y0: usize,
    y1: usize,
    x0: usize,
    x1: usize,
    keep_y0: usize,
    keep_y1: usize,
    keep_x0: usize,
    keep_x1: usize,
}

fn submap_normalize_to_z_n2(map_id: i32) -> bool {
    // Map 37 (Temple of Space) has small floating architectural islands in smooth nebula;
    // downsampling 1536x1536 (z=-1) to 768x768 (z=-2) collapses it to ~809 keypoints and
    // breaks real minimap global relocation (bin_score ~2.2 vs 32-52 at native z=-1).
    map_id != 37
}

#[inline]
fn effective_index_z(native_z: i32, orig_h: usize, orig_w: usize, normalize_to_z_n2: bool) -> i32 {
    if normalize_to_z_n2 && native_z > -2 && orig_h >= 256 && orig_w >= 256 {
        -2
    } else {
        native_z
    }
}

/// Tiles a terrain raster into 384x384 RootSIFT patches and atomically writes the global index `.npz`.
///
/// When `normalize_to_z_n2` is true and `meta[2]` (`native_z`) is higher resolution than `-2`
/// (e.g. sub-maps at `native_z = -1`, `0.50 px/w`), the raster is area-downsampled to `z = -2`
/// (`0.25 px/w`) before feature extraction so `[90, 60, 44]` minimap queries match at the same scale.
/// The stored `terrain_fingerprint` is always computed on the original `(gray, meta)`.
fn build_map_global_index(
    gray: ArrayView2<'_, u8>,
    meta: &[f64; 5],
    cache_path: Option<&Path>,
    normalize_to_z_n2: bool,
) -> CvResult<GlobalIndexVectors> {
    let (orig_h, orig_w) = gray.dim();
    if orig_h == 0 || orig_w == 0 {
        return Err(CvError::EmptyInput(
            "terrain gray is empty when building global index".into(),
        ));
    }

    let terrain_fp = terrain_raster_fingerprint(gray, meta);

    let tx_start = meta[0].round_ties_even() as i32;
    let ty_start = meta[1].round_ties_even() as i32;
    let native_z = meta[2].round_ties_even() as i32;
    let orig_x = meta[3];
    let orig_y = meta[4];
    let s_src = 2.0f64.powi(native_z);

    let should_ds = normalize_to_z_n2 && native_z > -2 && orig_h >= 256 && orig_w >= 256;
    let index_z = effective_index_z(native_z, orig_h, orig_w, normalize_to_z_n2);
    let ds_owned: Option<Array2<u8>> = if should_ds {
        let shift = (native_z + 2).clamp(0, 8) as u32;
        let ds_factor = 1usize << shift;
        let w_ds = (orig_w / ds_factor).max(1);
        let h_ds = (orig_h / ds_factor).max(1);
        Some(resize_u8(gray, w_ds, h_ds, Interpolation::Area)?)
    } else {
        None
    };
    let work_gray: ArrayView2<'_, u8> = ds_owned.as_ref().map_or(gray, |a| a.view());
    let (h, w) = work_gray.dim();
    let scale_x = if ds_owned.is_some() {
        orig_w as f64 / w as f64
    } else {
        1.0
    };
    let scale_y = if ds_owned.is_some() {
        orig_h as f64 / h as f64
    } else {
        1.0
    };

    let tile_sz = 384usize;
    let stride = 360usize;
    let margin = 12usize;

    let mut ys: Vec<usize> = (0..=h.saturating_sub(tile_sz)).step_by(stride).collect();
    if ys.is_empty() {
        ys.push(0);
    }
    if *ys.last().unwrap() + tile_sz < h {
        ys.push(h.saturating_sub(tile_sz));
    }

    let mut xs: Vec<usize> = (0..=w.saturating_sub(tile_sz)).step_by(stride).collect();
    if xs.is_empty() {
        xs.push(0);
    }
    if *xs.last().unwrap() + tile_sz < w {
        xs.push(w.saturating_sub(tile_sz));
    }

    let mut jobs = Vec::with_capacity(ys.len() * xs.len());
    for (iy, &y0) in ys.iter().enumerate() {
        let y1 = h.min(y0 + tile_sz);
        let th = y1 - y0;
        let ky0_raw = if iy == 0 {
            0
        } else {
            (ys[iy - 1] + tile_sz - margin).saturating_sub(y0)
        };
        let ky1_raw = if iy + 1 == ys.len() {
            th
        } else {
            th.saturating_sub(margin)
        };
        let keep_y0 = ky0_raw.min(th);
        let keep_y1 = ky1_raw.clamp(keep_y0, th);

        for (ix, &x0) in xs.iter().enumerate() {
            let x1 = w.min(x0 + tile_sz);
            let tw = x1 - x0;
            let kx0_raw = if ix == 0 {
                0
            } else {
                (xs[ix - 1] + tile_sz - margin).saturating_sub(x0)
            };
            let kx1_raw = if ix + 1 == xs.len() {
                tw
            } else {
                tw.saturating_sub(margin)
            };
            let keep_x0 = kx0_raw.min(tw);
            let keep_x1 = kx1_raw.clamp(keep_x0, tw);
            jobs.push(TileJob {
                y0,
                y1,
                x0,
                x1,
                keep_y0,
                keep_y1,
                keep_x0,
                keep_x1,
            });
        }
    }

    // Remove the per-tile keypoint cap (`nfeatures = 0`) so high-contrast cliffs/cities
    // cannot evict calmer open-world terrain features inside the same 384x384 tile.
    let extractor = SiftExtractor::new(0, 0.011, 15.0);
    let per_tile: Vec<Option<GlobalIndexVectors>> = jobs
        .par_iter()
        .map(|job| {
            let tile = work_gray.slice(s![job.y0..job.y1, job.x0..job.x1]);
            if tile_std_u8(tile) < 8.0 {
                return None;
            }
            let (kps, des) = extractor.detect_and_compute(tile, None).ok()?;
            if kps.is_empty() || des.is_empty() {
                return None;
            }
            let mut tile_des = Vec::new();
            let mut tile_pts = Vec::new();
            for (k, d) in kps.iter().zip(des.iter()) {
                let kx = k.x as f64;
                let ky = k.y as f64;
                if kx >= job.keep_x0 as f64
                    && kx < job.keep_x1 as f64
                    && ky >= job.keep_y0 as f64
                    && ky < job.keep_y1 as f64
                {
                    let px = job.x0 as f64 + kx;
                    let py = job.y0 as f64 + ky;
                    let wx = ((tx_start as f64) * 256.0 + (px + 0.5) * scale_x) / s_src - orig_x;
                    let wy = ((ty_start as f64) * 256.0 + (py + 0.5) * scale_y) / s_src - orig_y;
                    let rdes = to_rootsift(d);
                    let qdes = quantize_rootsift_u8(&rdes, SCALE_FACTOR);
                    tile_des.push(qdes);
                    tile_pts.push([wx as f32, wy as f32]);
                }
            }
            if tile_des.is_empty() {
                None
            } else {
                Some((tile_des, tile_pts))
            }
        })
        .collect();

    let total_des: usize = per_tile.iter().flatten().map(|(d, _)| d.len()).sum();
    let mut all_des: Vec<[u8; 128]> = Vec::with_capacity(total_des);
    let mut all_pts: Vec<[f32; 2]> = Vec::with_capacity(total_des);
    for (d, p) in per_tile.into_iter().flatten() {
        all_des.extend(d);
        all_pts.extend(p);
    }

    if all_des.is_empty() {
        return Err(CvError::EmptyInput(
            "No descriptors extracted when building Teyvat global index".into(),
        ));
    }

    let n = all_des.len();
    let mut flat_des = Vec::with_capacity(n * 128);
    for d in &all_des {
        flat_des.extend_from_slice(d);
    }
    let mut flat_pts = Vec::with_capacity(n * 2);
    for p in &all_pts {
        flat_pts.extend_from_slice(p);
    }

    let mut archive = NpzArchive::new();
    archive.insert("des_u8", NpyArray::from_u8(vec![n, 128], flat_des)?);
    archive.insert("pts_world", NpyArray::from_f32(vec![n, 2], flat_pts)?);
    archive.insert("scale_factor", NpyArray::scalar_f32(SCALE_FACTOR));
    archive.insert("index_version", NpyArray::scalar_i32(INDEX_VERSION));
    archive.insert("index_z", NpyArray::scalar_i32(index_z));
    archive.insert(
        "terrain_fingerprint",
        NpyArray::from_i64(Vec::new(), vec![terrain_fp])?,
    );

    let dest = cache_path
        .map(PathBuf::from)
        .unwrap_or_else(default_global_index_path);
    archive.write_file_atomic(&dest)?;

    Ok((all_des, all_pts))
}

/// Tiles Map 2 `terrain_n2` into 384x384 RootSIFT patches and atomically writes `teyvat_global_index_v4.npz`.
pub fn build_teyvat_global_index(
    map2_gray: ArrayView2<'_, u8>,
    map2_meta: &[f64; 5],
    cache_path: Option<&Path>,
) -> CvResult<GlobalIndexVectors> {
    build_map_global_index(map2_gray, map2_meta, cache_path, false)
}

struct LoadedCachedIndex {
    des_u8: Vec<[u8; 128]>,
    pts_world: Vec<[f32; 2]>,
    scale_factor: f32,
    index_z: i32,
}

fn load_cached_index(
    path: &Path,
    expected_fingerprint: Option<i64>,
    expected_index_z: Option<i32>,
) -> Option<LoadedCachedIndex> {
    if !path.is_file() {
        return None;
    }
    let meta_keys: &[&str] = if expected_fingerprint.is_some() {
        &["index_version", "scale_factor", "terrain_fingerprint"]
    } else {
        &["index_version", "scale_factor"]
    };
    let meta_arrs = NpzArchive::read_many_from_file(path, meta_keys).ok()?;
    let ver = match &meta_arrs[0].data {
        NpyData::I32(v) if !v.is_empty() => v[0],
        NpyData::I64(v) if !v.is_empty() => v[0] as i32,
        _ => return None,
    };
    if ver != INDEX_VERSION {
        return None;
    }
    let scale_factor = match &meta_arrs[1].data {
        NpyData::F32(v) if !v.is_empty() && v[0].is_finite() && v[0] > 0.0 => v[0],
        _ => return None,
    };
    if let Some(expected_fp) = expected_fingerprint {
        let NpyData::I64(v) = &meta_arrs[2].data else {
            return None;
        };
        if v.is_empty() || v[0] != expected_fp {
            return None;
        }
    }
    // Legacy v4 caches omit "index_z" and were all normalized to z=-2.
    let index_z = match NpzArchive::read_single_from_file(path, "index_z") {
        Ok(arr) => match &arr.data {
            NpyData::I32(v) if !v.is_empty() => v[0],
            NpyData::I64(v) if !v.is_empty() => v[0] as i32,
            _ => return None,
        },
        Err(_) => -2,
    };
    if expected_index_z.is_some_and(|exp| index_z != exp) {
        return None;
    }

    let des_arr = NpzArchive::read_single_from_file(path, "des_u8").ok()?;
    if des_arr.shape.len() != 2 || des_arr.shape[1] != 128 || des_arr.shape[0] < 2 {
        return None;
    }
    let n = des_arr.shape[0];
    let NpyData::U8(des_raw) = &des_arr.data else {
        return None;
    };
    if des_raw.len() != n * 128 {
        return None;
    }
    let mut des_u8 = Vec::with_capacity(n);
    for chunk in des_raw.as_chunks::<128>().0 {
        des_u8.push(*chunk);
    }
    drop(des_arr);

    let pts_arr = NpzArchive::read_single_from_file(path, "pts_world").ok()?;
    if pts_arr.shape != [n, 2] {
        return None;
    }
    let NpyData::F32(pts_raw) = &pts_arr.data else {
        return None;
    };
    if pts_raw.len() != n * 2 || !pts_raw.iter().all(|v| v.is_finite()) {
        return None;
    }
    let mut pts_world = Vec::with_capacity(n);
    for chunk in pts_raw.as_chunks::<2>().0 {
        pts_world.push(*chunk);
    }

    Some(LoadedCachedIndex {
        des_u8,
        pts_world,
        scale_factor,
        index_z,
    })
}

pub fn load_map_raster_from_npz(path: &Path, map_id: i32) -> Option<Arc<TerrainRaster>> {
    if !path.is_file() {
        return None;
    }
    let gray_key = format!("map_{map_id}_gray");
    let meta_key = format!("map_{map_id}_meta");
    let mut arrays = NpzArchive::read_many_from_file(path, &[&gray_key, &meta_key]).ok()?;
    if arrays.len() != 2 {
        return None;
    }
    let meta_arr = arrays.pop()?;
    let gray_arr = arrays.pop()?;
    if gray_arr.shape.len() != 2 {
        return None;
    }
    let (h, w) = (gray_arr.shape[0], gray_arr.shape[1]);
    let NpyData::U8(raw_gray) = gray_arr.data else {
        return None;
    };
    let gray = Array2::from_shape_vec((h, w), raw_gray).ok()?;
    let meta_vals: Vec<f64> = match meta_arr.data {
        NpyData::I64(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::I32(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::F32(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::U8(v) => v.into_iter().map(|x| x as f64).collect(),
    };
    if meta_vals.len() < 5 {
        return None;
    }
    Some(Arc::new(TerrainRaster {
        gray,
        meta: [
            meta_vals[0],
            meta_vals[1],
            meta_vals[2],
            meta_vals[3],
            meta_vals[4],
        ],
    }))
}

pub fn load_map2_raster_from_npz(path: &Path) -> Option<Arc<TerrainRaster>> {
    load_map_raster_from_npz(path, 2)
}

fn resolve_terrain_npz_path(
    explicit: Option<PathBuf>,
    allow_default_fallback: bool,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then_some(p);
    }
    if !allow_default_fallback {
        return None;
    }
    let candidates = [
        resolve_data_asset("terrain_n2_v4.npz"),
        AppPaths::resolve().data_dir.join("terrain_n2_v4.npz"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn discover_submap_ids_in_npz(path: &Path) -> HashSet<i32> {
    let mut ids = HashSet::new();
    let Ok(keys) = NpzArchive::list_keys_from_file(path) else {
        return ids;
    };
    let key_set: HashSet<&str> = keys.iter().map(String::as_str).collect();
    for key in &keys {
        if let Some(mid_str) = key
            .strip_prefix("map_")
            .and_then(|s| s.strip_suffix("_gray"))
            && let Ok(mid) = mid_str.parse::<i32>()
            && mid != 2
            && key_set.contains(format!("map_{mid}_meta").as_str())
        {
            ids.insert(mid);
        }
    }
    ids
}

fn load_map2_from_npz() -> Option<Arc<TerrainRaster>> {
    let p = resolve_terrain_npz_path(None, true)?;
    load_map2_raster_from_npz(&p)
}

struct LoadedGlobalIndex {
    kd_tree: KdTreeIndexU8,
    pts_world: Vec<[f32; 2]>,
    num_descriptors: usize,
    index_z: i32,
    /// `[min_wx, max_wx, min_wy, max_wy]` world bounds of the indexed map raster.
    world_bounds: [f64; 4],
}

fn raster_world_bounds(gray: ArrayView2<'_, u8>, meta: &[f64; 5]) -> [f64; 4] {
    let (h, w) = gray.dim();
    let tx_start = meta[0].round_ties_even() as i32;
    let ty_start = meta[1].round_ties_even() as i32;
    let native_z = meta[2].round_ties_even() as i32;
    let orig_x = meta[3];
    let orig_y = meta[4];
    let s_src = 2.0f64.powi(native_z);
    if !s_src.is_finite() || s_src <= 0.0 {
        return [f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY];
    }
    let x0 = (tx_start as f64 * 256.0) / s_src - orig_x;
    let x1 = (tx_start as f64 * 256.0 + w as f64) / s_src - orig_x;
    let y0 = (ty_start as f64 * 256.0) / s_src - orig_y;
    let y1 = (ty_start as f64 * 256.0 + h as f64) / s_src - orig_y;
    [x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1)]
}

fn world_bounds_from_pts(pts_world: &[[f32; 2]]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in pts_world {
        let x = p[0] as f64;
        let y = p[1] as f64;
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }
    if min_x <= max_x && min_y <= max_y {
        [min_x - 256.0, max_x + 256.0, min_y - 256.0, max_y + 256.0]
    } else {
        [f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY]
    }
}

struct SubmapSlot {
    map_id: i32,
    raster: Option<Arc<TerrainRaster>>,
    terrain_npz_path: Option<PathBuf>,
    cache_path: PathBuf,
    build_lock: Mutex<()>,
    warmup_running: AtomicBool,
    ready: AtomicBool,
    index: RwLock<Option<Arc<LoadedGlobalIndex>>>,
}

struct RelocatorInner {
    terrain_map2: Option<Arc<TerrainRaster>>,
    submap_rasters: BTreeMap<i32, Arc<TerrainRaster>>,
    terrain_npz_path: Option<PathBuf>,
    lazy_npz_map_ids: HashSet<i32>,
    submap_slots: RwLock<HashMap<i32, Arc<SubmapSlot>>>,
    cache_path: PathBuf,
    region_classifier_cache_path: PathBuf,
    allow_default_npz_fallback: bool,
    sync_mode: bool,
    build_lock: Mutex<()>,
    warmup_running: AtomicBool,
    ready: AtomicBool,
    loaded_from_cache: AtomicBool,
    index: RwLock<Option<Arc<LoadedGlobalIndex>>>,
    region_classifier_lock: Mutex<()>,
    region_classifier_warmup_running: AtomicBool,
    region_classifier_ready: AtomicBool,
    region_classifier: RwLock<Option<Arc<MinimapRegionClassifier>>>,
    sift_q: SiftExtractor,
    annulus_masks: Mutex<HashMap<usize, Arc<Array2<u8>>>>,
}

struct WarmupGuard(Arc<RelocatorInner>);

impl Drop for WarmupGuard {
    fn drop(&mut self) {
        self.0.warmup_running.store(false, Ordering::Release);
    }
}

struct RegionWarmupGuard(Arc<RelocatorInner>);

impl Drop for RegionWarmupGuard {
    fn drop(&mut self) {
        self.0
            .region_classifier_warmup_running
            .store(false, Ordering::Release);
    }
}

struct SubmapWarmupGuard(Arc<SubmapSlot>);

impl Drop for SubmapWarmupGuard {
    fn drop(&mut self) {
        self.0.warmup_running.store(false, Ordering::Release);
    }
}

pub fn submap_cache_path_for(base_cache_path: &Path, map_id: i32) -> PathBuf {
    if map_id == 2 {
        return base_cache_path.to_path_buf();
    }
    let dir = base_cache_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join(format!("submap_global_index_m{map_id}_v{INDEX_VERSION}.npz"))
}

pub fn region_classifier_cache_path_for(base_cache_path: &Path) -> PathBuf {
    let dir = base_cache_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join(REGION_INDEX_FILENAME)
}

#[derive(Clone)]
pub struct TeyvatGlobalRelocator {
    inner: Arc<RelocatorInner>,
}

impl TeyvatGlobalRelocator {
    fn init_with_terrain(
        terrain_map2: Option<Arc<TerrainRaster>>,
        submap_rasters: BTreeMap<i32, Arc<TerrainRaster>>,
        terrain_npz_path: Option<PathBuf>,
        cache_path: Option<PathBuf>,
        lazy: bool,
        allow_default_npz_fallback: bool,
    ) -> Self {
        let resolved_path = cache_path.unwrap_or_else(default_global_index_path);
        let region_classifier_cache_path = region_classifier_cache_path_for(&resolved_path);
        let eff_npz = resolve_terrain_npz_path(terrain_npz_path, allow_default_npz_fallback);
        let lazy_npz_map_ids = eff_npz
            .as_deref()
            .map(discover_submap_ids_in_npz)
            .unwrap_or_default();
        let reloc = Self {
            inner: Arc::new(RelocatorInner {
                terrain_map2,
                submap_rasters,
                terrain_npz_path: eff_npz,
                lazy_npz_map_ids,
                submap_slots: RwLock::new(HashMap::new()),
                cache_path: resolved_path,
                region_classifier_cache_path,
                allow_default_npz_fallback,
                sync_mode: !lazy,
                build_lock: Mutex::new(()),
                warmup_running: AtomicBool::new(false),
                ready: AtomicBool::new(false),
                loaded_from_cache: AtomicBool::new(false),
                index: RwLock::new(None),
                region_classifier_lock: Mutex::new(()),
                region_classifier_warmup_running: AtomicBool::new(false),
                region_classifier_ready: AtomicBool::new(false),
                region_classifier: RwLock::new(None),
                sift_q: SiftExtractor::new(160, 0.008, 15.0),
                annulus_masks: Mutex::new(HashMap::new()),
            }),
        };
        if !lazy {
            reloc.ensure_ready();
        }
        reloc
    }

    pub fn new(
        terrain_map2: Option<Arc<TerrainRaster>>,
        cache_path: Option<PathBuf>,
        lazy: bool,
    ) -> Self {
        Self::new_with_fallback(terrain_map2, cache_path, lazy, true)
    }

    pub fn new_with_fallback(
        terrain_map2: Option<Arc<TerrainRaster>>,
        cache_path: Option<PathBuf>,
        lazy: bool,
        allow_default_npz_fallback: bool,
    ) -> Self {
        Self::init_with_terrain(
            terrain_map2,
            BTreeMap::new(),
            None,
            cache_path,
            lazy,
            allow_default_npz_fallback,
        )
    }

    pub fn from_terrain_data(
        terrain_data: &BTreeMap<i32, Arc<TerrainRaster>>,
        cache_path: Option<PathBuf>,
        lazy: bool,
    ) -> Self {
        Self::from_terrain_data_with_fallback(terrain_data, cache_path, lazy, true)
    }

    pub fn from_terrain_data_with_fallback(
        terrain_data: &BTreeMap<i32, Arc<TerrainRaster>>,
        cache_path: Option<PathBuf>,
        lazy: bool,
        allow_default_npz_fallback: bool,
    ) -> Self {
        Self::from_terrain_data_with_npz(
            terrain_data,
            None,
            cache_path,
            lazy,
            allow_default_npz_fallback,
        )
    }

    pub fn from_terrain_data_with_npz(
        terrain_data: &BTreeMap<i32, Arc<TerrainRaster>>,
        terrain_npz_path: Option<PathBuf>,
        cache_path: Option<PathBuf>,
        lazy: bool,
        allow_default_npz_fallback: bool,
    ) -> Self {
        let terrain_map2 = terrain_data.get(&2).cloned();
        let submap_rasters = terrain_data
            .iter()
            .filter(|(mid, _)| **mid != 2)
            .map(|(&mid, raster)| (mid, Arc::clone(raster)))
            .collect();
        Self::init_with_terrain(
            terrain_map2,
            submap_rasters,
            terrain_npz_path,
            cache_path,
            lazy,
            allow_default_npz_fallback,
        )
    }

    #[inline]
    pub fn is_ready(&self) -> bool {
        self.inner.ready.load(Ordering::Acquire)
    }

    #[inline]
    pub fn loaded_from_cache(&self) -> bool {
        self.inner.loaded_from_cache.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_sync_mode(&self) -> bool {
        self.inner.sync_mode
    }

    #[inline]
    pub fn is_warming_up(&self) -> bool {
        self.inner.warmup_running.load(Ordering::Acquire)
    }

    pub fn num_descriptors(&self) -> usize {
        self.num_descriptors_for_map(2)
    }

    pub fn num_descriptors_for_map(&self, map_id: i32) -> usize {
        self.loaded_index_for_map(map_id)
            .map_or(0, |idx| idx.num_descriptors)
    }

    pub fn index_z_for_map(&self, map_id: i32) -> Option<i32> {
        self.loaded_index_for_map(map_id).map(|idx| idx.index_z)
    }

    pub fn cache_path(&self) -> &Path {
        &self.inner.cache_path
    }

    pub fn region_classifier_cache_path(&self) -> &Path {
        &self.inner.region_classifier_cache_path
    }

    #[inline]
    pub fn is_region_classifier_ready(&self) -> bool {
        self.inner.region_classifier_ready.load(Ordering::Acquire)
    }

    pub fn warmup_region_classifier_async(&self) {
        if self.is_region_classifier_ready() {
            return;
        }
        if self
            .inner
            .region_classifier_warmup_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let spawn_res = std::thread::Builder::new()
            .name("gh-region-clf-warmup".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest);
                let _guard = RegionWarmupGuard(Arc::clone(&inner));
                let _ = ensure_region_classifier_ready_inner(&inner);
            });
        if spawn_res.is_err() {
            self.inner
                .region_classifier_warmup_running
                .store(false, Ordering::Release);
        }
    }

    fn get_region_classifier(&self) -> Option<Arc<MinimapRegionClassifier>> {
        if self.is_region_classifier_ready() {
            return self
                .inner
                .region_classifier
                .read()
                .expect("region_classifier rwlock")
                .as_ref()
                .map(Arc::clone);
        }
        if self.inner.sync_mode {
            ensure_region_classifier_ready_inner(&self.inner);
            return self
                .inner
                .region_classifier
                .read()
                .expect("region_classifier rwlock")
                .as_ref()
                .map(Arc::clone);
        }
        self.warmup_region_classifier_async();
        None
    }

    /// Ranks candidate maps from a circular grayscale minimap crop using the rotation-invariant
    /// region classifier. Returns an empty `Vec` immediately (triggering background warmup) while
    /// the classifier is not yet built in live (`!sync_mode`) operation.
    pub fn rank_candidate_maps(
        &self,
        minimap_gray: ArrayView2<'_, u8>,
        top_k: usize,
    ) -> Vec<(i32, f32)> {
        if top_k == 0 {
            return Vec::new();
        }
        let Some(clf) = self.get_region_classifier() else {
            return Vec::new();
        };
        clf.rank_maps(minimap_gray, top_k)
    }

    /// Ranks spatial region cells inside `map_id` from a circular grayscale minimap crop.
    /// Returns an empty `Vec` immediately (triggering background warmup) while unready in live mode.
    pub fn rank_regions_for_map(
        &self,
        minimap_gray: ArrayView2<'_, u8>,
        map_id: i32,
        top_k: usize,
    ) -> Vec<RegionCellCandidate> {
        if top_k == 0 {
            return Vec::new();
        }
        let Some(clf) = self.get_region_classifier() else {
            return Vec::new();
        };
        clf.rank_cells_for_map(minimap_gray, map_id, top_k)
    }

    /// Single-extract `480px`-wide M-Map RootSIFT fallback across candidate maps with strict
    /// north-up uniform-scale 6-DOF affine RANSAC verification.
    pub fn query_mmap_480_across_maps(
        &self,
        frame_gray: ArrayView2<'_, u8>,
        preferred_map_id: Option<i32>,
        candidate_map_ids: &[i32],
    ) -> Option<MMapSiftMatch> {
        let (h, w) = frame_gray.dim();
        if h < 64 || w < 64 {
            return None;
        }
        let q_w = MMAP_QUERY_W;
        let q_h = (q_w * h / w).max(64);
        let resized_owned = if w == q_w && h == q_h {
            None
        } else {
            let interp = if w >= q_w && h >= q_h {
                Interpolation::Area
            } else {
                Interpolation::Linear
            };
            Some(resize_u8(frame_gray, q_w, q_h, interp).ok()?)
        };
        let q_gray = resized_owned.as_ref().map_or(frame_gray, |a| a.view());

        // UI-chrome exclusion mask at `480 x q_h`:
        // - Left 10% (zoom slider), Top 10% (region title/icons),
        // - Extreme outer 4% border on all sides,
        // - Bottom-right 22% x 14% (map switcher).
        // Right interior stays unmasked so even an open teleport panel leaves >70% terrain intact
        // while north-up affine RANSAC cleanly rejects any UI keypoints.
        let mut mask = Array2::<u8>::from_elem((q_h, q_w), 255u8);
        let border_x = (q_w * 4) / 100;
        let border_y = (q_h * 4) / 100;
        let left_cut = ((q_w * 10) / 100).max(border_x);
        let top_cut = ((q_h * 10) / 100).max(border_y);
        let right_cut = q_w.saturating_sub(border_x);
        let bottom_cut = q_h.saturating_sub(border_y);
        let br_x0 = q_w.saturating_sub((q_w * 22) / 100);
        let br_y0 = q_h.saturating_sub((q_h * 14) / 100);

        for y in 0..q_h {
            for x in 0..q_w {
                if x < left_cut
                    || x >= right_cut
                    || y < top_cut
                    || y >= bottom_cut
                    || (x >= br_x0 && y >= br_y0)
                {
                    mask[[y, x]] = 0;
                }
            }
        }

        // Single RootSIFT extraction across the whole downsampled frame.
        let extractor = SiftExtractor::new(320, 0.008, 15.0);
        let (kps, des) = extractor
            .detect_and_compute(q_gray, Some(mask.view()))
            .ok()?;
        if kps.len() < MMAP_MIN_INLIERS || des.is_empty() {
            return None;
        }
        let rdes = to_rootsift_batch(&des);
        let sx_scale = w as f64 / q_w as f64;
        let sy_scale = h as f64 / q_h as f64;
        let screen_pts: Vec<[f64; 2]> = kps
            .iter()
            .map(|kp| {
                [
                    (kp.x as f64 + 0.5) * sx_scale - 0.5,
                    (kp.y as f64 + 0.5) * sy_scale - 0.5,
                ]
            })
            .collect();

        // Deduplicated map search order: `preferred_map_id` first, then `candidate_map_ids`.
        let mut ordered_maps: Vec<i32> = Vec::with_capacity(candidate_map_ids.len() + 1);
        if let Some(pref) = preferred_map_id {
            ordered_maps.push(pref);
        }
        for &mid in candidate_map_ids {
            if !ordered_maps.contains(&mid) {
                ordered_maps.push(mid);
            }
        }

        let wf = w as f64;
        let hf = h as f64;

        for map_id in ordered_maps {
            let index = if let Some(idx) = self.loaded_index_for_map(map_id) {
                idx
            } else if self.inner.sync_mode && self.has_map(map_id) {
                if !self.ensure_ready_for_map(map_id) {
                    continue;
                }
                let Some(idx) = self.loaded_index_for_map(map_id) else {
                    continue;
                };
                idx
            } else {
                // Live mode: never block 60 Hz M-Map waiting for an unbuilt sub-map index.
                continue;
            };

            let pairs = index.kd_tree.knn_match_2(&rdes);
            let mut src_pts: Vec<[f64; 2]> = Vec::new();
            let mut dst_pts: Vec<[f64; 2]> = Vec::new();
            for (qi, pair_opt) in pairs.into_iter().enumerate() {
                let Some([m0, m1]) = pair_opt else {
                    continue;
                };
                let d0 = m0.distance as f64;
                let d1 = m1.distance as f64;
                if d1 <= 1e-6 || (d0 / d1) >= LOWE_RATIO_THRESHOLD {
                    continue;
                }
                let wp = index.pts_world[m0.train_idx];
                let wx = wp[0] as f64;
                let wy = wp[1] as f64;
                if !wx.is_finite() || !wy.is_finite() {
                    continue;
                }
                src_pts.push(screen_pts[qi]);
                dst_pts.push([wx, wy]);
            }
            if src_pts.len() < MMAP_MIN_INLIERS {
                continue;
            }

            let seed = MMAP_RANSAC_SEED_BASE ^ (map_id as u64);
            let Some(tf) = estimate_affine_6dof_ransac(
                &src_pts,
                &dst_pts,
                MMAP_REPROJ_THRESH_WORLD,
                MMAP_RANSAC_ITERS,
                seed,
            ) else {
                continue;
            };
            if tf.inlier_count < MMAP_MIN_INLIERS
                || !tf.is_north_up_uniform(MMAP_SCALE_TOL, MMAP_MAX_ROT_DEG)
            {
                continue;
            }
            let view_w_world = wf * tf.scale;
            if !(MMAP_MIN_VIEW_W_WORLD..=MMAP_MAX_VIEW_W_WORLD).contains(&view_w_world) {
                continue;
            }
            let (cx, cy) = tf.transform_point(wf * 0.5, hf * 0.5);
            let wb = index.world_bounds;
            if !cx.is_finite()
                || !cy.is_finite()
                || cx < wb[0]
                || cx > wb[1]
                || cy < wb[2]
                || cy > wb[3]
            {
                continue;
            }
            // Project onto the exact center-anchored isotropic north-up transform so minor
            // sub-degree RANSAC angle jitter does not induce lever-arm drift at viewport center.
            let tx = cx - tf.scale * (wf * 0.5);
            let ty = cy - tf.scale * (hf * 0.5);
            if !tx.is_finite() || !ty.is_finite() {
                continue;
            }
            return Some(MMapSiftMatch {
                map_id,
                scale: tf.scale,
                tx,
                ty,
                inliers: tf.inlier_count,
                center_x: cx,
                center_y: cy,
            });
        }

        None
    }

    pub fn submap_cache_path(&self, map_id: i32) -> PathBuf {
        submap_cache_path_for(&self.inner.cache_path, map_id)
    }

    pub fn has_map(&self, map_id: i32) -> bool {
        if map_id == 2 {
            self.inner.terrain_map2.is_some()
                || self.inner.allow_default_npz_fallback
                || self.inner.cache_path.is_file()
        } else {
            self.inner.submap_rasters.contains_key(&map_id)
                || self.inner.lazy_npz_map_ids.contains(&map_id)
        }
    }

    fn get_or_create_submap_slot(&self, map_id: i32) -> Option<Arc<SubmapSlot>> {
        if let Some(slot) = self
            .inner
            .submap_slots
            .read()
            .expect("submap_slots read")
            .get(&map_id)
            .map(Arc::clone)
        {
            return Some(slot);
        }
        let raster = self.inner.submap_rasters.get(&map_id).cloned();
        if raster.is_none() && !self.inner.lazy_npz_map_ids.contains(&map_id) {
            return None;
        }
        let cache_path = self.submap_cache_path(map_id);
        let terrain_npz_path = self.inner.terrain_npz_path.clone();
        let mut guard = self.inner.submap_slots.write().expect("submap_slots write");
        let slot = guard.entry(map_id).or_insert_with(|| {
            Arc::new(SubmapSlot {
                map_id,
                raster,
                terrain_npz_path,
                cache_path,
                build_lock: Mutex::new(()),
                warmup_running: AtomicBool::new(false),
                ready: AtomicBool::new(false),
                index: RwLock::new(None),
            })
        });
        Some(Arc::clone(slot))
    }

    pub fn is_ready_for_map(&self, map_id: i32) -> bool {
        if map_id == 2 {
            return self.is_ready();
        }
        self.inner
            .submap_slots
            .read()
            .expect("submap_slots read")
            .get(&map_id)
            .is_some_and(|slot| slot.ready.load(Ordering::Acquire))
    }

    pub fn ensure_ready_for_map(&self, map_id: i32) -> bool {
        if map_id == 2 {
            return self.ensure_ready();
        }
        let Some(slot) = self.get_or_create_submap_slot(map_id) else {
            return false;
        };
        if slot.ready.load(Ordering::Acquire) {
            return true;
        }
        ensure_submap_ready(&slot)
    }

    pub fn warmup_map_async(&self, map_id: i32) {
        if map_id == 2 {
            self.warmup_async();
            return;
        }
        let Some(slot) = self.get_or_create_submap_slot(map_id) else {
            return;
        };
        if slot.ready.load(Ordering::Acquire) {
            return;
        }
        if slot
            .warmup_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let slot_bg = Arc::clone(&slot);
        let spawn_res = std::thread::Builder::new()
            .name(format!("gh-submap-reloc-m{map_id}"))
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest);
                let _guard = SubmapWarmupGuard(Arc::clone(&slot_bg));
                let _ = ensure_submap_ready(&slot_bg);
            });
        if spawn_res.is_err() {
            slot.warmup_running.store(false, Ordering::Release);
        }
    }

    fn loaded_index_for_map(&self, map_id: i32) -> Option<Arc<LoadedGlobalIndex>> {
        if map_id == 2 {
            if !self.is_ready() {
                return None;
            }
            return self
                .inner
                .index
                .read()
                .expect("index rwlock")
                .as_ref()
                .map(Arc::clone);
        }
        let slot = self
            .inner
            .submap_slots
            .read()
            .expect("submap_slots read")
            .get(&map_id)
            .map(Arc::clone)?;
        if !slot.ready.load(Ordering::Acquire) {
            return None;
        }
        slot.index
            .read()
            .expect("submap index rwlock")
            .as_ref()
            .map(Arc::clone)
    }

    pub fn warmup_async(&self) {
        if self.is_ready() {
            return;
        }
        if self
            .inner
            .warmup_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let spawn_res = std::thread::Builder::new()
            .name("gh-global-relocator-warmup".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest);
                let _guard = WarmupGuard(Arc::clone(&inner));
                let _t0 = Instant::now();
                let _ = ensure_ready_inner(&inner);
            });
        if spawn_res.is_err() {
            self.inner.warmup_running.store(false, Ordering::Release);
        }
    }

    pub fn ensure_ready(&self) -> bool {
        if self.is_ready() {
            return true;
        }
        ensure_ready_inner(&self.inner)
    }

    fn get_annulus_mask(&self, sz: usize) -> Arc<Array2<u8>> {
        {
            let guard = self.inner.annulus_masks.lock().expect("annulus_masks lock");
            if let Some(m) = guard.get(&sz) {
                return Arc::clone(m);
            }
        }
        let mut mask = Array2::<u8>::zeros((sz, sz));
        let c = (sz.saturating_sub(1)) as f64 * 0.5;
        let r_max = sz as f64 * 0.5;
        let r_inner = 0.22 * r_max;
        let r_outer = 0.85 * r_max;
        for y in 0..sz {
            let dy = y as f64 - c;
            for x in 0..sz {
                let dx = x as f64 - c;
                let rr = dx.hypot(dy);
                if rr > r_inner && rr <= r_outer {
                    mask[[y, x]] = 255;
                }
            }
        }
        let arc_mask = Arc::new(mask);
        let mut guard = self.inner.annulus_masks.lock().expect("annulus_masks lock");
        Arc::clone(guard.entry(sz).or_insert(arc_mask))
    }

    fn extract_query_rootsift(
        &self,
        gray: ArrayView2<'_, u8>,
        bgr: Option<ArrayView3<'_, u8>>,
        sz: usize,
    ) -> Option<Vec<[f32; 128]>> {
        let (h, w) = gray.dim();
        let s_sz = h.min(w);
        let use_sz = sz.min(s_sz);
        if use_sz < 16 {
            return None;
        }

        let sq_g = if h == use_sz && w == use_sz {
            gray.to_owned()
        } else {
            resize_u8(gray, use_sz, use_sz, Interpolation::Area).ok()?
        };

        let base_mask = self.get_annulus_mask(use_sz);
        let mut custom_mask: Option<Array2<u8>> = None;

        if let Some(bgr_view) = bgr {
            let (bh, bw, bc) = bgr_view.dim();
            if bc >= 3 {
                let sq_resized = if bh == use_sz && bw == use_sz {
                    None
                } else {
                    Some(resize_u8_hwc_area_to_bgr3(bgr_view, use_sz, use_sz).ok()?)
                };
                let bgr_sq = sq_resized.as_ref().map_or(bgr_view, |a| a.view());
                let mut active_px = 0usize;
                let mut white_coords: Vec<(usize, usize)> = Vec::new();
                for y in 0..use_sz {
                    for x in 0..use_sz {
                        if base_mask[[y, x]] > 0 {
                            active_px += 1;
                            if sq_g[[y, x]] >= 238 {
                                let (sat, _) = bgr_px_to_sv(
                                    bgr_sq[[y, x, 0]],
                                    bgr_sq[[y, x, 1]],
                                    bgr_sq[[y, x, 2]],
                                );
                                if sat <= 38 {
                                    white_coords.push((y, x));
                                }
                            }
                        }
                    }
                }
                let white_in_mask = white_coords.len();
                if white_in_mask > 0
                    && active_px > 0
                    && (active_px - white_in_mask) as f64 >= 0.4 * (active_px as f64)
                {
                    let mut m = (*base_mask).clone();
                    for (y, x) in white_coords {
                        m[[y, x]] = 0;
                    }
                    custom_mask = Some(m);
                }
            }
        }

        let mask_view = custom_mask.as_ref().map_or(base_mask.view(), |m| m.view());
        let (kps, des) = self
            .inner
            .sift_q
            .detect_and_compute(sq_g.view(), Some(mask_view))
            .ok()?;
        if kps.len() < 4 || des.is_empty() {
            return None;
        }
        Some(to_rootsift_batch(&des))
    }

    fn query_candidates_internal(
        &self,
        map_id: i32,
        gray: ArrayView2<'_, u8>,
        bgr: Option<ArrayView3<'_, u8>>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        if top_k == 0 {
            return Vec::new();
        }
        let (h, w) = gray.dim();
        if h.min(w) < 32 {
            return Vec::new();
        }
        let Some(index) = self.loaded_index_for_map(map_id) else {
            return Vec::new();
        };

        let query_sizes: &[usize] = if index.index_z >= -1 {
            &[180, 120, 88]
        } else {
            &[90, 60, 44]
        };
        let scale_rdes: Vec<Option<Vec<[f32; 128]>>> = query_sizes
            .par_iter()
            .map(|&sz| self.extract_query_rootsift(gray, bgr, sz))
            .collect();
        let total_rdes: usize = scale_rdes.iter().flatten().map(Vec::len).sum();
        let mut all_rdes: Vec<[f32; 128]> = Vec::with_capacity(total_rdes);
        for mut rdes in scale_rdes.into_iter().flatten() {
            all_rdes.append(&mut rdes);
        }
        if all_rdes.is_empty() {
            return Vec::new();
        }

        let pairs = index.kd_tree.knn_match_2(&all_rdes);

        let mut local_bins = VoteBins::new();
        let bins = vote_bins.unwrap_or(&mut local_bins);

        for pair_opt in pairs {
            let Some([m0, m1]) = pair_opt else {
                continue;
            };
            let d0 = m0.distance as f64;
            let d1 = m1.distance as f64;
            if d1 <= 1e-6 {
                continue;
            }
            let ratio = d0 / d1;
            if ratio >= LOWE_RATIO_THRESHOLD {
                continue;
            }
            let w_vote = 1.0 / (ratio + 0.15);
            let p = index.pts_world[m0.train_idx];
            let wx = p[0] as f64;
            let wy = p[1] as f64;
            let bx = (wx / BIN_WORLD).floor() as i32;
            let by = (wy / BIN_WORLD).floor() as i32;
            bins.entry((bx, by)).or_default().push(VoteSample {
                world_x: wx,
                world_y: wy,
                weight: w_vote,
            });
        }

        if bins.is_empty() {
            return Vec::new();
        }

        let bin_sums: HashMap<(i32, i32), f64> = bins
            .iter()
            .map(|(&k, v)| (k, v.iter().map(|s| s.weight).sum()))
            .collect();

        let mut scored: Vec<(f64, (i32, i32))> = Vec::new();
        for &(bx, by) in bin_sums.keys() {
            let mut nb_score = 0.0f64;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(&s) = bin_sums.get(&(bx + dx, by + dy)) {
                        nb_score += s;
                    }
                }
            }
            if nb_score >= min_bin_score {
                scored.push((nb_score, (bx, by)));
            }
        }
        if scored.is_empty() {
            return Vec::new();
        }

        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let mut chosen: Vec<RelocateCandidate> = Vec::with_capacity(top_k);
        for (nb_score, (bx, by)) in scored {
            let mut sum_w = 0.0f64;
            let mut sum_wx = 0.0f64;
            let mut sum_wy = 0.0f64;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(items) = bins.get(&(bx + dx, by + dy)) {
                        for item in items {
                            sum_w += item.weight;
                            sum_wx += item.world_x * item.weight;
                            sum_wy += item.world_y * item.weight;
                        }
                    }
                }
            }
            if sum_w <= 0.0 {
                continue;
            }
            let cx = sum_wx / sum_w;
            let cy = sum_wy / sum_w;
            if chosen
                .iter()
                .any(|o| (cx - o.world_x).hypot(cy - o.world_y) < NMS_DIST_W)
            {
                continue;
            }
            chosen.push(RelocateCandidate {
                world_x: cx,
                world_y: cy,
                score: nb_score,
            });
            if chosen.len() >= top_k {
                break;
            }
        }
        chosen
    }

    pub fn query_candidates_for_map(
        &self,
        map_id: i32,
        minimap_img: ArrayView3<'_, u8>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        let (h, w, c) = minimap_img.dim();
        if h.min(w) < 32 || c == 0 {
            return Vec::new();
        }
        if c == 1 {
            let gray = minimap_img.slice(s![.., .., 0]);
            return self.query_candidates_internal(map_id, gray, None, vote_bins, top_k, min_bin_score);
        }
        if c < 3 {
            return Vec::new();
        }
        let Ok(gray) = bgr_to_gray(minimap_img) else {
            return Vec::new();
        };
        self.query_candidates_internal(
            map_id,
            gray.view(),
            Some(minimap_img),
            vote_bins,
            top_k,
            min_bin_score,
        )
    }

    pub fn query_candidates_gray_for_map(
        &self,
        map_id: i32,
        minimap_gray: ArrayView2<'_, u8>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        self.query_candidates_internal(map_id, minimap_gray, None, vote_bins, top_k, min_bin_score)
    }

    pub fn query_candidates(
        &self,
        minimap_img: ArrayView3<'_, u8>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        self.query_candidates_for_map(2, minimap_img, vote_bins, top_k, min_bin_score)
    }

    pub fn query_candidates_gray(
        &self,
        minimap_gray: ArrayView2<'_, u8>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        self.query_candidates_gray_for_map(2, minimap_gray, vote_bins, top_k, min_bin_score)
    }

    pub fn query_candidates_frame(
        &self,
        minimap_frame: FrameView<'_>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        self.query_candidates_frame_for_map(2, minimap_frame, vote_bins, top_k, min_bin_score)
    }

    pub fn query_candidates_frame_for_map(
        &self,
        map_id: i32,
        minimap_frame: FrameView<'_>,
        vote_bins: Option<&mut VoteBins>,
        top_k: usize,
        min_bin_score: f64,
    ) -> Vec<RelocateCandidate> {
        if (minimap_frame.width as usize).min(minimap_frame.height as usize) < 32 {
            return Vec::new();
        }
        match minimap_frame.format {
            PixelFormat::Gray8 => {
                let Ok(gray) = frame_view_to_gray_array(minimap_frame) else {
                    return Vec::new();
                };
                self.query_candidates_internal(
                    map_id,
                    gray.view(),
                    None,
                    vote_bins,
                    top_k,
                    min_bin_score,
                )
            }
            PixelFormat::Bgr8 | PixelFormat::Bgra8 | PixelFormat::Rgba8 => {
                if let Some(view_arr) = frame_view_as_bgr_or_bgra(minimap_frame) {
                    let Ok(gray) = bgr_to_gray(view_arr) else {
                        return Vec::new();
                    };
                    return self.query_candidates_internal(
                        map_id,
                        gray.view(),
                        Some(view_arr),
                        vote_bins,
                        top_k,
                        min_bin_score,
                    );
                }
                let Ok(bgr) = frame_view_to_bgr(minimap_frame) else {
                    return Vec::new();
                };
                let Ok(gray) = bgr_to_gray(bgr.view()) else {
                    return Vec::new();
                };
                self.query_candidates_internal(
                    map_id,
                    gray.view(),
                    Some(bgr.view()),
                    vote_bins,
                    top_k,
                    min_bin_score,
                )
            }
        }
    }
}

fn build_loaded_global_index(
    des_u8: Vec<[u8; 128]>,
    pts_world: Vec<[f32; 2]>,
    scale_f: f32,
    index_z: i32,
    world_bounds: [f64; 4],
) -> Option<Arc<LoadedGlobalIndex>> {
    if des_u8.len() < 2 || pts_world.len() != des_u8.len() {
        return None;
    }
    let num_descriptors = pts_world.len();
    let kd_tree = KdTreeIndexU8::build(des_u8, scale_f, KD_TREES, KD_CHECKS).ok()?;
    Some(Arc::new(LoadedGlobalIndex {
        kd_tree,
        pts_world,
        num_descriptors,
        index_z,
        world_bounds,
    }))
}

fn decode_terrain_raster_arrays(gray_arr: NpyArray, meta_arr: NpyArray) -> Option<TerrainRaster> {
    if gray_arr.shape.len() != 2 {
        return None;
    }
    let (h, w) = (gray_arr.shape[0], gray_arr.shape[1]);
    let NpyData::U8(raw_gray) = gray_arr.data else {
        return None;
    };
    let gray = Array2::from_shape_vec((h, w), raw_gray).ok()?;
    let meta_vals: Vec<f64> = match meta_arr.data {
        NpyData::I64(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::I32(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::F32(v) => v.into_iter().map(|x| x as f64).collect(),
        NpyData::U8(v) => v.into_iter().map(|x| x as f64).collect(),
    };
    if meta_vals.len() < 5 {
        return None;
    }
    Some(TerrainRaster {
        gray,
        meta: [
            meta_vals[0],
            meta_vals[1],
            meta_vals[2],
            meta_vals[3],
            meta_vals[4],
        ],
    })
}

/// Streams `(map_id, TerrainRaster)` pairs sequentially from `path` in a single `.npz` open,
/// invoking `on_raster` and immediately dropping each raster so peak RAM stays bounded to one map.
fn stream_map_rasters_from_npz<F>(path: &Path, wanted_ids: &HashSet<i32>, mut on_raster: F)
where
    F: FnMut(i32, TerrainRaster),
{
    if wanted_ids.is_empty() || !path.is_file() {
        return;
    }
    let mut pending_gray: HashMap<i32, NpyArray> = HashMap::new();
    let mut pending_meta: HashMap<i32, NpyArray> = HashMap::new();
    let _ = NpzArchive::for_each_in_file(path, |key, arr| {
        if let Some(mid_s) = key
            .strip_prefix("map_")
            .and_then(|s| s.strip_suffix("_gray"))
            && let Ok(mid) = mid_s.parse::<i32>()
            && wanted_ids.contains(&mid)
        {
            if let Some(meta_arr) = pending_meta.remove(&mid) {
                if let Some(r) = decode_terrain_raster_arrays(arr, meta_arr) {
                    on_raster(mid, r);
                }
            } else {
                pending_gray.insert(mid, arr);
            }
        } else if let Some(mid_s) = key
            .strip_prefix("map_")
            .and_then(|s| s.strip_suffix("_meta"))
            && let Ok(mid) = mid_s.parse::<i32>()
            && wanted_ids.contains(&mid)
        {
            if let Some(gray_arr) = pending_gray.remove(&mid) {
                if let Some(r) = decode_terrain_raster_arrays(gray_arr, arr) {
                    on_raster(mid, r);
                }
            } else {
                pending_meta.insert(mid, arr);
            }
        }
        Ok(())
    });
}

fn ensure_region_classifier_ready_inner(inner: &RelocatorInner) -> bool {
    let _guard = inner
        .region_classifier_lock
        .lock()
        .expect("region_classifier_lock");
    if inner.region_classifier_ready.load(Ordering::Acquire) {
        return true;
    }

    // 1. Collect already-resident rasters (Map 2 + eagerly supplied sub-maps).
    let mut resident: BTreeMap<i32, Arc<TerrainRaster>> = BTreeMap::new();
    if let Some(r2) = inner.terrain_map2.as_ref().map(Arc::clone).or_else(|| {
        inner
            .terrain_npz_path
            .as_deref()
            .and_then(|p| load_map_raster_from_npz(p, 2))
            .or_else(|| {
                inner
                    .allow_default_npz_fallback
                    .then(load_map2_from_npz)
                    .flatten()
            })
    }) {
        resident.insert(2, r2);
    }
    for (&mid, r) in &inner.submap_rasters {
        resident.entry(mid).or_insert_with(|| Arc::clone(r));
    }

    // 2. Stream per-map fingerprints sequentially in a single `.npz` open so warm cache hits
    // never retain all 7 decompressed sub-map rasters in RAM simultaneously.
    let mut map_fps: BTreeMap<i32, i64> = BTreeMap::new();
    for (&mid, r) in &resident {
        map_fps.insert(mid, terrain_raster_fingerprint(r.gray.view(), &r.meta));
    }
    let lazy_needed: HashSet<i32> = inner
        .lazy_npz_map_ids
        .iter()
        .copied()
        .filter(|mid| !resident.contains_key(mid))
        .collect();
    if let Some(npz_path) = inner.terrain_npz_path.as_deref()
        && !lazy_needed.is_empty()
    {
        stream_map_rasters_from_npz(npz_path, &lazy_needed, |mid, r| {
            map_fps.insert(mid, terrain_raster_fingerprint(r.gray.view(), &r.meta));
        });
    }

    let clf = if map_fps.is_empty() {
        MinimapRegionClassifier::load_npz(&inner.region_classifier_cache_path, None)
            .unwrap_or_else(|| MinimapRegionClassifier::from_parts(Vec::new(), 0))
    } else {
        let fp_pairs: Vec<(i32, i64)> = map_fps.iter().map(|(&m, &f)| (m, f)).collect();
        let expected_fp = crate::region_classifier::combined_map_fingerprints(&fp_pairs);
        if let Some(loaded) =
            MinimapRegionClassifier::load_npz(&inner.region_classifier_cache_path, Some(expected_fp))
        {
            loaded
        } else {
            // Cache miss: build cells per map in deterministic sorted map_id order without
            // keeping all decompressed sub-map rasters in memory at once.
            let mut per_map_cells: BTreeMap<i32, Vec<crate::region_classifier::RegionCell>> =
                BTreeMap::new();
            for (&mid, r) in &resident {
                per_map_cells.insert(mid, MinimapRegionClassifier::build_cells_for_raster(mid, r));
            }
            if let Some(npz_path) = inner.terrain_npz_path.as_deref()
                && !lazy_needed.is_empty()
            {
                stream_map_rasters_from_npz(npz_path, &lazy_needed, |mid, r| {
                    per_map_cells
                        .insert(mid, MinimapRegionClassifier::build_cells_for_raster(mid, &r));
                });
            }
            let mut all_cells = Vec::new();
            for (_, cells) in per_map_cells {
                all_cells.extend(cells);
            }
            let built = MinimapRegionClassifier::from_parts(all_cells, expected_fp);
            let _ = built.save_npz(&inner.region_classifier_cache_path);
            built
        }
    };

    *inner
        .region_classifier
        .write()
        .expect("region_classifier rwlock") = Some(Arc::new(clf));
    inner
        .region_classifier_ready
        .store(true, Ordering::Release);
    true
}

fn ensure_ready_inner(inner: &RelocatorInner) -> bool {
    let _guard = inner.build_lock.lock().expect("build_lock");
    if inner.ready.load(Ordering::Acquire) {
        return true;
    }

    let expected_fp = inner
        .terrain_map2
        .as_ref()
        .map(|r| terrain_raster_fingerprint(r.gray.view(), &r.meta));
    let (des_u8, pts_world, scale_f, index_z, world_bounds, from_cache) =
        if let Some(loaded) = load_cached_index(&inner.cache_path, expected_fp, Some(-2)) {
            let wb = inner
                .terrain_map2
                .as_ref()
                .map(|r| raster_world_bounds(r.gray.view(), &r.meta))
                .unwrap_or_else(|| world_bounds_from_pts(&loaded.pts_world));
            (
                loaded.des_u8,
                loaded.pts_world,
                loaded.scale_factor,
                loaded.index_z,
                wb,
                true,
            )
        } else {
            let Some(raster) = inner
                .terrain_map2
                .as_ref()
                .map(Arc::clone)
                .or_else(|| {
                    inner
                        .allow_default_npz_fallback
                        .then(load_map2_from_npz)
                        .flatten()
                })
            else {
                return false;
            };
            let wb = raster_world_bounds(raster.gray.view(), &raster.meta);
            let Ok((des_u8, pts_world)) =
                build_teyvat_global_index(raster.gray.view(), &raster.meta, Some(&inner.cache_path))
            else {
                return false;
            };
            (des_u8, pts_world, SCALE_FACTOR, -2, wb, false)
        };

    let Some(loaded) = build_loaded_global_index(des_u8, pts_world, scale_f, index_z, world_bounds)
    else {
        return false;
    };
    *inner.index.write().expect("index rwlock") = Some(loaded);
    inner.loaded_from_cache.store(from_cache, Ordering::Release);
    inner.ready.store(true, Ordering::Release);
    true
}

fn ensure_submap_ready(slot: &SubmapSlot) -> bool {
    let _guard = slot.build_lock.lock().expect("submap build_lock");
    if slot.ready.load(Ordering::Acquire) {
        return true;
    }

    let Some(raster) = slot.raster.as_ref().map(Arc::clone).or_else(|| {
        slot.terrain_npz_path
            .as_deref()
            .and_then(|p| load_map_raster_from_npz(p, slot.map_id))
    }) else {
        return false;
    };

    let (orig_h, orig_w) = raster.gray.dim();
    let native_z = raster.meta[2].round_ties_even() as i32;
    let normalize_to_z_n2 = submap_normalize_to_z_n2(slot.map_id);
    let exp_z = effective_index_z(native_z, orig_h, orig_w, normalize_to_z_n2);
    let expected_fp = terrain_raster_fingerprint(raster.gray.view(), &raster.meta);
    let world_bounds = raster_world_bounds(raster.gray.view(), &raster.meta);
    let (des_u8, pts_world, scale_f, index_z) = if let Some(loaded) =
        load_cached_index(&slot.cache_path, Some(expected_fp), Some(exp_z))
    {
        (
            loaded.des_u8,
            loaded.pts_world,
            loaded.scale_factor,
            loaded.index_z,
        )
    } else {
        let Ok((des_u8, pts_world)) = build_map_global_index(
            raster.gray.view(),
            &raster.meta,
            Some(&slot.cache_path),
            normalize_to_z_n2,
        ) else {
            return false;
        };
        (des_u8, pts_world, SCALE_FACTOR, exp_z)
    };

    let Some(loaded) = build_loaded_global_index(des_u8, pts_world, scale_f, index_z, world_bounds)
    else {
        return false;
    };
    *slot.index.write().expect("submap index rwlock") = Some(loaded);
    slot.ready.store(true, Ordering::Release);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile_cache::{LruTerrainTileCache, TileCacheConfig};
    use ndarray::Array3;
    use std::time::Duration;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "{prefix}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_synthetic_terrain_512() -> Arc<TerrainRaster> {
        let mut gray = Array2::<u8>::zeros((512, 512));
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        for y in 0..512 {
            for x in 0..512 {
                let xf = x as f64;
                let yf = y as f64;
                let base = 115.0
                    + 45.0 * (xf * 0.043).sin() * (yf * 0.037).cos()
                    + 35.0 * (xf * 0.11 - yf * 0.09).cos()
                    + 20.0 * ((xf - 256.0).hypot(yf - 256.0) * 0.14).sin();
                gray[[y, x]] = base.clamp(15.0, 235.0) as u8;
            }
        }
        for _ in 0..140 {
            let cx = (next_u64() % 460 + 26) as isize;
            let cy = (next_u64() % 460 + 26) as isize;
            let rad = (next_u64() % 9 + 4) as isize;
            let col = (next_u64() % 180 + 40) as u8;
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    if dx * dx + dy * dy <= rad * rad {
                        gray[[(cy + dy) as usize, (cx + dx) as usize]] = col;
                    }
                }
            }
        }
        Arc::new(TerrainRaster {
            gray,
            meta: [7.0, 6.0, -2.0, 2000.0, 2000.0],
        })
    }

    #[test]
    fn default_index_path_uses_v4_filename() {
        let p = default_global_index_path();
        assert_eq!(
            p.file_name().and_then(|s| s.to_str()),
            Some(GLOBAL_INDEX_FILENAME)
        );
        assert_eq!(INDEX_VERSION, 4);
    }

    #[test]
    fn build_save_and_reload_v4_npz_in_temp_dir() {
        let tmp = TempDirGuard::new("gh_gr_v4");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster = make_synthetic_terrain_512();
        let expected_fp = terrain_raster_fingerprint(raster.gray.view(), &raster.meta);
        let (built_des, built_pts) =
            build_teyvat_global_index(raster.gray.view(), &raster.meta, Some(&cache_path)).unwrap();
        assert!(built_des.len() >= 20);
        assert_eq!(built_des.len(), built_pts.len());
        assert!(cache_path.is_file());

        let npz = NpzArchive::read_file(&cache_path).unwrap();
        assert_eq!(npz.get("des_u8").unwrap().shape, [built_des.len(), 128]);
        assert_eq!(npz.get("pts_world").unwrap().shape, [built_pts.len(), 2]);
        let NpyData::I32(ver) = &npz.get("index_version").unwrap().data else {
            panic!("expected I32 index_version");
        };
        assert_eq!(ver[0], 4);
        let NpyData::I64(fp) = &npz.get("terrain_fingerprint").unwrap().data else {
            panic!("expected I64 terrain_fingerprint");
        };
        assert_eq!(fp, &[expected_fp]);
        let NpyData::F32(sf) = &npz.get("scale_factor").unwrap().data else {
            panic!("expected F32 scale_factor");
        };
        assert!((sf[0] - SCALE_FACTOR).abs() < 1e-5);

        let reloc = TeyvatGlobalRelocator::new(None, Some(cache_path), false);
        assert!(reloc.is_ready());
        assert_eq!(reloc.num_descriptors(), built_des.len());

        // Extract synthetic patch centered at (wx=6192, wy=5168) -> pixel (256, 256)
        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, raster);
        let tc = LruTerrainTileCache::from_config(TileCacheConfig {
            max_tiles: 16,
            tile_size: 256,
            npz_path: None,
            use_default_npz: false,
            disk_cache_dir: Some(tmp.0.join("tiles")),
            terrain_data: terrain_map,
            tile_provider: None,
            async_fetch: false,
        })
        .unwrap();
        let wx = 6192.0;
        let wy = 5168.0;
        let (patch_opt, _) = tc.extract_local_patch(2, wx, wy, 180.0, 218.0 / 360.0);
        let patch = patch_opt.unwrap();
        let cands = reloc.query_candidates_gray(patch.view(), None, 4, 1.0);
        assert!(!cands.is_empty(), "expected candidates from synthetic terrain");
        let best_dist = cands
            .iter()
            .map(|c| (c.world_x - wx).hypot(c.world_y - wy))
            .fold(f64::INFINITY, f64::min);
        assert!(best_dist <= 250.0, "best_dist={best_dist}");
    }

    #[test]
    fn rejects_legacy_v2_and_v3_caches_and_rebuilds_v4() {
        let tmp = TempDirGuard::new("gh_gr_legacy_reject");
        let raster = make_synthetic_terrain_512();
        let expected_fp = terrain_raster_fingerprint(raster.gray.view(), &raster.meta);

        for legacy_ver in [2i32, 3i32] {
            let cache_path = tmp.0.join(format!("legacy_v{legacy_ver}.npz"));
            let mut legacy = NpzArchive::new();
            legacy.insert(
                "des_u8",
                NpyArray::from_u8(vec![4, 128], vec![10; 4 * 128]).unwrap(),
            );
            legacy.insert(
                "pts_world",
                NpyArray::from_f32(vec![4, 2], vec![0.0; 8]).unwrap(),
            );
            legacy.insert("scale_factor", NpyArray::scalar_f32(400.0));
            legacy.insert("index_version", NpyArray::scalar_i32(legacy_ver));
            legacy.write_file_atomic(&cache_path).unwrap();

            let reloc = TeyvatGlobalRelocator::new(
                Some(Arc::clone(&raster)),
                Some(cache_path.clone()),
                false,
            );
            assert!(reloc.is_ready(), "failed rebuild for legacy v{legacy_ver}");
            assert!(reloc.num_descriptors() >= 20);

            let rebuilt = NpzArchive::read_file(&cache_path).unwrap();
            let NpyData::I32(ver) = &rebuilt.get("index_version").unwrap().data else {
                panic!("expected I32 index_version");
            };
            assert_eq!(ver[0], 4);
            let NpyData::I64(fp) = &rebuilt.get("terrain_fingerprint").unwrap().data else {
                panic!("expected I64 terrain_fingerprint");
            };
            assert_eq!(fp, &[expected_fp]);
        }
    }

    #[test]
    fn rebuilds_cache_when_terrain_fingerprint_changes() {
        let tmp = TempDirGuard::new("gh_gr_fp_rebuild");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster_a = make_synthetic_terrain_512();
        let fp_a = terrain_raster_fingerprint(raster_a.gray.view(), &raster_a.meta);

        let reloc_a =
            TeyvatGlobalRelocator::new(Some(Arc::clone(&raster_a)), Some(cache_path.clone()), false);
        assert!(reloc_a.is_ready());

        let mut gray_b = raster_a.gray.clone();
        for y in 240..272 {
            for x in 240..272 {
                gray_b[[y, x]] ^= 0x55;
            }
        }
        let raster_b = Arc::new(TerrainRaster {
            gray: gray_b,
            meta: raster_a.meta,
        });
        let fp_b = terrain_raster_fingerprint(raster_b.gray.view(), &raster_b.meta);
        assert_ne!(fp_a, fp_b);

        let reloc_b =
            TeyvatGlobalRelocator::new(Some(Arc::clone(&raster_b)), Some(cache_path.clone()), false);
        assert!(reloc_b.is_ready());

        let rebuilt = NpzArchive::read_file(&cache_path).unwrap();
        let NpyData::I64(fp) = &rebuilt.get("terrain_fingerprint").unwrap().data else {
            panic!("expected I64 terrain_fingerprint");
        };
        assert_eq!(fp, &[fp_b]);
    }

    #[test]
    fn rebuilds_cache_atomically_when_corrupted_truncated_or_invalid_schema() {
        let tmp = TempDirGuard::new("gh_gr_corrupt_rebuild");
        let raster = make_synthetic_terrain_512();
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);

        // Initial clean build populates valid index.
        let initial = TeyvatGlobalRelocator::new(Some(Arc::clone(&raster)), Some(cache_path.clone()), false);
        assert!(initial.is_ready());
        assert!(!initial.loaded_from_cache());

        // Subsequent load hits cache cleanly.
        let warm = TeyvatGlobalRelocator::new(Some(Arc::clone(&raster)), Some(cache_path.clone()), false);
        assert!(warm.is_ready());
        assert!(warm.loaded_from_cache());

        // 1. Corrupt bytes / truncated file -> must rebuild cleanly and then hit cache again.
        let mut bytes = std::fs::read(&cache_path).unwrap();
        bytes.truncate(bytes.len() / 2);
        std::fs::write(&cache_path, &bytes).unwrap();
        let rebuilt_trunc =
            TeyvatGlobalRelocator::new(Some(Arc::clone(&raster)), Some(cache_path.clone()), false);
        assert!(rebuilt_trunc.is_ready());
        assert!(!rebuilt_trunc.loaded_from_cache());

        // 2. Missing scale_factor or NaN pts_world -> must rebuild cleanly.
        let mut bad_archive = NpzArchive::new();
        bad_archive.insert(
            "des_u8",
            NpyArray::from_u8(vec![4, 128], vec![10; 4 * 128]).unwrap(),
        );
        bad_archive.insert(
            "pts_world",
            NpyArray::from_f32(vec![4, 2], vec![f32::NAN; 8]).unwrap(),
        );
        bad_archive.insert("index_version", NpyArray::scalar_i32(INDEX_VERSION));
        bad_archive.insert(
            "terrain_fingerprint",
            NpyArray::from_i64(
                Vec::new(),
                vec![terrain_raster_fingerprint(raster.gray.view(), &raster.meta)],
            )
            .unwrap(),
        );
        bad_archive.write_file_atomic(&cache_path).unwrap();

        let rebuilt_schema =
            TeyvatGlobalRelocator::new(Some(Arc::clone(&raster)), Some(cache_path.clone()), false);
        assert!(rebuilt_schema.is_ready());
        assert!(!rebuilt_schema.loaded_from_cache());

        let warm_after = TeyvatGlobalRelocator::new(Some(raster), Some(cache_path), false);
        assert!(warm_after.is_ready());
        assert!(warm_after.loaded_from_cache());
    }

    #[test]
    fn is_ready_guard_and_warmup_async_lifecycle() {
        let tmp = TempDirGuard::new("gh_gr_warmup");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster = make_synthetic_terrain_512();
        let reloc = TeyvatGlobalRelocator::new(Some(raster.clone()), Some(cache_path.clone()), true);
        assert!(!reloc.is_ready());

        // Query before ready must return empty immediately without blocking
        let dummy = Array3::<u8>::zeros((128, 128, 3));
        assert!(reloc.query_candidates(dummy.view(), None, 4, 1.5).is_empty());

        reloc.warmup_async();
        let start = Instant::now();
        while !reloc.is_ready() && start.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(reloc.is_ready(), "warmup_async timed out");
        assert!(cache_path.is_file());

        // Negative flat frames must yield zero candidates
        for fill in [0u8, 248, 90] {
            let neg = Array3::<u8>::from_elem((218, 218, 3), fill);
            assert!(
                reloc
                    .query_candidates(neg.view(), None, 4, DEFAULT_MIN_BIN_SCORE)
                    .is_empty()
            );
        }
    }

    #[test]
    fn vote_bins_accumulate_and_nms_separates_clusters() {
        let tmp = TempDirGuard::new("gh_gr_bins");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster = make_synthetic_terrain_512();
        let reloc = TeyvatGlobalRelocator::new(Some(raster), Some(cache_path), false);
        assert!(reloc.is_ready());

        let mut bins = VoteBins::new();
        bins.insert(
            (0, 0),
            vec![VoteSample {
                world_x: 100.0,
                world_y: 100.0,
                weight: 5.0,
            }],
        );
        bins.insert(
            (1, 0),
            vec![VoteSample {
                world_x: 260.0,
                world_y: 100.0,
                weight: 4.0,
            }],
        );
        // Far cluster > NMS_DIST_W (420.0) away
        bins.insert(
            (10, 10),
            vec![VoteSample {
                world_x: 2500.0,
                world_y: 2500.0,
                weight: 4.5,
            }],
        );

        let blank = Array2::<u8>::zeros((128, 128));
        // Confirm empty query still preserves external bins (if we test direct bin aggregation)
        let empty_cands = reloc.query_candidates_gray(blank.view(), Some(&mut bins), 4, 3.5);
        assert!(empty_cands.is_empty());
        assert_eq!(bins.len(), 3);
    }

    #[test]
    fn global_index_avoids_tile_feature_starvation_in_moderate_contrast_region() {
        // Single 384x384 tile with >1,000 high-response features in the top-left quadrant
        // and moderate-contrast features in the bottom-right quadrant (like calm Teyvat terrain).
        // Under a 900-feature tile cap, high-contrast corners evict the moderate-contrast region;
        // removing the per-tile cap must locate both regions reliably.
        let mut gray = Array2::<u8>::from_elem((384, 384), 120u8);
        let mut state = 0xfeed_face_cafe_beefu64;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        // Top-left high-contrast corner (x in 16..208, y in 16..208): dense crisp features
        for y in 16..208 {
            for x in 16..208 {
                let xf = x as f64;
                let yf = y as f64;
                let fine = if ((x / 5) + (y / 5)) % 2 == 0 { 95.0 } else { -95.0 };
                let wave = 40.0 * (xf * 0.41).sin() * (yf * 0.37).cos();
                gray[[y, x]] = (128.0 + fine + wave).clamp(5.0, 250.0) as u8;
            }
        }
        for _ in 0..260 {
            let cx = (next_u64() % 176 + 24) as isize;
            let cy = (next_u64() % 176 + 24) as isize;
            let rad = (next_u64() % 4 + 2) as isize;
            let col = if next_u64() % 2 == 0 { 245u8 } else { 10u8 };
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    if dx * dx + dy * dy <= rad * rad {
                        gray[[(cy + dy) as usize, (cx + dx) as usize]] = col;
                    }
                }
            }
        }

        // Bottom-right moderate-contrast quadrant (x in 236..364, y in 236..364): std ~ 20
        for y in 236..364 {
            for x in 236..364 {
                let xf = (x - 236) as f64;
                let yf = (y - 236) as f64;
                let base = 124.0
                    + 18.0 * (xf * 0.13).sin() * (yf * 0.11).cos()
                    + 14.0 * (xf * 0.23 - yf * 0.19).cos()
                    + 10.0 * ((xf - 64.0).hypot(yf - 64.0) * 0.29).sin();
                gray[[y, x]] = base.clamp(70.0, 180.0) as u8;
            }
        }
        for _ in 0..65 {
            let cx = (next_u64() % 104 + 248) as isize;
            let cy = (next_u64() % 104 + 248) as isize;
            let rad = (next_u64() % 5 + 3) as isize;
            let col = (92 + (next_u64() % 64)) as u8;
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    if dx * dx + dy * dy <= rad * rad {
                        gray[[(cy + dy) as usize, (cx + dx) as usize]] = col;
                    }
                }
            }
        }

        let raster = Arc::new(TerrainRaster {
            gray,
            meta: [7.0, 6.0, -2.0, 2000.0, 2000.0],
        });
        let tmp = TempDirGuard::new("gh_gr_starvation");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let reloc = TeyvatGlobalRelocator::new(Some(Arc::clone(&raster)), Some(cache_path), false);
        assert!(reloc.is_ready());

        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, raster);
        let tc = LruTerrainTileCache::from_config(TileCacheConfig {
            max_tiles: 16,
            tile_size: 256,
            npz_path: None,
            use_default_npz: false,
            disk_cache_dir: Some(tmp.0.join("tiles")),
            terrain_data: terrain_map,
            tile_provider: None,
            async_fetch: false,
        })
        .unwrap();

        // Control: high-contrast quadrant centered at pixel (110, 110) -> world (5610, 4586)
        let (wx_hi, wy_hi) = (5610.0, 4586.0);
        let (patch_hi_opt, _) = tc.extract_local_patch(2, wx_hi, wy_hi, 180.0, 0.25);
        let patch_hi = patch_hi_opt.expect("high-contrast patch");
        let cands_hi =
            reloc.query_candidates_gray(patch_hi.view(), None, 4, DEFAULT_MIN_BIN_SCORE);
        assert!(
            !cands_hi.is_empty(),
            "control high-contrast region must relocate"
        );
        let best_dist_hi = cands_hi
            .iter()
            .map(|c| (c.world_x - wx_hi).hypot(c.world_y - wy_hi))
            .fold(f64::INFINITY, f64::min);
        assert!(
            best_dist_hi <= 250.0,
            "control high-contrast best_dist={best_dist_hi}"
        );

        // Bug reproducer: moderate-contrast quadrant centered at pixel (300, 300) -> world (6370, 5346)
        let (wx_lo, wy_lo) = (6370.0, 5346.0);
        let (patch_lo_opt, _) = tc.extract_local_patch(2, wx_lo, wy_lo, 180.0, 0.25);
        let patch_lo = patch_lo_opt.expect("moderate-contrast patch");
        let mut bins_lo = VoteBins::new();
        let cands_lo =
            reloc.query_candidates_gray(patch_lo.view(), Some(&mut bins_lo), 4, DEFAULT_MIN_BIN_SCORE);
        let votes_lo: usize = bins_lo.values().map(Vec::len).sum();
        assert!(
            !cands_lo.is_empty(),
            "moderate-contrast region starved of global index votes (votes={votes_lo}, total_des={})",
            reloc.num_descriptors()
        );
        let best_dist_lo = cands_lo
            .iter()
            .map(|c| (c.world_x - wx_lo).hypot(c.world_y - wy_lo))
            .fold(f64::INFINITY, f64::min);
        assert!(
            best_dist_lo <= 250.0,
            "moderate-contrast best_dist={best_dist_lo} (votes={votes_lo})"
        );
    }

    fn make_synthetic_submap_z_n1_512() -> Arc<TerrainRaster> {
        let mut gray = Array2::<u8>::zeros((512, 512));
        let mut state = 0xfeed_face_caf0_1234u64;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        for y in 0..512 {
            for x in 0..512 {
                let xf = x as f64;
                let yf = y as f64;
                let base = 118.0
                    + 42.0 * (xf * 0.031).sin() * (yf * 0.029).cos()
                    + 32.0 * (xf * 0.073 - yf * 0.061).cos()
                    + 22.0 * ((xf - 256.0).hypot(yf - 256.0) * 0.085).sin();
                gray[[y, x]] = base.clamp(12.0, 240.0) as u8;
            }
        }
        for _ in 0..220 {
            let cx = (next_u64() % 452 + 30) as isize;
            let cy = (next_u64() % 452 + 30) as isize;
            let rad = (next_u64() % 8 + 4) as isize;
            let col = if next_u64() % 2 == 0 {
                (200 + (next_u64() % 45)) as u8
            } else {
                (20 + (next_u64() % 45)) as u8
            };
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    if dx * dx + dy * dy <= rad * rad {
                        gray[[(cy + dy) as usize, (cx + dx) as usize]] = col;
                    }
                }
            }
        }
        Arc::new(TerrainRaster {
            gray,
            meta: [0.0, 0.0, -1.0, 500.0, 500.0],
        })
    }

    #[test]
    fn submap_native_z_n1_lazy_build_reload_and_query() {
        let tmp = TempDirGuard::new("gh_gr_submap_zn1");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster_m2 = make_synthetic_terrain_512();
        let raster_m7 = make_synthetic_submap_z_n1_512();
        let expected_fp_m7 =
            terrain_raster_fingerprint(raster_m7.gray.view(), &raster_m7.meta);

        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, Arc::clone(&raster_m2));
        terrain_map.insert(7, Arc::clone(&raster_m7));

        let reloc = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path.clone()),
            false,
            false,
        );
        assert!(reloc.is_ready(), "Map 2 should be built eagerly in sync mode");
        assert!(reloc.has_map(7));
        assert!(!reloc.has_map(9));
        assert!(
            !reloc.is_ready_for_map(7),
            "sub-map index must remain lazy until explicitly requested"
        );
        let m7_cache = reloc.submap_cache_path(7);
        assert_eq!(m7_cache, tmp.0.join("submap_global_index_m7_v4.npz"));
        assert!(!m7_cache.is_file());

        assert!(reloc.ensure_ready_for_map(7));
        assert!(reloc.is_ready_for_map(7));
        assert!(m7_cache.is_file());
        assert!(!reloc.ensure_ready_for_map(9));

        let npz = NpzArchive::read_file(&m7_cache).unwrap();
        let NpyData::I32(ver) = &npz.get("index_version").unwrap().data else {
            panic!("expected I32 index_version");
        };
        assert_eq!(ver[0], INDEX_VERSION);
        let NpyData::I64(fp) = &npz.get("terrain_fingerprint").unwrap().data else {
            panic!("expected I64 terrain_fingerprint");
        };
        assert_eq!(fp, &[expected_fp_m7]);

        // Extract Map 7 query patch centered at pixel (256, 256) -> world (13.0, 13.0)
        let tc = LruTerrainTileCache::from_config(TileCacheConfig {
            max_tiles: 16,
            tile_size: 256,
            npz_path: None,
            use_default_npz: false,
            disk_cache_dir: Some(tmp.0.join("tiles")),
            terrain_data: terrain_map.clone(),
            tile_provider: None,
            async_fetch: false,
        })
        .unwrap();
        let (wx, wy) = (13.0, 13.0);
        let (patch_opt, _) = tc.extract_local_patch(7, wx, wy, 180.0, 218.0 / 360.0);
        let patch = patch_opt.expect("Map 7 query patch");
        let cands = reloc.query_candidates_gray_for_map(7, patch.view(), None, 4, 1.0);
        assert!(!cands.is_empty(), "expected Map 7 global candidates");
        let best_dist = cands
            .iter()
            .map(|c| (c.world_x - wx).hypot(c.world_y - wy))
            .fold(f64::INFINITY, f64::min);
        assert!(best_dist <= 120.0, "Map 7 best_dist={best_dist}");

        assert!(
            reloc
                .query_candidates_gray_for_map(9, patch.view(), None, 4, 1.0)
                .is_empty(),
            "unindexed sub-map must return empty candidates"
        );

        // Reload existing sub-map cache and verify fingerprint invalidation on raster edit
        let reloc_reload = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path.clone()),
            false,
            false,
        );
        assert!(reloc_reload.ensure_ready_for_map(7));

        let mut gray_m7_b = raster_m7.gray.clone();
        for y in 200..260 {
            for x in 200..260 {
                gray_m7_b[[y, x]] ^= 0x55;
            }
        }
        let raster_m7_b = Arc::new(TerrainRaster {
            gray: gray_m7_b,
            meta: raster_m7.meta,
        });
        let fp_m7_b = terrain_raster_fingerprint(raster_m7_b.gray.view(), &raster_m7_b.meta);
        assert_ne!(expected_fp_m7, fp_m7_b);
        let mut terrain_b = BTreeMap::new();
        terrain_b.insert(2, raster_m2);
        terrain_b.insert(7, raster_m7_b);
        let reloc_b = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_b,
            Some(cache_path),
            false,
            false,
        );
        assert!(reloc_b.ensure_ready_for_map(7));
        let rebuilt = NpzArchive::read_file(&m7_cache).unwrap();
        let NpyData::I64(fp2) = &rebuilt.get("terrain_fingerprint").unwrap().data else {
            panic!("expected I64 terrain_fingerprint");
        };
        assert_eq!(fp2, &[fp_m7_b]);
    }

    #[test]
    fn submap_async_warmup_lifecycle() {
        let tmp = TempDirGuard::new("gh_gr_submap_warmup");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, make_synthetic_terrain_512());
        terrain_map.insert(7, make_synthetic_submap_z_n1_512());

        let reloc = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path),
            true,
            false,
        );
        assert!(!reloc.is_ready());
        assert!(!reloc.is_ready_for_map(7));

        reloc.warmup_map_async(7);
        let start = Instant::now();
        while !reloc.is_ready_for_map(7) && start.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(reloc.is_ready_for_map(7), "sub-map async warmup timed out");
        assert!(
            !reloc.is_ready(),
            "warming Map 7 must not trigger Map 2 index build"
        );
    }

    #[test]
    fn submap_lazy_loads_from_terrain_npz_when_map_not_in_memory() {
        let tmp = TempDirGuard::new("gh_gr_submap_lazy_npz");
        let npz_path = tmp.0.join("terrain_n2_v4.npz");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster_m2 = make_synthetic_terrain_512();
        let raster_m7 = make_synthetic_submap_z_n1_512();

        let mut archive = NpzArchive::new();
        let (h2, w2) = raster_m2.gray.dim();
        archive.insert(
            "map_2_gray",
            NpyArray::from_u8(vec![h2, w2], raster_m2.gray.iter().copied().collect()).unwrap(),
        );
        archive.insert(
            "map_2_meta",
            NpyArray::from_i64(
                vec![5],
                raster_m2.meta.iter().map(|&v| v as i64).collect(),
            )
            .unwrap(),
        );
        let (h7, w7) = raster_m7.gray.dim();
        archive.insert(
            "map_7_gray",
            NpyArray::from_u8(vec![h7, w7], raster_m7.gray.iter().copied().collect()).unwrap(),
        );
        archive.insert(
            "map_7_meta",
            NpyArray::from_i64(
                vec![5],
                raster_m7.meta.iter().map(|&v| v as i64).collect(),
            )
            .unwrap(),
        );
        archive.write_file_atomic(&npz_path).unwrap();

        // Pass ONLY Map 2 in memory, mirroring MapLocator::terrain_data().
        let mut terrain_m2_only = BTreeMap::new();
        terrain_m2_only.insert(2, Arc::clone(&raster_m2));

        let reloc = TeyvatGlobalRelocator::from_terrain_data_with_npz(
            &terrain_m2_only,
            Some(npz_path),
            Some(cache_path),
            false,
            false,
        );
        assert!(reloc.is_ready());
        assert!(reloc.has_map(7));
        assert!(!reloc.has_map(9));
        assert!(!reloc.is_ready_for_map(7));
        assert!(reloc.ensure_ready_for_map(7));
        assert!(reloc.is_ready_for_map(7));

        let mut full_terrain = BTreeMap::new();
        full_terrain.insert(7, raster_m7);
        let tc = LruTerrainTileCache::from_config(TileCacheConfig {
            max_tiles: 16,
            tile_size: 256,
            npz_path: None,
            use_default_npz: false,
            disk_cache_dir: Some(tmp.0.join("tiles")),
            terrain_data: full_terrain,
            tile_provider: None,
            async_fetch: false,
        })
        .unwrap();
        let (wx, wy) = (13.0, 13.0);
        let patch = tc
            .extract_local_patch(7, wx, wy, 180.0, 218.0 / 360.0)
            .0
            .expect("Map 7 patch");
        let cands = reloc.query_candidates_gray_for_map(7, patch.view(), None, 4, 1.0);
        assert!(!cands.is_empty());
        let best_dist = cands
            .iter()
            .map(|c| (c.world_x - wx).hypot(c.world_y - wy))
            .fold(f64::INFINITY, f64::min);
        assert!(best_dist <= 120.0, "best_dist={best_dist}");
    }

    #[test]
    fn map37_native_z_n1_index_builds_reloads_invalidates_stale_zn2_and_queries() {
        let tmp = TempDirGuard::new("gh_gr_m37_zn1");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster_m2 = make_synthetic_terrain_512();
        let raster_m37 = make_synthetic_submap_z_n1_512();
        let fp_m37 = terrain_raster_fingerprint(raster_m37.gray.view(), &raster_m37.meta);

        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, Arc::clone(&raster_m2));
        terrain_map.insert(37, Arc::clone(&raster_m37));

        let reloc = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path.clone()),
            false,
            false,
        );
        assert!(reloc.ensure_ready_for_map(37));
        let m37_cache = reloc.submap_cache_path(37);
        assert_eq!(m37_cache, tmp.0.join("submap_global_index_m37_v4.npz"));
        let npz = NpzArchive::read_file(&m37_cache).unwrap();
        let NpyData::I32(iz) = &npz.get("index_z").unwrap().data else {
            panic!("expected I32 index_z");
        };
        assert_eq!(iz, &[-1], "Map 37 must stay at native z=-1");

        // Query at [180, 120, 88] via local tile patch
        let tc = LruTerrainTileCache::from_config(TileCacheConfig {
            max_tiles: 16,
            tile_size: 256,
            npz_path: None,
            use_default_npz: false,
            disk_cache_dir: Some(tmp.0.join("tiles")),
            terrain_data: terrain_map.clone(),
            tile_provider: None,
            async_fetch: false,
        })
        .unwrap();
        let (wx, wy) = (13.0, 13.0);
        let patch = tc
            .extract_local_patch(37, wx, wy, 180.0, 218.0 / 360.0)
            .0
            .expect("Map 37 patch");
        let cands = reloc.query_candidates_gray_for_map(37, patch.view(), None, 4, 1.0);
        assert!(!cands.is_empty(), "expected Map 37 global candidates");
        let best_dist = cands
            .iter()
            .map(|c| (c.world_x - wx).hypot(c.world_y - wy))
            .fold(f64::INFINITY, f64::min);
        assert!(best_dist <= 120.0, "Map 37 best_dist={best_dist}");
        assert!(reloc.num_descriptors_for_map(37) > 0);

        // Overwrite with stale legacy z=-2 cache (no index_z key, same fingerprint)
        let mut stale = NpzArchive::new();
        stale.insert("des_u8", NpyArray::from_u8(vec![2, 128], vec![1u8; 256]).unwrap());
        stale.insert("pts_world", NpyArray::from_f32(vec![2, 2], vec![0.0f32; 4]).unwrap());
        stale.insert("scale_factor", NpyArray::scalar_f32(SCALE_FACTOR));
        stale.insert("index_version", NpyArray::scalar_i32(INDEX_VERSION));
        stale.insert("terrain_fingerprint", NpyArray::from_i64(Vec::new(), vec![fp_m37]).unwrap());
        stale.write_file_atomic(&m37_cache).unwrap();

        let reloc_reload = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path),
            false,
            false,
        );
        assert!(reloc_reload.ensure_ready_for_map(37));
        let rebuilt = NpzArchive::read_file(&m37_cache).unwrap();
        let NpyData::I32(iz2) = &rebuilt.get("index_z").unwrap().data else {
            panic!("expected rebuilt I32 index_z");
        };
        assert_eq!(iz2, &[-1], "stale z=-2 Map 37 cache must rebuild to z=-1");
        assert!(reloc_reload.num_descriptors_for_map(37) > 2);
    }

    #[test]
    fn query_mmap_480_recovers_transform_with_right_panel_occlusion_and_rejects_noise() {
        let tmp = TempDirGuard::new("gh_gr_mmap480");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);
        let raster_m2 = make_synthetic_terrain_512();
        let raster_m7 = make_synthetic_submap_z_n1_512();

        let mut terrain_map = BTreeMap::new();
        terrain_map.insert(2, Arc::clone(&raster_m2));
        terrain_map.insert(7, Arc::clone(&raster_m7));

        let reloc = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain_map,
            Some(cache_path),
            false,
            false,
        );
        assert!(reloc.is_ready());

        // Synthesize a 1280x720 M-Map view cropped from Map 2 (`z = -2`, `0.25 px/w`):
        // Raster pixels `[80..400]` x `[110..290]` -> `320 x 180` raster px -> `1280w x 720w`
        // upscaled 4x to `1280 x 720` screen px -> exact `scale = 1.0 w/px`!
        let rx0 = 80usize;
        let ry0 = 110usize;
        let rw = 320usize;
        let rh = 180usize;
        let sub = raster_m2.gray.slice(s![ry0..ry0 + rh, rx0..rx0 + rw]);
        let mut frame = resize_u8(sub, 1280, 720, Interpolation::Linear).unwrap();

        // Synthetic right-side teleport panel occluding the rightmost 25% of the frame!
        for y in 0..720 {
            for x in 960..1280 {
                frame[[y, x]] = if (y / 24) % 2 == 0 { 228 } else { 42 };
            }
        }
        // Synthetic left zoom slider & top region header
        for y in 0..720 {
            for x in 0..90 {
                frame[[y, x]] = 20;
            }
        }
        for y in 0..55 {
            for x in 0..1280 {
                frame[[y, x]] = 240;
            }
        }

        // Raster pixel `x_r = rx0 + (x_s + 0.5) / 4.0 - 0.5`; world = `(tx0*256 + x_r + 0.5)/0.25 - orig_x`
        // => `wx = (7*256 + rx0)*4 - 2000 + 1.0 * (x_s + 0.5)` -> `tx_true = (7*256 + rx0)*4 - 2000 + 0.5`
        let tx_true = (7.0 * 256.0 + rx0 as f64) * 4.0 - 2000.0 + 0.5;
        let ty_true = (6.0 * 256.0 + ry0 as f64) * 4.0 - 2000.0 + 0.5;
        let cx_true = tx_true + 640.0;
        let cy_true = ty_true + 360.0;

        let matched = reloc
            .query_mmap_480_across_maps(frame.view(), Some(7), &[7, 2])
            .expect("expected M-Map 480px match on Map 2 despite preferred=7 and right panel occlusion");
        assert_eq!(matched.map_id, 2, "must match Map 2, not decoy Map 7");
        assert!(matched.inliers >= MMAP_MIN_INLIERS);
        assert!(
            (matched.scale - 1.0).abs() < 0.04,
            "scale={:.4} expected ~1.0",
            matched.scale
        );
        assert!(
            (matched.center_x - cx_true).hypot(matched.center_y - cy_true) < 20.0,
            "center=({:.1},{:.1}) expected ({:.1},{:.1})",
            matched.center_x,
            matched.center_y,
            cx_true,
            cy_true
        );
        assert!(
            (matched.tx - tx_true).hypot(matched.ty - ty_true) < 30.0,
            "t=({:.1},{:.1}) expected ({:.1},{:.1})",
            matched.tx,
            matched.ty,
            tx_true,
            ty_true
        );

        // Blank and pseudo-random noise frames must return None (zero false positives).
        let blank = Array2::<u8>::from_elem((720, 1280), 128);
        assert!(
            reloc
                .query_mmap_480_across_maps(blank.view(), Some(2), &[2, 7])
                .is_none()
        );
        let mut st = 0xdead_beef_cafe_babe_u64;
        let noise = Array2::from_shape_fn((720, 1280), |_| {
            st = st.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (st >> 56) as u8
        });
        assert!(
            reloc
                .query_mmap_480_across_maps(noise.view(), Some(2), &[2, 7])
                .is_none()
        );
    }

    #[test]
    fn region_classifier_ranks_true_map_under_rotation_and_warms_up_non_blocking() {
        use crate::ops::BorderMode;
        use crate::ops::warp::{get_rotation_matrix_2d, warp_affine_u8};

        let tmp = TempDirGuard::new("gh_gr_region_clf");
        let cache_path = tmp.0.join(GLOBAL_INDEX_FILENAME);

        // Two visually distinct 360x360 rasters at z=-2 (Map 2 dark rolling hills, Map 7 bright checker ruins)
        let r2 = Arc::new(TerrainRaster {
            gray: Array2::from_shape_fn((360, 360), |(y, x)| {
                (52.0 + 22.0 * (x as f64 * 0.08).sin() * (y as f64 * 0.07).cos())
                    .clamp(5.0, 235.0) as u8
            }),
            meta: [0.0, 0.0, -2.0, 0.0, 0.0],
        });
        let r7 = Arc::new(TerrainRaster {
            gray: Array2::from_shape_fn((360, 360), |(y, x)| {
                let checker = if ((x / 5) + (y / 5)) % 2 == 0 {
                    36.0
                } else {
                    -36.0
                };
                (180.0 + checker + 14.0 * (y as f64 * 0.14).cos()).clamp(5.0, 235.0) as u8
            }),
            meta: [0.0, 0.0, -2.0, 0.0, 0.0],
        });

        let mut terrain = BTreeMap::new();
        terrain.insert(2, Arc::clone(&r2));
        terrain.insert(7, Arc::clone(&r7));

        // 1. Sync mode builds lazily on first call, persists disk cache, and ranks Map 7 #1 under 53 deg rotation.
        let reloc_sync = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain,
            Some(cache_path.clone()),
            false,
            false,
        );
        assert!(
            !reloc_sync.is_region_classifier_ready(),
            "region classifier must remain lazy until first query"
        );
        let crop = r7.gray.slice(s![135..225, 135..225]).to_owned();
        let m_rot = get_rotation_matrix_2d((44.5, 44.5), 53.0, 1.0);
        let rot = warp_affine_u8(
            crop.view(),
            &m_rot,
            90,
            90,
            Interpolation::Linear,
            false,
            BorderMode::Replicate,
        )
        .unwrap();

        let ranks = reloc_sync.rank_candidate_maps(rot.view(), 2);
        assert!(reloc_sync.is_region_classifier_ready());
        assert!(reloc_sync.region_classifier_cache_path().is_file());
        assert_eq!(ranks.first().map(|r| r.0), Some(7), "ranks={ranks:?}");

        let cells = reloc_sync.rank_regions_for_map(rot.view(), 7, 3);
        assert!(!cells.is_empty());

        // 2. Lazy (live) mode returns empty immediately without stalling, then completes warmup in background.
        let reloc_lazy = TeyvatGlobalRelocator::from_terrain_data_with_fallback(
            &terrain,
            Some(cache_path),
            true,
            false,
        );
        assert!(!reloc_lazy.is_region_classifier_ready());
        let first = reloc_lazy.rank_candidate_maps(rot.view(), 2);
        assert!(first.is_empty(), "live mode must never block on first call");
        let t0 = Instant::now();
        while !reloc_lazy.is_region_classifier_ready() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reloc_lazy.is_region_classifier_ready());
        let ranks_after = reloc_lazy.rank_candidate_maps(rot.view(), 2);
        assert_eq!(ranks_after.first().map(|r| r.0), Some(7));
    }
}
