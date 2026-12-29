//! Pure-data compact pin spatial index, sanitized label tree, and local filter state
//! for pure-Rust No-Browser mode (`gh-core::local_pins`).
//!
//! Zero Win32, zero HTTP, zero async dependencies.

use crate::atomic_io;
use crate::config::is_trusted_hoyolab_url;
use crate::sha256::sha256_bytes;
use crate::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub const COMPACT_PIN_INDEX_MAGIC: [u8; 8] = *b"GHPIN001";
pub const COMPACT_PIN_INDEX_VERSION: u32 = 1;
pub const MAX_COMPACT_PINS_PER_MAP: usize = 300_000;
pub const MAX_PIN_INDEX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const SPATIAL_CELL_SIZE: f32 = 256.0;
pub const MAX_LABEL_TREE_DEPTH: usize = 8;
pub const MAX_LABEL_TREE_NODES: usize = 4_096;
pub const MAX_ACTIVE_LABELS_PER_MAP: usize = 512;
pub const MAX_FILTER_PRESETS: usize = 32;
pub const MAX_FILTER_FILE_BYTES: usize = 512 * 1024;
pub const MAX_PRESET_NAME_CHARS: usize = 64;
pub const LOCAL_FILTER_SCHEMA_VERSION: u32 = 1;

pub const FLAG_UNDERGROUND: u8 = 1 << 0;
pub const FLAG_DISPLAY_VISIBLE: u8 = 1 << 1;

/// Fixed little-endian binary header:
/// `magic[8] + version(u32) + map_id(i32) + source_fingerprint[32] + pin_count(u32) + payload_sha256[32]`
const BINARY_HEADER_LEN: usize = 8 + 4 + 4 + 32 + 4 + 32;
/// Packed record:
/// `id(u64) + lat(f32) + lng(f32) + label_id(u32) + group_id(u32) + floor_id(u32) + area_id(u16) + meta(u8)`
const PACKED_PIN_BYTES: usize = 31;

/// Compact 32-byte spatial pin record (~2.9 MB for 90,474 Teyvat pins).
///
/// `meta` bit layout:
/// - bits `0..=1`: `flags` (`FLAG_UNDERGROUND`, `FLAG_DISPLAY_VISIBLE`)
/// - bits `2..=3`: `icon_sign` (`0..=3`, matching HoYoLAB values)
/// - bits `4..=7`: `z_level` (signed 4-bit two's complement, `-8..=7`)
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct CompactPin {
    pub id: u64,
    pub lat: f32,
    pub lng: f32,
    pub label_id: u32,
    pub group_id: u32,
    pub floor_id: u32,
    pub area_id: u16,
    meta: u8,
}

const _: () = assert!(std::mem::size_of::<CompactPin>() <= 32);

impl CompactPin {
    /// Exact parity with `extension/page_main.js`:
    /// `icon_sign == 2` alone marks open-sea underwater pins without a sub-layer and stays on surface.
    #[inline]
    pub const fn compute_is_underground(
        floor_id: u32,
        group_id: u32,
        z_level: i8,
        icon_sign: u8,
    ) -> bool {
        floor_id != 0 || group_id != 0 || z_level != 0 || matches!(icon_sign, 1 | 3)
    }

