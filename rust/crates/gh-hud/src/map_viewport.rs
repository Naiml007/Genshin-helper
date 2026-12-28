//! Shared North-Up map viewport renderer primitives used by both `radar_map` (floating 60 Hz
//! overlay) and `world_map` (pure-Rust resizable Desktop World Map window).
//!
//! Zero Win32 window state, zero GPU/VRAM, zero background threads: callers own their bounded
//! `DecodedAssetBank` and pass a closure for missing-tile requests.

use crate::nav_hud::{LOCKED_TARGET_DARK, draw_padlock_glyph};
use crate::radar_map::{RadarPin, RadarRouteLeg};
use gh_core::multimap::{DetailV2Meta, FloorOverlayRecord, MultimapDb};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint, PathBuilder, Pixmap, PixmapPaint,
    Stroke, Transform,
};

pub const MAX_MAP_IMAGE_DIM: u32 = 4096;
pub const MAX_MAP_IMAGE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_MAP_ICON_DIM: u32 = 2048;
pub const MAX_MAP_ICON_ALLOC_BYTES: u64 = 16 * 1024 * 1024;
pub const ICON_MISS_RETRY_AFTER: Duration = Duration::from_secs(5);

/// Camera mapping between HoYoLAB North-Up world space and viewport pixel space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportCamera {
    pub center_wx: f64,
    pub center_wy: f64,
    pub zoom: f64,
    pub width: u32,
    pub height: u32,
    pub dpi_scale: f32,
}

impl ViewportCamera {
    #[inline]
    pub fn new(
        center_wx: f64,
        center_wy: f64,
        zoom: f64,
        width: u32,
        height: u32,
        dpi_scale: f32,
    ) -> Self {
        Self {
            center_wx,
            center_wy,
            zoom,
            width: width.max(1),
            height: height.max(1),
            dpi_scale: dpi_scale.max(0.5),
        }
    }

    #[inline]
    pub fn scale_px_per_world(&self) -> f64 {
        2f64.powf(self.zoom) * f64::from(self.dpi_scale)
    }

    #[inline]
    pub fn world_to_px(&self, wx: f64, wy: f64) -> (f32, f32) {
        world_to_px_scaled(
            wx,
            wy,
            self.center_wx,
            self.center_wy,
            self.scale_px_per_world(),
            self.width as f32 * 0.5,
            self.height as f32 * 0.5,
        )
    }

    #[inline]
    pub fn px_to_world(&self, sx: f32, sy: f32) -> (f64, f64) {
        let scale = self.scale_px_per_world().max(1e-6);
        let cx = self.width as f64 * 0.5;
        let cy = self.height as f64 * 0.5;
        let wx = self.center_wx + (f64::from(sx) - cx) / scale;
        let wy = self.center_wy + (f64::from(sy) - cy) / scale;
        (wx, wy)
    }

    /// Zooms to `new_zoom` while keeping the world coordinate underneath pixel `(sx, sy)` anchored.
    pub fn zoom_around_px(&mut self, sx: f32, sy: f32, new_zoom: f64, min_zoom: f64, max_zoom: f64) {
        let (anchor_wx, anchor_wy) = self.px_to_world(sx, sy);
        self.zoom = new_zoom.clamp(min_zoom, max_zoom);
        let scale = self.scale_px_per_world().max(1e-6);
        let cx = self.width as f64 * 0.5;
        let cy = self.height as f64 * 0.5;
        self.center_wx = anchor_wx - (f64::from(sx) - cx) / scale;
        self.center_wy = anchor_wy - (f64::from(sy) - cy) / scale;
    }

    /// Returns `(min_wx, max_wx, min_wy, max_wy)` visible inside the viewport.
    pub fn world_bounds(&self) -> (f64, f64, f64, f64) {
        let scale = self.scale_px_per_world().max(1e-6);
        let half_w = (self.width as f64 * 0.5) / scale;
        let half_h = (self.height as f64 * 0.5) / scale;
        (
            self.center_wx - half_w,
            self.center_wx + half_w,
            self.center_wy - half_h,
            self.center_wy + half_h,
        )
    }
}

#[inline]
pub(crate) fn world_to_px_scaled(
    wx: f64,
    wy: f64,
    center_wx: f64,
    center_wy: f64,
    scale_px_per_world: f64,
    cx: f32,
    cy: f32,
) -> (f32, f32) {
    let sx = f64::from(cx) + (wx - center_wx) * scale_px_per_world;
    let sy = f64::from(cy) + (wy - center_wy) * scale_px_per_world;
    (sx as f32, sy as f32)
}

/// Clips a 2D line segment `p0 -> p1` against `bounds = [left, top, right, bottom]`
/// using Liang-Barsky, returning the clipped endpoints if any part lies inside.
pub(crate) fn clip_segment_to_rect(
    p0: [f32; 2],
    p1: [f32; 2],
    bounds: [f32; 4],
) -> Option<(f32, f32, f32, f32)> {
    let [x0, y0] = p0;
    let [x1, y1] = p1;
    let [left, top, right, bottom] = bounds;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    for (p, q) in [
        (-dx, x0 - left),
        (dx, right - x0),
        (-dy, y0 - top),
        (dy, bottom - y0),
    ] {
        if p.abs() <= 1e-6 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return None;
                }
                t1 = t1.min(r);
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    Some((x0 + t0 * dx, y0 + t0 * dy, x0 + t1 * dx, y0 + t1 * dy))
}

/// Blends 82% of the section's hue with 18% cool slate-white `[210, 220, 232]` so completed
/// legs stay distinct from active legs while remaining legible against snowy/dark terrain.
#[inline]
pub(crate) fn soften_done_route_color(color: [u8; 4], alpha: u8) -> [u8; 4] {
    let blend = |c: u8, s: u8| -> u8 { ((c as f32 * 0.82) + (s as f32 * 0.18)).round() as u8 };
    [blend(color[0], 210), blend(color[1], 220), blend(color[2], 232), alpha]
}

/// Transforms an underground `FloorOverlayRecord` onto viewport pixel space using precomputed
/// `scale_px_per_world`, returning `(dst_x, dst_y, dst_w, dst_h, reflect_y)`.
pub(crate) fn underground_overlay_screen_box_scaled(
    rec: &FloorOverlayRecord,
    center_wx: f64,
    center_wy: f64,
    scale_px_per_world: f64,
    cx: f32,
    cy: f32,
) -> Option<(f32, f32, f32, f32, bool)> {
    let (min_lng, max_lng, min_lat, max_lat) = rec.overlay.bounds();
    if !(min_lng.is_finite()
        && max_lng.is_finite()
        && min_lat.is_finite()
        && max_lat.is_finite())
        || max_lng <= min_lng
        || max_lat <= min_lat
    {
        return None;
    }
    let (x0, y0) = world_to_px_scaled(min_lng, min_lat, center_wx, center_wy, scale_px_per_world, cx, cy);
    let (x1, y1) = world_to_px_scaled(max_lng, max_lat, center_wx, center_wy, scale_px_per_world, cx, cy);
    let dx = x0.min(x1);
    let dy = y0.min(y1);
    let dw = (x1 - x0).abs();
    let dh = (y1 - y0).abs();
    if dw < 1.0 || dh < 1.0 {
        return None;
    }
    Some((dx, dy, dw, dh, rec.overlay.reflect_y.unwrap_or(false)))
}

pub(crate) fn pixmap_byte_size(pm: &Arc<Pixmap>) -> usize {
    (pm.width() as usize)
        .saturating_mul(pm.height() as usize)
        .saturating_mul(4)
}

pub(crate) struct LruMap<K: Eq + std::hash::Hash + Clone, V> {
    cap: usize,
    max_bytes: usize,
    total_bytes: usize,
    size_of: fn(&V) -> usize,
    pub(crate) entries: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> LruMap<K, V> {
    pub(crate) fn new(cap: usize, max_bytes: usize, size_of: fn(&V) -> usize) -> Self {
        Self {
            cap: cap.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
            size_of,
            entries: HashMap::with_capacity(cap.max(1)),
            order: VecDeque::with_capacity(cap.max(1)),
        }
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<V> {
        let val = self.entries.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        Some(val)
    }

    pub(crate) fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        let item_bytes = (self.size_of)(&value);
        if item_bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub((self.size_of)(&prev));
        }
        if let Some(pos) = self.order.iter().position(|k| k == &key) {
            self.order.remove(pos);
        }
        self.total_bytes = self.total_bytes.saturating_add(item_bytes);
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
        while self.entries.len() > self.cap || self.total_bytes > self.max_bytes {
            if let Some(evicted) = self.order.pop_front() {
                if let Some(prev) = self.entries.remove(&evicted) {
                    self.total_bytes = self.total_bytes.saturating_sub((self.size_of)(&prev));
                }
            } else {
                break;
            }
        }
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

/// Official HoYoLAB Interactive Map marker UI sprite kinds (fetched at runtime from official
/// HoYoLAB/HoYoVerse CDN via `RadarAssetSource::get_marker_ui_asset_or_request`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MarkerUiKind {
    SelectedFrame,
    UndergroundMark,
    UndergroundMarkSelected,
    WaterholeMark,
    WaterholeMarkSelected,
    ZLevelUpper,
    ZLevelMiddle,
    ZLevelLower,
}

impl MarkerUiKind {
    pub(crate) const ALL: &'static [MarkerUiKind] = &[
        Self::SelectedFrame,
        Self::UndergroundMark,
        Self::UndergroundMarkSelected,
        Self::WaterholeMark,
        Self::WaterholeMarkSelected,
        Self::ZLevelUpper,
        Self::ZLevelMiddle,
        Self::ZLevelLower,
    ];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::SelectedFrame => "marker_selected_frame",
            Self::UndergroundMark => "marker_ug_mark",
            Self::UndergroundMarkSelected => "marker_ug_mark_selected",
            Self::WaterholeMark => "marker_wh_mark",
            Self::WaterholeMarkSelected => "marker_wh_mark_selected",
            Self::ZLevelUpper => "marker_z_upper",
            Self::ZLevelMiddle => "marker_z_middle",
            Self::ZLevelLower => "marker_z_lower",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum IconKey {
    Label(i32, i32),
    Url(String),
}

pub(crate) struct DecodedAssetBank {
    pub(crate) tiles: LruMap<(i32, i32, i32, i32), Arc<Pixmap>>,
    pub(crate) icons: LruMap<IconKey, Arc<Pixmap>>,
    pub(crate) ui_sprites: HashMap<MarkerUiKind, Arc<Pixmap>>,
    pub(crate) ug: LruMap<(i32, i32, i32), Arc<Pixmap>>,
    pub(crate) pending_tiles: HashSet<(i32, i32, i32, i32)>,
    pub(crate) pending_icons: HashSet<IconKey>,
    pub(crate) pending_ui: HashSet<MarkerUiKind>,
    pub(crate) pending_ug: HashSet<(i32, i32, i32)>,
    pub(crate) icon_miss_gen: HashMap<IconKey, (u64, Instant)>,
    pub(crate) ui_miss_gen: HashMap<MarkerUiKind, u64>,
}

impl DecodedAssetBank {
    pub(crate) fn with_limits(
        tile_cap: usize,
        tile_max_bytes: usize,
        icon_cap: usize,
        icon_max_bytes: usize,
        ug_cap: usize,
        ug_max_bytes: usize,
    ) -> Self {
        Self {
            tiles: LruMap::new(tile_cap, tile_max_bytes, pixmap_byte_size),
            icons: LruMap::new(icon_cap, icon_max_bytes, pixmap_byte_size),
            ui_sprites: HashMap::with_capacity(MarkerUiKind::ALL.len()),
            ug: LruMap::new(ug_cap, ug_max_bytes, pixmap_byte_size),
            pending_tiles: HashSet::new(),
            pending_icons: HashSet::new(),
            pending_ui: HashSet::new(),
            pending_ug: HashSet::new(),
            icon_miss_gen: HashMap::new(),
            ui_miss_gen: HashMap::new(),
        }
    }

    pub(crate) fn approx_cache_bytes(&self) -> usize {
        let ui_bytes: usize = self.ui_sprites.values().map(pixmap_byte_size).sum();
        self.tiles
            .total_bytes()
            .saturating_add(self.icons.total_bytes())
            .saturating_add(self.ug.total_bytes())
            .saturating_add(ui_bytes)
    }

    pub(crate) fn clear(&mut self) {
        self.tiles.clear();
        self.icons.clear();
        self.ui_sprites.clear();
        self.ug.clear();
        self.pending_tiles.clear();
        self.pending_icons.clear();
        self.pending_ui.clear();
        self.pending_ug.clear();
        self.icon_miss_gen.clear();
        self.ui_miss_gen.clear();
    }