    #[inline]
    fn pack_meta(z_level: i8, icon_sign: u8, flags: u8) -> u8 {
        let f = flags & 0x03;
        let sign = icon_sign.min(3) & 0x03;
        let z = (z_level.clamp(-8, 7) as u8) & 0x0F;
        f | (sign << 2) | (z << 4)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn new(
        id: u64,
        lat: f32,
        lng: f32,
        label_id: u32,
        group_id: u32,
        floor_id: u32,
        area_id: u16,
        z_level: i8,
        icon_sign: u8,
        display_visible: bool,
    ) -> Self {
        let mut flags = 0u8;
        if Self::compute_is_underground(floor_id, group_id, z_level, icon_sign) {
            flags |= FLAG_UNDERGROUND;
        }
        if display_visible {
            flags |= FLAG_DISPLAY_VISIBLE;
        }
        Self {
            id,
            lat,
            lng,
            label_id,
            group_id,
            floor_id,
            area_id,
            meta: Self::pack_meta(z_level, icon_sign, flags),
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub const fn from_raw_meta(
        id: u64,
        lat: f32,
        lng: f32,
        label_id: u32,
        group_id: u32,
        floor_id: u32,
        area_id: u16,
        meta: u8,
    ) -> Self {
        Self {
            id,
            lat,
            lng,
            label_id,
            group_id,
            floor_id,
            area_id,
            meta,
        }
    }

    #[inline]
    pub const fn flags(self) -> u8 {
        self.meta & 0x03
    }

    #[inline]
    pub const fn icon_sign(self) -> u8 {
        (self.meta >> 2) & 0x03
    }

    #[inline]
    pub const fn z_level(self) -> i8 {
        let raw = (self.meta >> 4) & 0x0F;
        if (raw & 0x08) != 0 {
            (raw | 0xF0) as i8
        } else {
            raw as i8
        }
    }

    #[inline]
    pub const fn is_underground(self) -> bool {
        (self.flags() & FLAG_UNDERGROUND) != 0
    }

    #[inline]
    pub const fn is_visible(self) -> bool {
        (self.flags() & FLAG_DISPLAY_VISIBLE) != 0
    }

    #[inline]
    fn write_packed(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.lat.to_le_bytes());
        out.extend_from_slice(&self.lng.to_le_bytes());
        out.extend_from_slice(&self.label_id.to_le_bytes());
        out.extend_from_slice(&self.group_id.to_le_bytes());
        out.extend_from_slice(&self.floor_id.to_le_bytes());
        out.extend_from_slice(&self.area_id.to_le_bytes());
        out.push(self.meta);
    }

    #[inline]
    fn read_packed(chunk: &[u8]) -> CoreResult<Self> {
        if chunk.len() != PACKED_PIN_BYTES {
            return Err(CoreError::InvalidData("invalid compact pin record size".into()));
        }
        let id = u64::from_le_bytes(chunk[0..8].try_into().expect("8 bytes"));
        let lat = f32::from_le_bytes(chunk[8..12].try_into().expect("4 bytes"));
        let lng = f32::from_le_bytes(chunk[12..16].try_into().expect("4 bytes"));
        let label_id = u32::from_le_bytes(chunk[16..20].try_into().expect("4 bytes"));
        let group_id = u32::from_le_bytes(chunk[20..24].try_into().expect("4 bytes"));
        let floor_id = u32::from_le_bytes(chunk[24..28].try_into().expect("4 bytes"));
        let area_id = u16::from_le_bytes(chunk[28..30].try_into().expect("2 bytes"));
        let meta = chunk[30];
        if id == 0 || !lat.is_finite() || !lng.is_finite() {
            return Err(CoreError::InvalidData("invalid pin id or non-finite coordinate".into()));
        }
        Ok(Self::from_raw_meta(
            id, lat, lng, label_id, group_id, floor_id, area_id, meta,
        ))
    }
}

#[inline]
fn cell_coord(val: f32) -> i32 {
    (val / SPATIAL_CELL_SIZE).floor() as i32
}

#[inline]
fn cell_coord_f64(val: f64) -> i32 {
    let c = (val / f64::from(SPATIAL_CELL_SIZE)).floor();
    c.clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// Uniform-grid spatial pin index backed by contiguous `CompactPin` slices.
#[derive(Debug, Clone)]
pub struct CompactPinIndex {
    map_id: i32,
    source_fingerprint: [u8; 32],
    pins: Vec<CompactPin>,
    cells: HashMap<(i32, i32), (u32, u32)>,
    id_lookup: Vec<(u64, u32)>,
    label_counts: BTreeMap<u32, u32>,
}

impl CompactPinIndex {
    pub fn from_pins(
        map_id: i32,
        source_fingerprint: [u8; 32],
        raw_pins: Vec<CompactPin>,
    ) -> CoreResult<Self> {
        if map_id <= 0 {
            return Err(CoreError::InvalidArgument(format!("invalid map_id: {map_id}")));
        }
        if raw_pins.len() > MAX_COMPACT_PINS_PER_MAP {
            return Err(CoreError::InvalidData(format!(
                "pin count {} exceeds limit {MAX_COMPACT_PINS_PER_MAP}",
                raw_pins.len()
            )));
        }
        let mut dedup: Vec<CompactPin> = raw_pins
            .into_iter()
            .filter(|p| p.id != 0 && p.lat.is_finite() && p.lng.is_finite())
            .collect();
        dedup.sort_unstable_by_key(|p| p.id);
        dedup.dedup_by_key(|p| p.id);

        Self::build_from_unique_pins(map_id, source_fingerprint, dedup)
    }

    fn build_from_unique_pins(
        map_id: i32,
        source_fingerprint: [u8; 32],
        mut pins: Vec<CompactPin>,
    ) -> CoreResult<Self> {
        pins.sort_unstable_by_key(|p| (cell_coord(p.lat), cell_coord(p.lng), p.id));

        let mut cells: HashMap<(i32, i32), (u32, u32)> = HashMap::new();
        let mut id_lookup: Vec<(u64, u32)> = Vec::with_capacity(pins.len());
        let mut label_counts: BTreeMap<u32, u32> = BTreeMap::new();

        let mut idx = 0usize;
        while idx < pins.len() {
            let cy = cell_coord(pins[idx].lat);
            let cx = cell_coord(pins[idx].lng);
            let start = idx;
            while idx < pins.len()
                && cell_coord(pins[idx].lat) == cy
                && cell_coord(pins[idx].lng) == cx
            {
                let p = pins[idx];
                id_lookup.push((p.id, idx as u32));
                if p.is_visible() {
                    *label_counts.entry(p.label_id).or_insert(0) += 1;
                }
                idx += 1;
            }
            cells.insert((cy, cx), (start as u32, (idx - start) as u32));
        }

        id_lookup.sort_unstable_by_key(|&(id, _)| id);

        Ok(Self {
            map_id,
            source_fingerprint,
            pins,
            cells,
            id_lookup,
            label_counts,
        })
    }

    pub fn map_id(&self) -> i32 {
        self.map_id
    }

    pub fn source_fingerprint(&self) -> &[u8; 32] {
        &self.source_fingerprint
    }

    pub fn pin_count(&self) -> usize {
        self.pins.len()
    }

    pub fn label_counts(&self) -> &BTreeMap<u32, u32> {
        &self.label_counts
    }

    /// Returns visible pin counts per `label_id`, optionally scoped to a single Teyvat `area_id`.
    pub fn label_counts_for_area(&self, area_id: Option<u16>) -> BTreeMap<u32, u32> {
        let Some(aid) = area_id.filter(|&a| a > 0) else {
            return self.label_counts.clone();
        };
        let mut counts = BTreeMap::new();
        for p in &self.pins {
            if p.is_visible() && p.area_id == aid {
                *counts.entry(p.label_id).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Queries all visible pins matching `active_labels`, optional `area_id`, and `include_marked`
    /// filter **before** enforcing `max_results`, preventing northern/marked pins from starving
    /// southern regions (e.g. Liyue chests truncated by a raw global cap).
    pub fn query_matching_pins(
        &self,
        active_labels: &BTreeSet<u32>,
        area_id: Option<u16>,
        include_marked: bool,
        mut is_marked: impl FnMut(u64) -> bool,
        max_results: usize,
    ) -> Vec<CompactPin> {
        if active_labels.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let eff_area = area_id.filter(|&a| a > 0);
        let mut out: Vec<CompactPin> = Vec::new();
        for &p in &self.pins {
            if !p.is_visible() || !active_labels.contains(&p.label_id) {
                continue;
            }
            if let Some(aid) = eff_area
                && p.area_id != aid
            {
                continue;
            }
            if !include_marked && is_marked(p.id) {
                continue;
            }
            out.push(p);
            if out.len() >= max_results {
                break;
            }
        }
        out.sort_unstable_by_key(|pin| pin.id);
        out
    }

    pub fn approx_heap_bytes(&self) -> usize {
        let pins_b = self.pins.capacity() * std::mem::size_of::<CompactPin>();
        let lookup_b = self.id_lookup.capacity() * std::mem::size_of::<(u64, u32)>();
        let cells_b = self.cells.capacity() * (std::mem::size_of::<((i32, i32), (u32, u32))>() + 8);
        let counts_b = self.label_counts.len() * 32;
        pins_b + lookup_b + cells_b + counts_b
    }

    pub fn get_by_id(&self, id: u64) -> Option<CompactPin> {
        let pos = self.id_lookup.binary_search_by_key(&id, |&(pid, _)| pid).ok()?;
        let (_, idx) = self.id_lookup[pos];
        self.pins.get(idx as usize).copied()
    }

    pub fn encode_binary(&self) -> Vec<u8> {
        let payload_len = self.pins.len() * PACKED_PIN_BYTES;
        let mut payload = Vec::with_capacity(payload_len);
        for p in &self.pins {
            p.write_packed(&mut payload);
        }
        let digest = sha256_bytes(&payload);

        let mut out = Vec::with_capacity(BINARY_HEADER_LEN + payload.len());
        out.extend_from_slice(&COMPACT_PIN_INDEX_MAGIC);
        out.extend_from_slice(&COMPACT_PIN_INDEX_VERSION.to_le_bytes());
        out.extend_from_slice(&self.map_id.to_le_bytes());
        out.extend_from_slice(&self.source_fingerprint);
        out.extend_from_slice(&(self.pins.len() as u32).to_le_bytes());
        out.extend_from_slice(&digest);
        out.extend_from_slice(&payload);
        out
    }

    pub fn decode_binary(bytes: &[u8]) -> CoreResult<Self> {
        if bytes.len() > MAX_PIN_INDEX_FILE_BYTES {
            return Err(CoreError::InvalidData(format!(
                "pin index exceeds size cap {MAX_PIN_INDEX_FILE_BYTES}"
            )));
        }
        if bytes.len() < BINARY_HEADER_LEN {
            return Err(CoreError::InvalidData("pin index header truncated".into()));
        }
        if bytes[0..8] != COMPACT_PIN_INDEX_MAGIC {
            return Err(CoreError::InvalidData("pin index magic mismatch".into()));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
        if version != COMPACT_PIN_INDEX_VERSION {
            return Err(CoreError::InvalidData(format!(
                "unsupported pin index version {version}"
            )));
        }
        let map_id = i32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
        if map_id <= 0 {
            return Err(CoreError::InvalidData(format!("invalid map_id {map_id}")));
        }
        let mut source_fingerprint = [0u8; 32];
        source_fingerprint.copy_from_slice(&bytes[16..48]);
        let pin_count = u32::from_le_bytes(bytes[48..52].try_into().expect("4 bytes")) as usize;
        if pin_count > MAX_COMPACT_PINS_PER_MAP {
            return Err(CoreError::InvalidData(format!(
                "pin index count {pin_count} exceeds limit"
            )));
        }
        let expected_payload = pin_count
            .checked_mul(PACKED_PIN_BYTES)
            .ok_or_else(|| CoreError::InvalidData("pin index payload overflow".into()))?;
        let expected_total = BINARY_HEADER_LEN
            .checked_add(expected_payload)
            .ok_or_else(|| CoreError::InvalidData("pin index total length overflow".into()))?;
        if bytes.len() != expected_total {
            return Err(CoreError::InvalidData("pin index length mismatch".into()));
        }

        let mut expected_sha = [0u8; 32];
        expected_sha.copy_from_slice(&bytes[52..84]);
        let payload = &bytes[BINARY_HEADER_LEN..];
        let actual_sha = sha256_bytes(payload);
        if actual_sha != expected_sha {
            return Err(CoreError::InvalidData("pin index SHA-256 mismatch".into()));
        }

        let mut pins = Vec::with_capacity(pin_count);
        for chunk in payload.as_chunks::<PACKED_PIN_BYTES>().0 {
            pins.push(CompactPin::read_packed(chunk)?);
        }
        pins.sort_unstable_by_key(|p| p.id);
        let before = pins.len();
        pins.dedup_by_key(|p| p.id);
        if pins.len() != before {
            return Err(CoreError::InvalidData("pin index contains duplicate pin IDs".into()));
        }
        Self::build_from_unique_pins(map_id, source_fingerprint, pins)
    }

    pub fn save_atomic(&self, path: &Path) -> CoreResult<()> {
        let encoded = self.encode_binary();
        if encoded.len() > MAX_PIN_INDEX_FILE_BYTES {
            return Err(CoreError::InvalidData(format!(
                "encoded pin index exceeds size cap {MAX_PIN_INDEX_FILE_BYTES}"
            )));
        }
        atomic_io::write_bytes_atomic(path, &encoded)
    }

    pub fn load_if_matching(
        path: &Path,
        expected_map_id: i32,
        expected_fingerprint: &[u8; 32],
    ) -> Option<Self> {
        let bytes = atomic_io::read_bytes_no_follow_bounded(path, MAX_PIN_INDEX_FILE_BYTES).ok()?;
        let idx = Self::decode_binary(&bytes).ok()?;
        if idx.map_id == expected_map_id && &idx.source_fingerprint == expected_fingerprint {
            Some(idx)
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn query_radius(
        &self,
        lat: f64,
        lng: f64,
        radius: f64,
        active_labels: &BTreeSet<u32>,
        include_marked: bool,
        mut is_marked: impl FnMut(u64) -> bool,
        max_results: usize,
    ) -> Vec<CompactPin> {
        if active_labels.is_empty()
            || max_results == 0
            || !lat.is_finite()
            || !lng.is_finite()
            || !radius.is_finite()
            || radius <= 0.0
        {
            return Vec::new();
        }
        let r2 = radius * radius;
        let cy0 = cell_coord_f64(lat - radius);
        let cy1 = cell_coord_f64(lat + radius);
        let cx0 = cell_coord_f64(lng - radius);
        let cx1 = cell_coord_f64(lng + radius);

        let mut hits: Vec<(f64, CompactPin)> = Vec::new();
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                let Some(&(off, len)) = self.cells.get(&(cy, cx)) else {
                    continue;
                };
                let slice = &self.pins[off as usize..(off as usize + len as usize)];
                for &p in slice {
                    if !p.is_visible() || !active_labels.contains(&p.label_id) {
                        continue;
                    }
                    let dy = f64::from(p.lat) - lat;
                    let dx = f64::from(p.lng) - lng;
                    let d2 = dx * dx + dy * dy;
                    if d2 > r2 {
                        continue;
                    }
                    if !include_marked && is_marked(p.id) {
                        continue;
                    }
                    hits.push((d2, p));
                }
            }
        }
        hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
        hits.truncate(max_results);
        hits.into_iter().map(|(_, p)| p).collect()
    }

    pub fn query_rect(
        &self,
        min_lat: f64,
        max_lat: f64,
        min_lng: f64,
        max_lng: f64,
        active_labels: &BTreeSet<u32>,
        max_results: usize,
    ) -> Vec<CompactPin> {
        if active_labels.is_empty()
            || max_results == 0
            || !min_lat.is_finite()
            || !max_lat.is_finite()
            || !min_lng.is_finite()
            || !max_lng.is_finite()
            || max_lat < min_lat
            || max_lng < min_lng
        {
            return Vec::new();
        }
        let cy0 = cell_coord_f64(min_lat);
        let cy1 = cell_coord_f64(max_lat);
        let cx0 = cell_coord_f64(min_lng);
        let cx1 = cell_coord_f64(max_lng);

        let mut out: Vec<CompactPin> = Vec::new();
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                let Some(&(off, len)) = self.cells.get(&(cy, cx)) else {
                    continue;
                };
                let slice = &self.pins[off as usize..(off as usize + len as usize)];
                for &p in slice {
                    if !p.is_visible() || !active_labels.contains(&p.label_id) {
                        continue;
                    }
                    let plat = f64::from(p.lat);
                    let plng = f64::from(p.lng);
                    if plat >= min_lat && plat <= max_lat && plng >= min_lng && plng <= max_lng {
                        out.push(p);
                        if out.len() >= max_results {
                            out.sort_unstable_by_key(|pin| pin.id);
                            return out;
                        }
                    }
                }
            }
        }
        out.sort_unstable_by_key(|pin| pin.id);
        out
    }
}

/// Sanitized HoYoLAB category tree node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelNode {
    pub id: u32,
    pub parent_id: u32,
    pub name: String,
    pub icon_url: String,
    #[serde(default)]
    pub children: Vec<LabelNode>,
}

/// Bounded category tree parsed from HoYoLAB `/v1/map/label/tree`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LabelTree {
    pub roots: Vec<LabelNode>,
    #[serde(skip)]
    name_index: HashMap<u32, String>,
    #[serde(skip)]
    icon_index: HashMap<u32, String>,
}

impl PartialEq for LabelTree {
    fn eq(&self, other: &Self) -> bool {
        self.roots == other.roots
    }
}

impl Eq for LabelTree {}

fn sanitize_label_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sanitize_icon_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_trusted_hoyolab_url(trimmed, false) {
        trimmed.to_owned()
    } else {
        String::new()
    }
}

fn parse_label_node(
    val: &Value,
    parent_id: u32,
    depth: usize,
    node_count: &mut usize,
) -> CoreResult<Option<LabelNode>> {
    if depth > MAX_LABEL_TREE_DEPTH {
        return Err(CoreError::InvalidData(format!(
            "label tree exceeds max depth {MAX_LABEL_TREE_DEPTH}"
        )));
    }
    let Some(obj) = val.as_object() else {
        return Ok(None);
    };
    *node_count += 1;
    if *node_count > MAX_LABEL_TREE_NODES {
        return Err(CoreError::InvalidData(format!(
            "label tree exceeds max nodes {MAX_LABEL_TREE_NODES}"
        )));
    }
    let id = obj
        .get("id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse::<u64>().ok()))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let parsed_parent = obj
        .get("parent_id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse::<u64>().ok()))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(parent_id);
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(sanitize_label_name)
        .unwrap_or_default();
    let icon_url = obj
        .get("icon")
        .and_then(Value::as_str)
        .map(sanitize_icon_url)
        .unwrap_or_default();

    let mut children = Vec::new();
    if let Some(arr) = obj.get("children").and_then(Value::as_array) {
        for child in arr {
            if let Some(parsed) = parse_label_node(child, id, depth + 1, node_count)? {
                children.push(parsed);
            }
        }
    }
    Ok(Some(LabelNode {
        id,
        parent_id: parsed_parent,
        name,
        icon_url,
        children,
    }))
}

impl LabelTree {
    pub fn from_hoyolab_tree_json(val: &Value) -> CoreResult<Self> {
        let tree_arr = val
            .get("data")
            .and_then(|d| d.get("tree"))
            .or_else(|| val.get("tree"))
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidData("missing tree array in label tree JSON".into()))?;
        let mut node_count = 0usize;
        let mut roots = Vec::with_capacity(tree_arr.len());
        for entry in tree_arr {
            if let Some(node) = parse_label_node(entry, 0, 1, &mut node_count)? {
                roots.push(node);
            }
        }
        let mut tree = Self {
            roots,
            name_index: HashMap::new(),
            icon_index: HashMap::new(),
        };
        tree.rebuild_index();
        Ok(tree)
    }

    pub fn rebuild_index(&mut self) {
        self.name_index.clear();
        self.icon_index.clear();
        fn walk(
            nodes: &[LabelNode],
            names: &mut HashMap<u32, String>,
            icons: &mut HashMap<u32, String>,
        ) {
            for n in nodes {
                if n.id > 0 {
                    if !n.name.is_empty() {
                        names.entry(n.id).or_insert_with(|| n.name.clone());
                    }
                    if !n.icon_url.is_empty() {
                        icons.entry(n.id).or_insert_with(|| n.icon_url.clone());
                    }
                }
                walk(&n.children, names, icons);
            }
        }
        walk(&self.roots, &mut self.name_index, &mut self.icon_index);
    }

    pub fn lookup_name(&self, label_id: u32) -> Option<&str> {
        if let Some(name) = self.name_index.get(&label_id) {
            return Some(name.as_str());
        }
        if !self.name_index.is_empty() || self.roots.is_empty() {
            return None;
        }
        fn find(nodes: &[LabelNode], label_id: u32) -> Option<&str> {
            for n in nodes {
                if n.id == label_id && !n.name.is_empty() {
                    return Some(&n.name);
                }
                if let Some(found) = find(&n.children, label_id) {
                    return Some(found);
                }
            }
            None
        }
        find(&self.roots, label_id)
    }

    pub fn lookup_icon_url(&self, label_id: u32) -> Option<&str> {
        if let Some(url) = self.icon_index.get(&label_id) {
            return Some(url.as_str());
        }
        if !self.icon_index.is_empty() || self.roots.is_empty() {
            return None;
        }
        fn find(nodes: &[LabelNode], label_id: u32) -> Option<&str> {
            for n in nodes {
                if n.id == label_id && !n.icon_url.is_empty() {
                    return Some(&n.icon_url);
                }
                if let Some(found) = find(&n.children, label_id) {
                    return Some(found);
                }
            }
            None
        }
        find(&self.roots, label_id)
    }

    pub fn node_count(&self) -> usize {
        fn count(nodes: &[LabelNode]) -> usize {
            nodes.iter().map(|n| 1 + count(&n.children)).sum()
        }
        count(&self.roots)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterPreset {
    pub name: String,
    pub map_id: i32,
    pub label_ids: BTreeSet<u32>,
}

/// Persisted local filter selection & presets for No-Browser mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFilterState {
    pub schema_version: u32,
    #[serde(default)]
    pub active_labels_by_map: BTreeMap<i32, BTreeSet<u32>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub explicitly_cleared_maps: BTreeSet<i32>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub user_edited_maps: BTreeSet<i32>,
    #[serde(default)]
    pub focus_keys_by_map: BTreeMap<i32, BTreeSet<String>>,
    #[serde(default)]
    pub presets: Vec<FilterPreset>,
    #[serde(default)]
    pub show_marked_on_radar: bool,
}

impl Default for LocalFilterState {
    fn default() -> Self {
        Self {
            schema_version: LOCAL_FILTER_SCHEMA_VERSION,
            active_labels_by_map: BTreeMap::new(),
            explicitly_cleared_maps: BTreeSet::new(),
            user_edited_maps: BTreeSet::new(),
            focus_keys_by_map: BTreeMap::new(),
            presets: Vec::new(),
            show_marked_on_radar: false,
        }
    }
}

fn sanitize_preset_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_PRESET_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

impl LocalFilterState {
    pub fn sanitize(&mut self) {
        self.schema_version = LOCAL_FILTER_SCHEMA_VERSION;
        self.active_labels_by_map.retain(|&mid, _| mid > 0);
        for ids in self.active_labels_by_map.values_mut() {
            ids.remove(&0);
            if ids.len() > MAX_ACTIVE_LABELS_PER_MAP {
                let keep: BTreeSet<u32> = ids.iter().copied().take(MAX_ACTIVE_LABELS_PER_MAP).collect();
                *ids = keep;
            }
        }
        self.explicitly_cleared_maps.retain(|&mid| {
            mid > 0
                && !self
                    .active_labels_by_map
                    .get(&mid)
                    .is_some_and(|s| !s.is_empty())
        });
        self.user_edited_maps.retain(|&mid| mid > 0);
        self.focus_keys_by_map.retain(|&mid, keys| {
            keys.retain(|k| !k.trim().is_empty() && k.len() <= 64);
            if keys.len() > MAX_ACTIVE_LABELS_PER_MAP {
                let keep: BTreeSet<String> = keys.iter().take(MAX_ACTIVE_LABELS_PER_MAP).cloned().collect();
                *keys = keep;
            }
            mid > 0 && !keys.is_empty()
        });
        self.presets.truncate(MAX_FILTER_PRESETS);
        self.presets.retain_mut(|p| {
            p.name = sanitize_preset_name(&p.name);
            p.label_ids.remove(&0);
            if p.label_ids.len() > MAX_ACTIVE_LABELS_PER_MAP {
                p.label_ids = p.label_ids.iter().copied().take(MAX_ACTIVE_LABELS_PER_MAP).collect();
            }
            p.map_id > 0 && !p.name.is_empty()
        });
    }

    pub fn active_labels(&self, map_id: i32) -> BTreeSet<u32> {
        self.active_labels_by_map
            .get(&map_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the effective active label set for offline viewing/tracking on `map_id`.
    /// Unvisited sub-maps inherit Teyvat (`map_id = 2`) global category IDs (or the first
    /// non-empty map entry) unless the user explicitly cleared filters on `map_id`.
    pub fn effective_active_labels(&self, map_id: i32) -> BTreeSet<u32> {
        if let Some(s) = self.active_labels_by_map.get(&map_id)
            && !s.is_empty()
        {
            return s.clone();
        }
        if self.explicitly_cleared_maps.contains(&map_id) {
            return BTreeSet::new();
        }
        if let Some(teyvat) = self.active_labels_by_map.get(&2)
            && !teyvat.is_empty()
        {
            return teyvat.clone();
        }
        self.active_labels_by_map
            .values()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_active_labels(&mut self, map_id: i32, labels: BTreeSet<u32>) -> CoreResult<usize> {
        if map_id <= 0 {
            return Err(CoreError::InvalidArgument(format!("invalid map_id: {map_id}")));
        }
        let cleaned: BTreeSet<u32> = labels
            .into_iter()
            .filter(|&id| id > 0)
            .take(MAX_ACTIVE_LABELS_PER_MAP)
            .collect();
        let count = cleaned.len();
        self.user_edited_maps.insert(map_id);
        if cleaned.is_empty() {
            self.active_labels_by_map.remove(&map_id);
            self.explicitly_cleared_maps.insert(map_id);
        } else {
            self.active_labels_by_map.insert(map_id, cleaned);
            self.explicitly_cleared_maps.remove(&map_id);
        }
        Ok(count)
    }

    /// Updates `map_id` from a live Web Map sync, clearing manual-edit and explicit-clear flags.
    /// Returns `Ok(true)` if the stored labels or flags changed.
    pub fn set_web_synced_labels(
        &mut self,
        map_id: i32,
        labels: BTreeSet<u32>,
    ) -> CoreResult<bool> {
        if map_id <= 0 {
            return Err(CoreError::InvalidArgument(format!("invalid map_id: {map_id}")));
        }
        let cleaned: BTreeSet<u32> = labels
            .into_iter()
            .filter(|&id| id > 0)
            .take(MAX_ACTIVE_LABELS_PER_MAP)
            .collect();
        let expected = (!cleaned.is_empty()).then_some(&cleaned);
        let changed = self.active_labels_by_map.get(&map_id) != expected
            || self.user_edited_maps.contains(&map_id)
            || self.explicitly_cleared_maps.contains(&map_id);
        self.user_edited_maps.remove(&map_id);
        self.explicitly_cleared_maps.remove(&map_id);
        if cleaned.is_empty() {
            self.active_labels_by_map.remove(&map_id);
        } else {
            self.active_labels_by_map.insert(map_id, cleaned);
        }
        Ok(changed)
    }

    pub fn focus_keys(&self, map_id: i32) -> BTreeSet<String> {
        self.focus_keys_by_map
            .get(&map_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_focus_keys(&mut self, map_id: i32, keys: BTreeSet<String>) {
        if map_id <= 0 {
            return;
        }
        let cleaned: BTreeSet<String> = keys
            .into_iter()
            .filter(|k| !k.trim().is_empty() && k.len() <= 64)
            .take(MAX_ACTIVE_LABELS_PER_MAP)
            .collect();
        if cleaned.is_empty() {
            self.focus_keys_by_map.remove(&map_id);
        } else {
            self.focus_keys_by_map.insert(map_id, cleaned);
        }
    }

    pub fn active_counts_summary(&self) -> BTreeMap<i32, usize> {
        self.active_labels_by_map
            .iter()
            .map(|(&mid, set)| (mid, set.len()))
            .collect()
    }

    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = atomic_io::read_to_string_no_follow_bounded(path, MAX_FILTER_FILE_BYTES) else {
            return Self::default();
        };
        let Ok(mut state) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        state.sanitize();
        state
    }

    pub fn save_atomic(&self, path: &Path) -> CoreResult<()> {
        let mut clean = self.clone();
        clean.sanitize();
        atomic_io::write_json_atomic(path, &clean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_core_local_pins_{label}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compact_pin_size_and_underground_parity() {
        assert!(std::mem::size_of::<CompactPin>() <= 32);
        assert!(!CompactPin::compute_is_underground(0, 0, 0, 0));
        assert!(!CompactPin::compute_is_underground(0, 0, 0, 2));
        assert!(CompactPin::compute_is_underground(0, 0, 0, 1));
        assert!(CompactPin::compute_is_underground(0, 0, 0, 3));
        assert!(CompactPin::compute_is_underground(12, 0, 0, 0));
        assert!(CompactPin::compute_is_underground(0, 7, 0, 2));
        assert!(CompactPin::compute_is_underground(0, 0, -1, 0));

        let p = CompactPin::new(107810, -7185.25, -5075.5, 77, 119, 150, 2, -2, 3, true);
        assert_eq!(p.z_level(), -2);
        assert_eq!(p.icon_sign(), 3);
        assert!(p.is_underground());
        assert!(p.is_visible());
    }

    #[test]
    fn binary_roundtrip_and_tamper_rejection() {
        let fp = sha256_bytes(b"fixture-json-v1");
        let pins = vec![
            CompactPin::new(10, -7185.0, -5075.0, 5, 0, 0, 1, 0, 0, true),
            CompactPin::new(20, -7180.0, -5070.0, 5, 119, 150, 2, 1, 1, true),
            CompactPin::new(30, -7175.0, -5065.0, 44, 0, 0, 3, 0, 2, true),
            CompactPin::new(40, f32::NAN, 0.0, 5, 0, 0, 1, 0, 0, true),
            CompactPin::new(0, 1.0, 2.0, 5, 0, 0, 1, 0, 0, true),
        ];
        let idx = CompactPinIndex::from_pins(2, fp, pins).unwrap();
        assert_eq!(idx.pin_count(), 3);
        assert_eq!(idx.get_by_id(20).unwrap().floor_id, 150);
        assert!(!idx.get_by_id(30).unwrap().is_underground());

        let enc = idx.encode_binary();
        let dec = CompactPinIndex::decode_binary(&enc).unwrap();
        assert_eq!(dec.map_id(), 2);
        assert_eq!(dec.pin_count(), 3);
        assert_eq!(dec.source_fingerprint(), &fp);

        // Tamper payload byte -> SHA-256 mismatch rejected
        let mut tampered = enc.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(CompactPinIndex::decode_binary(&tampered).is_err());

        // Bad magic -> rejected
        let mut bad_magic = enc.clone();
        bad_magic[0] = b'X';
        assert!(CompactPinIndex::decode_binary(&bad_magic).is_err());

        // Oversized pin_count header -> rejected before allocating
        let mut bad_count = enc.clone();
        bad_count[48..52].copy_from_slice(&((MAX_COMPACT_PINS_PER_MAP as u32) + 1).to_le_bytes());
        assert!(CompactPinIndex::decode_binary(&bad_count).is_err());

        // Truncated header -> rejected
        assert!(CompactPinIndex::decode_binary(&enc[..10]).is_err());

        // Atomic save + fingerprint match check
        let dir = temp_dir("bin_rt");
        let bin_path = dir.join("pin_index_m2_v1.bin");
        idx.save_atomic(&bin_path).unwrap();
        assert!(CompactPinIndex::load_if_matching(&bin_path, 2, &fp).is_some());
        assert!(CompactPinIndex::load_if_matching(&bin_path, 7, &fp).is_none());
        let other_fp = sha256_bytes(b"fixture-json-v2");
        assert!(CompactPinIndex::load_if_matching(&bin_path, 2, &other_fp).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_radius_is_deterministic_and_honors_empty_filter() {
        let fp = sha256_bytes(b"q");
        let pins = vec![
            CompactPin::new(2, 10.0, 0.0, 5, 0, 0, 1, 0, 0, true),
            CompactPin::new(1, 10.0, 0.0, 5, 0, 0, 1, 0, 0, true),
            CompactPin::new(3, 20.0, 0.0, 5, 0, 0, 1, 0, 0, false),
            CompactPin::new(4, 5.0, 0.0, 44, 0, 0, 1, 0, 0, true),
        ];
        let idx = CompactPinIndex::from_pins(2, fp, pins).unwrap();
        let empty = BTreeSet::new();
        assert!(idx.query_radius(0.0, 0.0, 100.0, &empty, true, |_| false, 50).is_empty());

        let mut active = BTreeSet::new();
        active.insert(5);
        let hits = idx.query_radius(0.0, 0.0, 100.0, &active, false, |id| id == 1, 50);
        assert_eq!(hits.iter().map(|p| p.id).collect::<Vec<_>>(), vec![2]);
        let all_hits = idx.query_radius(0.0, 0.0, 100.0, &active, true, |id| id == 1, 50);
        assert_eq!(all_hits.iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 2]);
        assert!(idx.query_radius(f64::NAN, 0.0, 100.0, &active, true, |_| false, 50).is_empty());
    }

    #[test]
    fn label_tree_enforces_depth_nodes_and_trusted_icon_urls() {
        let raw = serde_json::json!({
            "retcode": 0,
            "data": {
                "tree": [{
                    "id": 1,
                    "name": "Category\u{0007} One",
                    "icon": "https://evil.example/icon.png",
                    "children": [{
                        "id": 5,
                        "name": "Anemoculus",
                        "icon": "https://act-webstatic.hoyoverse.com/map_manage/a.png",
                        "children": []
                    }]
                }]
            }
        });
        let tree = LabelTree::from_hoyolab_tree_json(&raw).unwrap();
        assert_eq!(tree.node_count(), 2);
        assert_eq!(tree.lookup_name(1), Some("Category One"));
        assert_eq!(tree.lookup_icon_url(1), None);
        assert_eq!(
            tree.lookup_icon_url(5),
            Some("https://act-webstatic.hoyoverse.com/map_manage/a.png")
        );

        let mut deep = serde_json::json!({"id": 99, "name": "Leaf", "children": []});
        for i in 0..=MAX_LABEL_TREE_DEPTH {
            deep = serde_json::json!({"id": i, "name": "N", "children": [deep]});
        }
        let wrapped = serde_json::json!({"data": {"tree": [deep]}});
        assert!(LabelTree::from_hoyolab_tree_json(&wrapped).is_err());
    }

    #[test]
    fn local_filter_state_sanitizes_and_persists_atomically() {
        let dir = temp_dir("filters");
        let path = dir.join("local_filters.json");
        let mut st = LocalFilterState::default();
        st.set_active_labels(2, [5, 44, 0].into_iter().collect()).unwrap();
        st.presets.push(FilterPreset {
            name: "  Oculi\nHunt  ".into(),
            map_id: 2,
            label_ids: [5].into_iter().collect(),
        });
        st.save_atomic(&path).unwrap();
        let loaded = LocalFilterState::load_or_default(&path);
        assert_eq!(loaded.active_labels(2), [5, 44].into_iter().collect());
        assert_eq!(loaded.presets[0].name, "OculiHunt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_filter_state_inherits_teyvat_labels_on_unvisited_submaps_and_respects_explicit_clear() {
        let mut st = LocalFilterState::default();
        st.set_active_labels(2, [17, 44].into_iter().collect())
            .unwrap();
        assert!(st.active_labels(37).is_empty());
        assert_eq!(
            st.effective_active_labels(37),
            [17, 44].into_iter().collect()
        );

        // Explicit clear on sub-map 37 persists and stops inheriting from map 2.
        st.set_active_labels(37, BTreeSet::new()).unwrap();
        assert!(st.explicitly_cleared_maps.contains(&37));
        assert!(st.effective_active_labels(37).is_empty());

        let json = serde_json::to_string(&st).unwrap();
        let mut reloaded: LocalFilterState = serde_json::from_str(&json).unwrap();
        reloaded.sanitize();
        assert!(reloaded.effective_active_labels(37).is_empty());
        assert_eq!(
            reloaded.effective_active_labels(36),
            [17, 44].into_iter().collect()
        );

        // Setting non-empty labels on 37 clears the explicit-clear tombstone.
        reloaded
            .set_active_labels(37, [5].into_iter().collect())
            .unwrap();
        assert!(!reloaded.explicitly_cleared_maps.contains(&37));
        assert_eq!(
            reloaded.effective_active_labels(37),
            [5].into_iter().collect()
        );
    }

    #[test]
    fn local_filter_state_web_sync_respects_user_edited_maps_and_persists_flag() {
        let mut st = LocalFilterState::default();
        st.set_active_labels(2, [17, 44].into_iter().collect())
            .unwrap();
        assert!(st.user_edited_maps.contains(&2));

        let json = serde_json::to_string(&st).unwrap();
        let mut reloaded: LocalFilterState = serde_json::from_str(&json).unwrap();
        reloaded.sanitize();
        assert!(reloaded.user_edited_maps.contains(&2));
        assert_eq!(reloaded.active_labels(2), [17, 44].into_iter().collect());

        // Same labels still return true because user_edited_maps is cleared.
        assert!(
            reloaded
                .set_web_synced_labels(2, [17, 44].into_iter().collect())
                .unwrap()
        );
        assert!(!reloaded.user_edited_maps.contains(&2));
        assert!(!reloaded.explicitly_cleared_maps.contains(&2));

        // Identical subsequent web sync is a no-op.
        assert!(
            !reloaded
                .set_web_synced_labels(2, [17, 44].into_iter().collect())
                .unwrap()
        );

        // Changed web sync updates labels and returns true.
        assert!(
            reloaded
                .set_web_synced_labels(2, [23].into_iter().collect())
                .unwrap()
        );
        assert_eq!(reloaded.active_labels(2), [23].into_iter().collect());
    }

    #[test]
    fn query_matching_pins_filters_area_and_marked_before_cap() {
        let fp = sha256_bytes(b"area-cap-parity");
        let mut pins = Vec::with_capacity(3_600);
        // 3,000 northern Mondstadt pins (area_id = 1, lat = -4000) — half marked, half unmarked.
        for i in 1..=3_000u64 {
            pins.push(CompactPin::new(i, -4000.0 + (i as f32 * 0.1), 0.0, 17, 0, 0, 1, 0, 0, true));
        }
        // 600 southern Liyue pins (area_id = 2, lat = +1715 — exact area truncated by old 2500 cap!).
        for i in 3_001..=3_600u64 {
            pins.push(CompactPin::new(i, 1715.0 + ((i - 3000) as f32 * 0.1), 500.0, 17, 0, 0, 2, 0, 0, true));
        }
        let idx = CompactPinIndex::from_pins(2, fp, pins).unwrap();
        let active: BTreeSet<u32> = [17].into_iter().collect();

        // Scoped to Liyue (area_id = 2): must return all 600 southern pins with zero northern leakage.
        let liyue_all = idx.query_matching_pins(&active, Some(2), true, |_| false, 2_500);
        assert_eq!(liyue_all.len(), 600);
        assert!(liyue_all.iter().all(|p| p.area_id == 2 && p.id >= 3_001));
        assert_eq!(idx.label_counts_for_area(Some(2)).get(&17).copied(), Some(600));
        assert_eq!(idx.label_counts_for_area(Some(1)).get(&17).copied(), Some(3_000));

        // Unscoped with marked pins excluded BEFORE cap: all 1,500 unmarked Mondstadt + 600 Liyue = 2,100 <= 2,500!
        let unmarked = idx.query_matching_pins(&active, None, false, |id| id <= 1_500, 2_500);
        assert_eq!(unmarked.len(), 2_100);
        assert_eq!(unmarked.iter().filter(|p| p.area_id == 2).count(), 600);
    }
}