    /// Clears map-scoped decoded tiles, icons, and underground overlays on cross-map switches
    /// while preserving global HoYoLAB marker UI chrome (`ui_sprites`).
    pub(crate) fn clear_map_assets(&mut self) {
        self.tiles.clear();
        self.icons.clear();
        self.ug.clear();
        self.pending_tiles.clear();
        self.pending_icons.clear();
        self.pending_ug.clear();
        self.icon_miss_gen.clear();
    }
}

pub(crate) struct CachedMapMeta {
    pub(crate) map_id: i32,
    pub(crate) db: Arc<MultimapDb>,
    pub(crate) floor_meta: HashMap<i32, (i32, usize)>,
    pub(crate) floor_overlays: Vec<FloorOverlayRecord>,
}

pub(crate) fn rgba_image_to_pixmap(rgba: &image::RgbaImage) -> Option<Pixmap> {
    let w = rgba.width();
    let h = rgba.height();
    let mut pix = Pixmap::new(w, h)?;
    let dst = pix.data_mut();
    for (src_px, dst_px) in rgba
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src_px[3] as u16;
        dst_px[0] = ((src_px[0] as u16 * a + 127) / 255) as u8;
        dst_px[1] = ((src_px[1] as u16 * a + 127) / 255) as u8;
        dst_px[2] = ((src_px[2] as u16 * a + 127) / 255) as u8;
        dst_px[3] = src_px[3];
    }
    Some(pix)
}

pub(crate) fn decode_bounded_image(
    bytes: &[u8],
    max_dim: u32,
    max_alloc: u64,
) -> Option<image::DynamicImage> {
    if bytes.is_empty() {
        return None;
    }
    let dim_reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = dim_reader.into_dimensions().ok()?;
    if w == 0
        || h == 0
        || w > max_dim
        || h > max_dim
        || u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4) > max_alloc
    {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    reader.decode().ok()
}

pub(crate) fn decode_image_bytes_to_pixmap(bytes: &[u8]) -> Option<Arc<Pixmap>> {
    let dyn_img = decode_bounded_image(bytes, MAX_MAP_IMAGE_DIM, MAX_MAP_IMAGE_ALLOC_BYTES)?;
    let rgba = dyn_img.to_rgba8();
    rgba_image_to_pixmap(&rgba).map(Arc::new)
}

/// Decodes an official HoYoLAB category/waypoint icon PNG into a `48×48` 2×-supersampled
/// anti-aliased circular-clipped premultiplied `Pixmap` matching HoYoLAB `ciLayer._drawImage`.
pub(crate) fn decode_circular_category_icon(icon_bytes: &[u8]) -> Option<Arc<Pixmap>> {
    const SZ: u32 = 48;
    let dyn_img = decode_bounded_image(icon_bytes, MAX_MAP_ICON_DIM, MAX_MAP_ICON_ALLOC_BYTES)?;
    let resized = dyn_img
        .resize_exact(SZ, SZ, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let src_pm = rgba_image_to_pixmap(&resized)?;

    let mut mask = Mask::new(SZ, SZ)?;
    let c = SZ as f32 * 0.5;
    if let Some(circle) = PathBuilder::from_circle(c, c, c - 0.8) {
        mask.fill_path(&circle, FillRule::Winding, true, Transform::identity());
    }
    let mut out = Pixmap::new(SZ, SZ)?;
    let paint = PixmapPaint {
        opacity: 1.0,
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    out.draw_pixmap(0, 0, src_pm.as_ref(), &paint, Transform::identity(), Some(&mask));
    Some(Arc::new(out))
}

pub(crate) fn build_rounded_rect_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rr = r.clamp(0.0, (w * 0.5).min(h * 0.5));
    let mut pb = PathBuilder::new();
    if rr < 0.5 {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
        pb.close();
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

#[inline]
pub(crate) fn draw_scaled_sprite(
    pm: &mut Pixmap,
    sprite: &Pixmap,
    dst: [f32; 4],
    opacity: f32,
    mask: Option<&Mask>,
) {
    let [x, y, w, h] = dst;
    let sw = sprite.width().max(1) as f32;
    let sh = sprite.height().max(1) as f32;
    let tf = Transform::from_scale(w / sw, h / sh).post_translate(x, y);
    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    pm.draw_pixmap(0, 0, sprite.as_ref(), &paint, tf, mask);
}

pub(crate) fn is_pin_same_floor(pin: &RadarPin, player_ug: bool, player_fid: Option<&str>) -> bool {
    if !player_ug && !pin.is_underground {
        return true;
    }
    let pin_fid = pin.floor_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if player_ug != pin.is_underground {
        // Layerless underground pin (underground badge with no floor_id) has no separate
        // in-game floor layer, so it counts as same floor for a surface player.
        return !player_ug && pin.is_underground && pin_fid.is_none();
    }
    match (player_fid.map(str::trim).filter(|s| !s.is_empty()), pin_fid) {
        (Some(pf), Some(tf)) => pf == tf,
        _ => true,
    }
}

pub(crate) fn resolve_floor_overlay(
    records: &[FloorOverlayRecord],
    group_id: Option<i32>,
    floor_id: Option<i32>,
    rx: f64,
    ry: f64,
) -> Option<&FloorOverlayRecord> {
    if records.is_empty() {
        return None;
    }
    if let (Some(gid), Some(fid)) = (group_id, floor_id)
        && let Some(rec) = records
            .iter()
            .find(|r| r.group_id == gid && r.floor_id == fid)
    {
        return Some(rec);
    }
    if let Some(fid) = floor_id
        && let Some(rec) = records.iter().find(|r| r.floor_id == fid)
    {
        return Some(rec);
    }
    records.iter().find(|r| {
        let (min_lng, max_lng, min_lat, max_lat) = r.overlay.bounds();
        rx >= min_lng - 25.0 && rx <= max_lng + 25.0 && ry >= min_lat - 25.0 && ry <= max_lat + 25.0
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloorVerticalRel {
    Above,
    Below,
    Different,
}

/// Maps `floor_id -> (group_id, floor_pos)` from `MultimapDb::map(map_id)` (`0` = highest floor).
pub(crate) fn build_floor_vertical_meta(db: &MultimapDb, map_id: i32) -> HashMap<i32, (i32, usize)> {
    let mut out = HashMap::new();
    let Some(mdata) = db.map(map_id) else {
        return out;
    };
    for grp in &mdata.point_groups {
        for (pos, fl) in grp.floors.iter().enumerate() {
            if fl.id != 0 {
                out.insert(fl.id, (grp.id, pos));
            }
        }
    }
    out
}

/// Parses `\b(?:f_)?b(\d+)\b` depth number (e.g. `"B1"` -> `1`, `"B3"` -> `3`, larger = deeper).
fn parse_floor_b_depth(raw: &str) -> Option<i32> {
    let txt = raw.trim();
    if txt.is_empty() {
        return None;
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
            return Some(n);
        }
    }
    None
}

/// Resolves whether an off-floor pin sits above, below, or on an incomparable floor vs player.
/// Matches `is_pin_same_floor` parity: returns `None` whenever the pin counts as same floor.
pub(crate) fn resolve_floor_vertical_rel(
    player_ug: bool,
    player_fid: Option<i32>,
    pin_ug: bool,
    pin_fid_raw: Option<&str>,
    floor_meta: &HashMap<i32, (i32, usize)>,
) -> Option<FloorVerticalRel> {
    let pin_fid_str = pin_fid_raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0");
    let pin_fid_i32 = pin_fid_str.and_then(|s| s.parse::<i32>().ok()).filter(|&f| f != 0);
    let eff_player_fid = player_fid.filter(|&f| f != 0);

    if !player_ug && !pin_ug {
        return None;
    }
    if !player_ug && pin_ug && pin_fid_str.is_none() {
        return None;
    }
    if player_ug && pin_ug {
        if eff_player_fid.is_none() || pin_fid_str.is_none() {
            return None;
        }
        if eff_player_fid == pin_fid_i32 {
            return None;
        }
    }

    if !player_ug && pin_ug {
        return Some(FloorVerticalRel::Below);
    }
    if player_ug && !pin_ug {
        return Some(FloorVerticalRel::Above);
    }

    if let (Some(pf), Some(tf)) = (eff_player_fid, pin_fid_i32)
        && let (Some(&(p_gid, p_pos)), Some(&(t_gid, t_pos))) =
            (floor_meta.get(&pf), floor_meta.get(&tf))
        && p_gid == t_gid
    {
        return if t_pos < p_pos {
            Some(FloorVerticalRel::Above)
        } else if t_pos > p_pos {
            Some(FloorVerticalRel::Below)
        } else {
            None
        };
    }

    if let (Some(pf), Some(tf_str)) = (eff_player_fid, pin_fid_str)
        && let (Some(pn), Some(tn)) = (
            parse_floor_b_depth(&pf.to_string()),
            parse_floor_b_depth(tf_str),
        )
    {
        return if tn < pn {
            Some(FloorVerticalRel::Above)
        } else if tn > pn {
            Some(FloorVerticalRel::Below)
        } else {
            None
        };
    }

    Some(FloorVerticalRel::Different)
}

/// Draws the 4 Amber-Gold corner brackets around a locked pin head, mirroring Web Map's
/// `.gh-target-reticle-wrap.is-locked` geometry (`viewBox 0 0 60 60`).
fn draw_locked_corner_reticle(
    pm: &mut Pixmap,
    sx: f32,
    head_cy: f32,
    u: f32,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let half = 21.5 * u;
    let map_x = |vx: f32| sx + (vx - 30.0) / 30.0 * half;
    let map_y = |vy: f32| head_cy + (vy - 30.0) / 30.0 * half;

    let mut fill_p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    fill_p.set_color_rgba8(252, 211, 77, (255.0 * opacity).round() as u8);

    let mut stroke_p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    stroke_p.set_color_rgba8(20, 24, 34, (235.0 * opacity).round() as u8);
    let st = Stroke {
        width: (2.4 * u).max(1.6),
        line_join: LineJoin::Round,
        ..Stroke::default()
    };

    let corners: [[(f32, f32); 7]; 4] = [
        [(3.0, 17.0), (3.0, 5.5), (3.0, 3.0), (5.5, 3.0), (17.0, 3.0), (6.0, 6.0), (3.0, 17.0)],
        [(43.0, 3.0), (54.5, 3.0), (57.0, 3.0), (57.0, 5.5), (57.0, 17.0), (54.0, 6.0), (43.0, 3.0)],
        [(57.0, 43.0), (57.0, 54.5), (57.0, 57.0), (54.5, 57.0), (43.0, 57.0), (54.0, 54.0), (57.0, 43.0)],
        [(17.0, 57.0), (5.5, 57.0), (3.0, 57.0), (3.0, 54.5), (3.0, 43.0), (6.0, 54.0), (17.0, 57.0)],
    ];

    for c in corners {
        let mut pb = PathBuilder::new();
        pb.move_to(map_x(c[0].0), map_y(c[0].1));
        pb.line_to(map_x(c[1].0), map_y(c[1].1));
        pb.quad_to(map_x(c[2].0), map_y(c[2].1), map_x(c[3].0), map_y(c[3].1));
        pb.line_to(map_x(c[4].0), map_y(c[4].1));
        pb.quad_to(map_x(c[5].0), map_y(c[5].1), map_x(c[6].0), map_y(c[6].1));
        pb.close();
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &stroke_p, &st, Transform::identity(), mask);
            pm.fill_path(&path, &fill_p, FillRule::Winding, Transform::identity(), mask);
        }
    }
}

fn draw_locked_crown_badge(
    pm: &mut Pixmap,
    sx: f32,
    head_cy: f32,
    u: f32,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let badge_cy = head_cy - 17.5 * u;
    let badge_r = (6.6 * u).max(5.2);
    let a_bg = (245.0 * opacity).round() as u8;
    let a_fg = (255.0 * opacity).round() as u8;
    if let Some(circle) = PathBuilder::from_circle(sx, badge_cy, badge_r) {
        let mut bg_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bg_p.set_color_rgba8(20, 24, 34, a_bg);
        pm.fill_path(&circle, &bg_p, FillRule::Winding, Transform::identity(), mask);

        let mut rim_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        rim_p.set_color_rgba8(252, 211, 77, a_fg);
        let st = Stroke {
            width: (1.4 * u).max(1.1),
            ..Stroke::default()
        };
        pm.stroke_path(&circle, &rim_p, &st, Transform::identity(), mask);
    }
    draw_padlock_glyph(
        pm,
        sx,
        badge_cy,
        (badge_r * 1.42).max(7.6),
        [252, 211, 77, a_fg],
        LOCKED_TARGET_DARK,
        mask,
    );
}

fn draw_floor_vertical_badge(
    pm: &mut Pixmap,
    head_pos: (f32, f32),
    u: f32,
    rel: FloorVerticalRel,
    is_locked: bool,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let (sx, head_cy) = head_pos;
    let eff_op = opacity.clamp(0.88, 1.0);
    let (badge_cx, badge_cy) = if is_locked {
        (sx + 15.8 * u, head_cy - 13.8 * u)
    } else {
        (sx + 13.0 * u, head_cy - 12.2 * u)
    };
    let badge_r = (6.6 * u).max(5.8);
    let a_bg = (245.0 * eff_op).round() as u8;
    let a_fg = (255.0 * eff_op).round() as u8;
    let [r, g, b] = match rel {
        FloorVerticalRel::Above => [74, 222, 128],
        FloorVerticalRel::Below => [248, 113, 113],
        FloorVerticalRel::Different => [251, 191, 36],
    };

    if let Some(circle) = PathBuilder::from_circle(badge_cx, badge_cy, badge_r) {
        let mut bg_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        bg_p.set_color_rgba8(10, 14, 24, a_bg);
        pm.fill_path(&circle, &bg_p, FillRule::Winding, Transform::identity(), mask);

        let mut rim_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        rim_p.set_color_rgba8(r, g, b, a_fg);
        let st = Stroke {
            width: (1.35 * u).max(1.1),
            ..Stroke::default()
        };
        pm.stroke_path(&circle, &rim_p, &st, Transform::identity(), mask);
    }

    let mut fg_p = Paint {
        anti_alias: true,
        ..Default::default()
    };
    fg_p.set_color_rgba8(r, g, b, a_fg);
    let mut fill_tri = |p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)| {
        let mut pb = PathBuilder::new();
        pb.move_to(p0.0, p0.1);
        pb.line_to(p1.0, p1.1);
        pb.line_to(p2.0, p2.1);
        pb.close();
        if let Some(path) = pb.finish() {
            pm.fill_path(&path, &fg_p, FillRule::Winding, Transform::identity(), mask);
        }
    };

    let half_w = (badge_r * 0.60).max(3.2);
    let tip_dy = (badge_r * 0.56).max(3.0);
    let base_dy = (badge_r * 0.40).max(2.2);
    match rel {
        FloorVerticalRel::Above => {
            fill_tri(
                (badge_cx, badge_cy - tip_dy),
                (badge_cx + half_w, badge_cy + base_dy),
                (badge_cx - half_w, badge_cy + base_dy),
            );
        }
        FloorVerticalRel::Below => {
            fill_tri(
                (badge_cx, badge_cy + tip_dy),
                (badge_cx + half_w, badge_cy - base_dy),
                (badge_cx - half_w, badge_cy - base_dy),
            );
        }
        FloorVerticalRel::Different => {
            fill_tri(
                (badge_cx, badge_cy - badge_r * 0.60),
                (badge_cx + badge_r * 0.44, badge_cy - badge_r * 0.08),
                (badge_cx - badge_r * 0.44, badge_cy - badge_r * 0.08),
            );
            fill_tri(
                (badge_cx, badge_cy + badge_r * 0.60),
                (badge_cx + badge_r * 0.44, badge_cy + badge_r * 0.08),
                (badge_cx - badge_r * 0.44, badge_cy + badge_r * 0.08),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_hoyolab_marker(
    pm: &mut Pixmap,
    sx: f32,
    sy: f32,
    u: f32,
    icon_pm: Option<&Pixmap>,
    ui_sprites: &HashMap<MarkerUiKind, Arc<Pixmap>>,
    is_selected: bool,
    is_locked: bool,
    icon_sign: i32,
    z_level: i32,
    floor_rel: Option<FloorVerticalRel>,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let head_cy = sy;

    if is_selected {
        if is_locked {
            if let Some(ring) = PathBuilder::from_circle(sx, head_cy, 20.5 * u) {
                let mut p = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                p.set_color_rgba8(251, 191, 36, (105.0 * opacity).round() as u8);
                pm.fill_path(&ring, &p, FillRule::Winding, Transform::identity(), mask);
            }
        } else if let Some(frame) = ui_sprites.get(&MarkerUiKind::SelectedFrame) {
            draw_scaled_sprite(
                pm,
                frame,
                [sx - 19.0 * u, head_cy - 19.0 * u, 38.0 * u, 38.0 * u],
                opacity,
                mask,
            );
        }
    }

    if let Some(shadow) = PathBuilder::from_circle(sx, head_cy, 15.8 * u) {
        let mut shadow_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        shadow_p.set_color_rgba8(10, 14, 24, (195.0 * opacity).round() as u8);
        pm.fill_path(&shadow, &shadow_p, FillRule::Winding, Transform::identity(), mask);
    }
    if let Some(circle) = PathBuilder::from_circle(sx, head_cy, 14.5 * u) {
        let mut fill_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if is_selected {
            fill_p.set_color_rgba8(26, 33, 48, (242.0 * opacity).round() as u8);
        } else {
            fill_p.set_color_rgba8(36, 43, 58, (235.0 * opacity).round() as u8);
        }
        pm.fill_path(&circle, &fill_p, FillRule::Winding, Transform::identity(), mask);

        let mut rim_p = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if is_selected && is_locked {
            rim_p.set_color_rgba8(252, 211, 77, (250.0 * opacity).round() as u8);
        } else if is_selected {
            rim_p.set_color_rgba8(244, 239, 232, (245.0 * opacity).round() as u8);
        } else {
            rim_p.set_color_rgba8(204, 184, 140, (220.0 * opacity).round() as u8);
        }
        let st = Stroke {
            width: (2.0 * u).max(1.2),
            ..Stroke::default()
        };
        pm.stroke_path(&circle, &rim_p, &st, Transform::identity(), mask);
    }

    if let Some(icon) = icon_pm {
        let sz = 25.6 * u;
        draw_scaled_sprite(
            pm,
            icon,
            [sx - sz * 0.5, head_cy - sz * 0.5, sz, sz],
            opacity,
            mask,
        );
    } else {
        let r_outer = 7.4 * u;
        let r_inner = 2.8 * u;
        let mut pb = PathBuilder::new();
        pb.move_to(sx, head_cy - r_outer);
        pb.line_to(sx + r_inner, head_cy - r_inner);
        pb.line_to(sx + r_outer, head_cy);
        pb.line_to(sx + r_inner, head_cy + r_inner);
        pb.line_to(sx, head_cy + r_outer);
        pb.line_to(sx - r_inner, head_cy + r_inner);
        pb.line_to(sx - r_outer, head_cy);
        pb.line_to(sx - r_inner, head_cy - r_inner);
        pb.close();
        if let Some(star) = pb.finish() {
            let mut gp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            if is_selected && is_locked {
                gp.set_color_rgba8(252, 211, 77, (245.0 * opacity).round() as u8);
            } else if is_selected {
                gp.set_color_rgba8(90, 240, 255, (240.0 * opacity).round() as u8);
            } else {
                gp.set_color_rgba8(245, 224, 175, (235.0 * opacity).round() as u8);
            }
            pm.fill_path(&star, &gp, FillRule::Winding, Transform::identity(), mask);
        }
    }

    let sub_kind = match icon_sign {
        1 => Some(if is_selected {
            MarkerUiKind::UndergroundMarkSelected
        } else {
            MarkerUiKind::UndergroundMark
        }),
        3 => Some(if is_selected {
            MarkerUiKind::WaterholeMarkSelected
        } else {
            MarkerUiKind::WaterholeMark
        }),
        _ => None,
    };
    if let Some(sk) = sub_kind
        && let Some(sub_sp) = ui_sprites.get(&sk)
    {
        draw_scaled_sprite(
            pm,
            sub_sp,
            [sx + 5.5 * u, head_cy + 2.0 * u, 13.0 * u, 13.0 * u],
            opacity,
            mask,
        );
    }

    let z_kind = match z_level {
        1 => Some(MarkerUiKind::ZLevelUpper),
        2 => Some(MarkerUiKind::ZLevelMiddle),
        3 => Some(MarkerUiKind::ZLevelLower),
        _ => None,
    };
    if let Some(zk) = z_kind
        && let Some(z_sp) = ui_sprites.get(&zk)
    {
        draw_scaled_sprite(
            pm,
            z_sp,
            [sx - 19.5 * u, head_cy - 12.5 * u, 9.0 * u, 25.0 * u],
            opacity,
            mask,
        );
    }

    if is_selected && is_locked {
        draw_locked_corner_reticle(pm, sx, head_cy, u, opacity, mask);
        draw_locked_crown_badge(pm, sx, head_cy, u, opacity, mask);
    }

    if let Some(rel) = floor_rel {
        draw_floor_vertical_badge(
            pm,
            (sx, head_cy),
            u,
            rel,
            is_selected && is_locked,
            opacity,
            mask,
        );
    }
}

pub(crate) fn draw_target_beacon_ring(
    pm: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    accent: [u8; 4],
    dpi_scale: f32,
    mask: Option<&Mask>,
) {
    let [r, g, b, _] = accent;
    for (rad, col, width) in [
        (radius + 3.0 * dpi_scale, [r, g, b, 85], 6.0 * dpi_scale),
        (radius, [2, 6, 23, 165], 3.4 * dpi_scale),
        (radius, [255, 255, 255, 240], 1.8 * dpi_scale),
        (radius + 3.8 * dpi_scale, [r, g, b, 235], 1.8 * dpi_scale),
    ] {
        if let Some(circle) = PathBuilder::from_circle(cx, cy, rad) {
            let mut p = Paint {
                anti_alias: true,
                ..Default::default()
            };
            p.set_color_rgba8(col[0], col[1], col[2], col[3]);
            let st = Stroke {
                width,
                ..Stroke::default()
            };
            pm.stroke_path(&circle, &p, &st, Transform::identity(), mask);
        }
    }
}

pub(crate) fn draw_player_fov_and_arrow(
    pm: &mut Pixmap,
    cx: f32,
    cy: f32,
    cam_deg: f64,
    body_deg: f64,
    dpi_scale: f32,
    mask: Option<&Mask>,
) {
    let cam_rad = (cam_deg - 90.0).to_radians() as f32;
    let spread = 42.0f32.to_radians();
    let outer_r = 50.0 * dpi_scale;
    let inner_r = 32.0 * dpi_scale;
    for (cone_r, alpha) in [(outer_r, 44u8), (inner_r, 46u8)] {
        let mut cone_pb = PathBuilder::new();
        cone_pb.move_to(cx, cy);
        let steps = 12;
        for i in 0..=steps {
            let a = cam_rad - spread + (2.0 * spread) * (i as f32 / steps as f32);
            cone_pb.line_to(cx + a.cos() * cone_r, cy + a.sin() * cone_r);
        }
        cone_pb.close();
        if let Some(cone_path) = cone_pb.finish() {
            let mut p = Paint {
                anti_alias: true,
                ..Default::default()
            };
            p.set_color_rgba8(125, 240, 255, alpha);
            pm.fill_path(&cone_path, &p, FillRule::Winding, Transform::identity(), mask);
        }
    }
    let mut arc_pb = PathBuilder::new();
    for i in 0..=16 {
        let a = cam_rad - spread + (2.0 * spread) * (i as f32 / 16.0);
        let px = cx + a.cos() * outer_r;
        let py = cy + a.sin() * outer_r;
        if i == 0 {
            arc_pb.move_to(px, py);
        } else {
            arc_pb.line_to(px, py);
        }
    }
    if let Some(arc_path) = arc_pb.finish() {
        let mut cp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        cp.set_color_rgba8(10, 14, 22, 185);
        let cs = Stroke {
            width: 2.6 * dpi_scale,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pm.stroke_path(&arc_path, &cp, &cs, Transform::identity(), mask);

        let mut gp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        gp.set_color_rgba8(211, 188, 142, 220);
        let gs = Stroke {
            width: 1.3 * dpi_scale,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pm.stroke_path(&arc_path, &gp, &gs, Transform::identity(), mask);
    }

    crate::star_dart::draw_star_dart(
        pm,
        cx,
        cy,
        11.5 * dpi_scale,
        (body_deg as f32).to_radians(),
        crate::star_dart::StarDartStyle::PLAYER,
        Transform::identity(),
        mask,
    );
}

/// Draws North-Up HoYoLAB color tiles with zero-blank parent-zoom fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_map_tiles(
    pm: &mut Pixmap,
    cam: &ViewportCamera,
    map_id: i32,
    d2: &DetailV2Meta,
    bank: &std::sync::Mutex<DecodedAssetBank>,
    fallback_mask: &mut Option<Mask>,
    fallback_mask_size: &mut (u32, u32),
    clip_mask: Option<&Mask>,
    mut on_missing_tile: impl FnMut(i32, i32, i32),
) {
    let wf = cam.width as f32;
    let hf = cam.height as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let scale_px_per_world = cam.scale_px_per_world();
    let eff_zoom = cam.zoom + f64::from(cam.dpi_scale).log2();
    let tz = (eff_zoom.ceil() as i32).clamp(d2.min_zoom, d2.max_zoom);
    let tz_scale = 2f64.powi(tz);
    let tile_world = 256.0 / tz_scale;
    let half_w_world = (f64::from(wf) * 0.5) / scale_px_per_world;
    let half_h_world = (f64::from(hf) * 0.5) / scale_px_per_world;
    let (tx0, tx1, ty0, ty1) = d2.tile_range_for_world_rect(
        cam.center_wx - half_w_world,
        cam.center_wx + half_w_world,
        cam.center_wy - half_h_world,
        cam.center_wy + half_h_world,
        tz,
    );
    let (max_tx, max_ty) = d2.max_tile_xy(tz);
    let ox = d2.origin[0];
    let oy = d2.origin[1];
    let dst_tile_px = (tile_world * scale_px_per_world) as f32;

    let paint = PixmapPaint {
        opacity: 1.0,
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };

    for ty in ty0..=ty1.min(max_ty) {
        for tx in tx0..=tx1.min(max_tx) {
            let tile_wx = (tx as f64 * 256.0) / tz_scale - ox;
            let tile_wy = (ty as f64 * 256.0) / tz_scale - oy;
            let (sx, sy) = world_to_px_scaled(
                tile_wx,
                tile_wy,
                cam.center_wx,
                cam.center_wy,
                scale_px_per_world,
                cx,
                cy,
            );

            let exact = {
                let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                b.tiles.get(&(map_id, tz, tx, ty))
            };
            if let Some(tile_pm) = exact {
                let sx_scale = dst_tile_px / tile_pm.width().max(1) as f32;
                let sy_scale = dst_tile_px / tile_pm.height().max(1) as f32;
                let tf = Transform::from_scale(sx_scale, sy_scale).post_translate(sx, sy);
                pm.draw_pixmap(0, 0, (*tile_pm).as_ref(), &paint, tf, clip_mask);
            } else {
                on_missing_tile(tz, tx, ty);
                for pz in (d2.min_zoom..tz).rev() {
                    let shift = (tz - pz) as u32;
                    let ptx = tx >> shift;
                    let pty = ty >> shift;
                    let parent_opt = {
                        let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                        b.tiles.get(&(map_id, pz, ptx, pty))
                    };
                    if let Some(parent_pm) = parent_opt {
                        let factor = (1u32 << shift) as f32;
                        let sub_w = parent_pm.width() as f32 / factor;
                        let sub_h = parent_pm.height() as f32 / factor;
                        let sub_x = (tx - (ptx << shift)) as f32 * sub_w;
                        let sub_y = (ty - (pty << shift)) as f32 * sub_h;
                        let sx_scale = dst_tile_px / sub_w.max(1.0);
                        let sy_scale = dst_tile_px / sub_h.max(1.0);
                        if *fallback_mask_size != (cam.width, cam.height) || fallback_mask.is_none()
                        {
                            *fallback_mask = Mask::new(cam.width, cam.height);
                            *fallback_mask_size = (cam.width, cam.height);
                        }
                        if let Some(ref mut sm) = *fallback_mask
                            && let Some(tile_rect_path) =
                                build_rounded_rect_path(sx, sy, dst_tile_px + 0.6, dst_tile_px + 0.6, 0.0)
                        {
                            sm.data_mut().fill(0);
                            sm.fill_path(
                                &tile_rect_path,
                                FillRule::Winding,
                                false,
                                Transform::identity(),
                            );
                            if let Some(outer) = clip_mask {
                                for (m_px, o_px) in sm.data_mut().iter_mut().zip(outer.data().iter())
                                {
                                    *m_px = ((*m_px as u16 * *o_px as u16) / 255) as u8;
                                }
                            }
                            let tf = Transform::from_translate(-sub_x, -sub_y)
                                .post_scale(sx_scale, sy_scale)
                                .post_translate(sx, sy);
                            pm.draw_pixmap(0, 0, (*parent_pm).as_ref(), &paint, tf, Some(sm));
                        }
                        break;
                    } else if pz == d2.min_zoom {
                        on_missing_tile(pz, ptx, pty);
                    }
                }
            }
        }
    }
}

/// Renders an underground overlay image honoring `reflect_y` after dimming the surface layer.
pub(crate) fn draw_underground_overlay(
    pm: &mut Pixmap,
    cam: &ViewportCamera,
    rec: &FloorOverlayRecord,
    ug_img: &Pixmap,
    clip_mask: Option<&Mask>,
) {
    let cx = cam.width as f32 * 0.5;
    let cy = cam.height as f32 * 0.5;
    let scale = cam.scale_px_per_world();
    if let Some((dx, dy, dw, dh, reflect_y)) = underground_overlay_screen_box_scaled(
        rec,
        cam.center_wx,
        cam.center_wy,
        scale,
        cx,
        cy,
    ) {
        let sx = dw / ug_img.width().max(1) as f32;
        let sy = dh / ug_img.height().max(1) as f32;
        let tf = if reflect_y {
            Transform::from_scale(sx, -sy).post_translate(dx, dy + dh)
        } else {
            Transform::from_scale(sx, sy).post_translate(dx, dy)
        };
        let paint = PixmapPaint {
            opacity: 0.96,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        pm.draw_pixmap(0, 0, ug_img.as_ref(), &paint, tf, clip_mask);
    }
}

/// Draws active route legs with dark casing, directional midpoint chevron, and node joints.
pub(crate) fn draw_route_legs(
    pm: &mut Pixmap,
    cam: &ViewportCamera,
    legs: &[RadarRouteLeg],
    clip_mask: Option<&Mask>,
) {
    if legs.is_empty() {
        return;
    }
    let wf = cam.width as f32;
    let hf = cam.height as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let scale_px_per_world = cam.scale_px_per_world();
    let dpi_scale = cam.dpi_scale;

    let ordered_legs = legs
        .iter()
        .filter(|l| !l.emphasized && l.done)
        .chain(legs.iter().filter(|l| !l.emphasized && !l.done))
        .chain(legs.iter().filter(|l| l.emphasized && l.done))
        .chain(legs.iter().filter(|l| l.emphasized && !l.done));

    for leg in ordered_legs {
        let (x0, y0) = world_to_px_scaled(
            leg.from_lng,
            leg.from_lat,
            cam.center_wx,
            cam.center_wy,
            scale_px_per_world,
            cx,
            cy,
        );
        let (x1, y1) = world_to_px_scaled(
            leg.to_lng,
            leg.to_lat,
            cam.center_wx,
            cam.center_wy,
            scale_px_per_world,
            cx,
            cy,
        );
        if (x0 < -24.0 && x1 < -24.0)
            || (x0 > wf + 24.0 && x1 > wf + 24.0)
            || (y0 < -24.0 && y1 < -24.0)
            || (y0 > hf + 24.0 && y1 > hf + 24.0)
        {
            continue;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let [r, g, b, base_a] = leg.color;
            let (w_line, casing_alpha, casing_w, line_rgba) = if leg.done {
                let w = (if leg.emphasized { 2.8 } else { 2.2 }) * dpi_scale;
                let a = if leg.emphasized { 210 } else { 175 };
                let ca = if leg.emphasized { 190 } else { 160 };
                let cw = w + (if leg.emphasized { 2.8 } else { 2.4 }) * dpi_scale;
                (w, ca, cw, soften_done_route_color(leg.color, a))
            } else {
                let w = (if leg.emphasized { 3.5 } else { 2.6 }) * dpi_scale;
                let a = if leg.emphasized {
                    base_a.max(245)
                } else {
                    base_a.max(215)
                };
                let ca = if leg.emphasized { 215 } else { 195 };
                let cw = w + (if leg.emphasized { 3.2 } else { 2.8 }) * dpi_scale;
                (w, ca, cw, [r, g, b, a])
            };

            let mut p_casing = Paint {
                anti_alias: true,
                ..Default::default()
            };
            p_casing.set_color_rgba8(2, 6, 23, casing_alpha);
            let st_casing = Stroke {
                width: casing_w,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pm.stroke_path(&path, &p_casing, &st_casing, Transform::identity(), clip_mask);

            let mut p_line = Paint {
                anti_alias: true,
                ..Default::default()
            };
            p_line.set_color_rgba8(line_rgba[0], line_rgba[1], line_rgba[2], line_rgba[3]);
            let st_line = Stroke {
                width: w_line,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pm.stroke_path(&path, &p_line, &st_line, Transform::identity(), clip_mask);

            if let Some((cx0, cy0, cx1, cy1)) =
                clip_segment_to_rect([x0, y0], [x1, y1], [8.0, 8.0, wf - 8.0, hf - 8.0])
            {
                let vis_len = (cx1 - cx0).hypot(cy1 - cy0);
                if vis_len >= 28.0 {
                    let mx = (cx0 + cx1) * 0.5;
                    let my = (cy0 + cy1) * 0.5;
                    let ux = (cx1 - cx0) / vis_len;
                    let uy = (cy1 - cy0) / vis_len;
                    let px = -uy;
                    let py = ux;
                    let sz = match (leg.done, leg.emphasized) {
                        (false, true) => 5.5,
                        (false, false) => 4.4,
                        (true, true) => 4.6,
                        (true, false) => 3.8,
                    } * dpi_scale;
                    let mut cpb = PathBuilder::new();
                    cpb.move_to(mx + ux * sz, my + uy * sz);
                    cpb.line_to(
                        mx - ux * (sz * 0.75) + px * (sz * 0.7),
                        my - uy * (sz * 0.75) + py * (sz * 0.7),
                    );
                    cpb.line_to(mx - ux * (sz * 0.25), my - uy * (sz * 0.25));
                    cpb.line_to(
                        mx - ux * (sz * 0.75) - px * (sz * 0.7),
                        my - uy * (sz * 0.75) - py * (sz * 0.7),
                    );
                    cpb.close();
                    if let Some(chev) = cpb.finish() {
                        let st_chev = Stroke {
                            width: 1.8 * dpi_scale,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Stroke::default()
                        };
                        pm.stroke_path(&chev, &p_casing, &st_chev, Transform::identity(), clip_mask);
                        pm.fill_path(&chev, &p_line, FillRule::Winding, Transform::identity(), clip_mask);
                    }
                }
            }

            for (nx, ny) in [(x0, y0), (x1, y1)] {
                if nx < -8.0 || nx > wf + 8.0 || ny < -8.0 || ny > hf + 8.0 {
                    continue;
                }
                if leg.done {
                    let r_ring = (if leg.emphasized { 3.8 } else { 3.0 }) * dpi_scale;
                    if let Some(circle) = PathBuilder::from_circle(nx, ny, r_ring) {
                        let mut p_hole = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        p_hole.set_color_rgba8(2, 6, 23, 200);
                        pm.fill_path(&circle, &p_hole, FillRule::Winding, Transform::identity(), clip_mask);
                        let st_ring = Stroke {
                            width: 1.4 * dpi_scale,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Stroke::default()
                        };
                        pm.stroke_path(&circle, &p_line, &st_ring, Transform::identity(), clip_mask);
                    }
                } else {
                    let outer_r = (if leg.emphasized { 3.6 } else { 2.8 }) * dpi_scale;
                    let inner_r = (if leg.emphasized { 2.2 } else { 1.7 }) * dpi_scale;
                    if let Some(outer) = PathBuilder::from_circle(nx, ny, outer_r) {
                        pm.fill_path(&outer, &p_casing, FillRule::Winding, Transform::identity(), clip_mask);
                    }
                    if let Some(inner) = PathBuilder::from_circle(nx, ny, inner_r) {
                        pm.fill_path(&inner, &p_line, FillRule::Winding, Transform::identity(), clip_mask);
                    }
                }
            }
        }
    }
}

/// Draws translucent route continuity threads over dense pin clusters.
pub(crate) fn draw_route_continuity_threads(
    pm: &mut Pixmap,
    cam: &ViewportCamera,
    legs: &[RadarRouteLeg],
    clip_mask: Option<&Mask>,
) {
    if legs.is_empty() {
        return;
    }
    let wf = cam.width as f32;
    let hf = cam.height as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let scale_px_per_world = cam.scale_px_per_world();
    let dpi_scale = cam.dpi_scale;

    let ordered_threads = legs
        .iter()
        .filter(|l| !l.emphasized && l.done)
        .chain(legs.iter().filter(|l| !l.emphasized && !l.done))
        .chain(legs.iter().filter(|l| l.emphasized && l.done))
        .chain(legs.iter().filter(|l| l.emphasized && !l.done));

    for leg in ordered_threads {
        let (x0, y0) = world_to_px_scaled(
            leg.from_lng,
            leg.from_lat,
            cam.center_wx,
            cam.center_wy,
            scale_px_per_world,
            cx,
            cy,
        );
        let (x1, y1) = world_to_px_scaled(
            leg.to_lng,
            leg.to_lat,
            cam.center_wx,
            cam.center_wy,
            scale_px_per_world,
            cx,
            cy,
        );
        if (x0 < -24.0 && x1 < -24.0)
            || (x0 > wf + 24.0 && x1 > wf + 24.0)
            || (y0 < -24.0 && y1 < -24.0)
            || (y0 > hf + 24.0 && y1 > hf + 24.0)
        {
            continue;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let (thread_w, thread_rgba) = if leg.done {
                let tw = (if leg.emphasized { 1.6 } else { 1.2 }) * dpi_scale;
                let a = if leg.emphasized { 145 } else { 110 };
                (tw, soften_done_route_color(leg.color, a))
            } else {
                let [r, g, b, _] = leg.color;
                let tw = (if leg.emphasized { 1.8 } else { 1.4 }) * dpi_scale;
                let a = if leg.emphasized { 185 } else { 145 };
                (tw, [r, g, b, a])
            };
            let mut tp = Paint {
                anti_alias: true,
                ..Default::default()
            };
            tp.set_color_rgba8(thread_rgba[0], thread_rgba[1], thread_rgba[2], thread_rgba[3]);
            let tst = Stroke {
                width: thread_w,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pm.stroke_path(&path, &tp, &tst, Transform::identity(), clip_mask);
        }
    }
}
