//! Canonical Route Document schema (`.ghroute.json` v1), pluggable adapters
//! (HoYoLAB community/share routes + portable JSON), graph linearization,
//! waypoint/underground enrichment via `MultimapDb`, and local route library I/O.

use crate::atomic_io;
use crate::multimap::{MultimapDb, WaypointEntry};
use crate::tsp_route::{MAX_TSP_PINS, TspCoordInput, TspId, TspPinInput, TspPlanOptions, plan_route};
use crate::{CoreError, CoreResult, WORLD_ANCHOR_Y_OFFSET};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const ROUTE_FORMAT: &str = "genshin-helper-route";
pub const ROUTE_SCHEMA_VERSION: u32 = 1;
pub const MAX_ROUTE_SECTIONS: usize = 256;
pub const MAX_ROUTE_NODES: usize = 10_000;
pub const MAX_ROUTE_RELATIONS: usize = 50_000;

pub const TELEPORT_LABEL_IDS: &[i32] = &[2, 3, 154];
const KNOWN_CAVE_WAYPOINT_LABELS: &[i32] = &[150, 167, 318, 426, 437, 499, 542, 650, 651];
const HOYOLAB_COLOR_PALETTE: [&str; 8] = [
    "#fde047", "#ffffff", "#4ade80", "#38bdf8", "#c084fc", "#f472b6", "#fb923c", "#f87171",
];

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteSource {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteStopKind {
    Teleport,
    Waypoint,
    #[default]
    Collectible,
}

impl RouteStopKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Teleport => "teleport",
            Self::Waypoint => "waypoint",
            Self::Collectible => "collectible",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteAnchor {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point_id: Option<String>,
    pub lat: f64,
    pub lng: f64,
    pub label_id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_id: Option<String>,
    pub floor_name: String,
    pub is_underground: bool,
    pub auto_suggested: bool,
}

impl Default for RouteAnchor {
    fn default() -> Self {
        Self {
            point_id: None,
            lat: 0.0,
            lng: 0.0,
            label_id: 3,
            floor_id: None,
            floor_name: String::new(),
            is_underground: false,
            auto_suggested: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteStop {
    pub id: String,
    pub kind: RouteStopKind,
    pub lat: f64,
    pub lng: f64,
    pub label_id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_id: Option<String>,
    pub floor_name: String,
    pub is_underground: bool,
    pub name: String,
    pub note: String,
    pub img_url: String,
    pub video_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_pin_id: Option<String>,
}

/// Validates an external guide pin ID, accepting only bounded ASCII HoYoLAB numeric IDs.
pub fn sanitize_guide_pin_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty() && trimmed.len() <= 24 && trimmed.bytes().all(|b| b.is_ascii_digit()))
        .then(|| trimmed.to_owned())
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteSection {
    pub index: usize,
    pub name: String,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_teleport: Option<RouteAnchor>,
    pub stops: Vec<RouteStop>,
    pub edges: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_name: Option<String>,
}

impl RouteSection {
    pub fn collectible_count(&self) -> usize {
        self.stops
            .iter()
            .filter(|s| s.kind == RouteStopKind::Collectible)
            .count()
    }

    pub fn focus_world(&self) -> Option<(f64, f64, bool, Option<String>, String)> {
        if let Some(ref anchor) = self.anchor_teleport {
            return Some((
                anchor.lat,
                anchor.lng,
                anchor.is_underground,
                anchor.floor_id.clone(),
                anchor.floor_name.clone(),
            ));
        }
        self.stops.first().map(|s| {
            (
                s.lat,
                s.lng,
                s.is_underground,
                s.floor_id.clone(),
                s.floor_name.clone(),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteDocument {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub description: String,
    pub map_id: i32,
    #[serde(default)]
    pub map_name: String,
    pub source: RouteSource,
    pub sections: Vec<RouteSection>,
    /// The BetterGI stops are on the ground. Files saved by older versions lack this and are moved once when loaded.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bgi_on_ground: bool,
}

impl Default for RouteDocument {
    fn default() -> Self {
        Self {
            format: ROUTE_FORMAT.to_owned(),
            version: ROUTE_SCHEMA_VERSION,
            title: String::new(),
            description: String::new(),
            map_id: 2,
            map_name: String::new(),
            source: RouteSource {
                provider: "manual".to_owned(),
                ..Default::default()
            },
            sections: Vec::new(),
            bgi_on_ground: false,
        }
    }
}

impl RouteDocument {
    pub fn normalize_and_enrich(&mut self, db: Option<&MultimapDb>) {
        if self.format.trim().is_empty() {
            self.format = ROUTE_FORMAT.to_owned();
        }
        if self.version == 0 {
            self.version = ROUTE_SCHEMA_VERSION;
        }
        if self.map_id <= 0 {
            self.map_id = 2;
        }
        self.map_name = self.map_name.trim().to_owned();
        if self.map_name.is_empty()
            && let Some(name) = db.and_then(|d| d.map_name(self.map_id))
        {
            self.map_name = name.to_owned();
        }
        if self.title.trim().is_empty() {
            self.title = format!("Route (Map {})", self.map_id);
        } else {
            self.title = self.title.trim().to_owned();
        }
        self.description = self.description.trim().to_owned();

        for (i, sec) in self.sections.iter_mut().enumerate() {
            sec.index = i;
            if sec.name.trim().is_empty() {
                sec.name = format!("Section {}", i + 1);
            } else {
                sec.name = sec.name.trim().to_owned();
            }
            let col = sec.color.trim();
            if !is_valid_hex_color(col) {
                sec.color = palette_color(i + 1, i);
            } else {
                sec.color = col.to_owned();
            }
            for stop in &mut sec.stops {
                enrich_stop_floor(stop, self.map_id, db);
            }
            if self.source.provider.eq_ignore_ascii_case("bettergi") {
                dedup_bettergi_section_collectibles(sec);
            }
            if sec.anchor_teleport.is_none() {
                sec.anchor_teleport = resolve_section_anchor(&sec.stops, self.map_id, db);
            }
            if let Some(ref mut an) = sec.area_name {
                let trimmed = an.trim();
                if trimmed.is_empty() {
                    sec.area_name = None;
                } else if trimmed.len() != an.len() {
                    *an = trimmed.to_owned();
                }
            }
            if let Some(d) = db {
                if sec.area_id.is_none()
                    && let Some((aid, aname)) = resolve_section_area(sec, self.map_id, d)
                {
                    sec.area_id = Some(aid);
                    if sec.area_name.is_none() {
                        sec.area_name = aname;
                    }
                } else if let Some(aid) = sec.area_id.filter(|&a| a > 0)
                    && sec.area_name.is_none()
                {
                    sec.area_name = lookup_section_area_name(d, self.map_id, aid);
                }
            }
        }
    }

    pub fn total_collectibles(&self) -> usize {
        self.sections.iter().map(RouteSection::collectible_count).sum()
    }

    pub fn suggested_filename(&self) -> String {
        let slug = sanitize_route_filename(&self.title);
        let map_str = self.map_id.to_string();
        let pid = self.source.path_id.as_deref().unwrap_or("");
        let hash = fnv1a32_parts(&[&self.title, &map_str, &self.source.provider, pid]);
        format!("{slug}-{hash:08x}.ghroute.json")
    }

    pub fn to_json_string_pretty(&self) -> CoreResult<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_value(&self) -> CoreResult<Value> {
        Ok(serde_json::to_value(self)?)
    }
}

/// Pluggable route format adapter so future formats (Kongying, BetterGI, etc.)
/// can plug in cleanly alongside HoYoLAB and `.ghroute.json`.
pub trait RouteAdapter {
    fn provider(&self) -> &'static str;
    fn parse(&self, raw: &Value, db: Option<&MultimapDb>) -> CoreResult<RouteDocument>;
}

const MAX_ROUTE_TITLE_BYTES: usize = 256;
const MAX_ROUTE_NOTE_BYTES: usize = 1_024;
const MAX_ROUTE_CUMULATIVE_TEXT_BYTES: usize = 8 * 1024 * 1024;

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].to_owned()
}

pub struct GhRouteJsonAdapter;

impl RouteAdapter for GhRouteJsonAdapter {
    fn provider(&self) -> &'static str {
        "ghroute"
    }

    fn parse(&self, raw: &Value, db: Option<&MultimapDb>) -> CoreResult<RouteDocument> {
        let candidate = raw.get("document").unwrap_or(raw);
        let obj = candidate
            .as_object()
            .ok_or_else(|| CoreError::InvalidData("Route JSON must be an object".to_owned()))?;
        let fmt = obj
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if fmt != ROUTE_FORMAT {
            return Err(CoreError::InvalidData(format!(
                "Unsupported route format '{fmt}'"
            )));
        }
        let mut doc: RouteDocument = serde_json::from_value(candidate.clone())?;
        if doc.version > ROUTE_SCHEMA_VERSION {
            return Err(CoreError::InvalidData(format!(
                "Unsupported route schema version {}",
                doc.version
            )));
        }
        if doc.sections.is_empty() {
            return Err(CoreError::InvalidData(
                "Route document contains no sections".to_owned(),
            ));
        }
        if doc.sections.len() > MAX_ROUTE_SECTIONS {
            return Err(CoreError::InvalidArgument(format!(
                "Route document exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
            )));
        }
        let total_stops: usize = doc.sections.iter().map(|s| s.stops.len()).sum();
        if total_stops > MAX_ROUTE_NODES {
            return Err(CoreError::InvalidArgument(format!(
                "Route document exceeds maximum stops ({total_stops} > {MAX_ROUTE_NODES})"
            )));
        }
        let mut total_edges: usize = 0;
        for sec in &doc.sections {
            total_edges = total_edges.saturating_add(sec.edges.len());
            if total_edges > MAX_ROUTE_RELATIONS {
                return Err(CoreError::InvalidArgument(format!(
                    "Route document exceeds maximum edges ({total_edges} > {MAX_ROUTE_RELATIONS})"
                )));
            }
            for &(u, v) in &sec.edges {
                if u >= sec.stops.len() || v >= sec.stops.len() {
                    return Err(CoreError::InvalidData(
                        "Route edge endpoint index out of bounds".to_owned(),
                    ));
                }
            }
            for stop in &sec.stops {
                if !stop.lat.is_finite() || !stop.lng.is_finite() {
                    return Err(CoreError::InvalidData(
                        "Route stop contains non-finite coordinates".to_owned(),
                    ));
                }
            }
        }
        if !doc.bgi_on_ground {
            let map_id = doc.map_id;
            for stop in doc.sections.iter_mut().flat_map(|s| &mut s.stops) {
                if stop.id.starts_with("bgi:")
                    && let Some((ax, ox, ay, oy)) = bettergi_pin_affine(map_id)
                    && let Some(ground) = bettergi_to_ground(map_id, (stop.lng - ox) / ax, (stop.lat - oy) / ay)
                {
                    (stop.lat, stop.lng) = ground;
                    doc.bgi_on_ground = true;
                }
            }
        }
        doc.normalize_and_enrich(db);
        Ok(doc)
    }
}

pub struct HoYoLabRouteAdapter;

#[derive(Debug, Clone)]
struct RawPointNode {
    key: String,
    bare_id: String,
    stop: RouteStop,
}

impl RouteAdapter for HoYoLabRouteAdapter {
    fn provider(&self) -> &'static str {
        "hoyolab"
    }

    fn parse(&self, raw: &Value, db: Option<&MultimapDb>) -> CoreResult<RouteDocument> {
        let root_obj = raw
            .as_object()
            .ok_or_else(|| CoreError::InvalidData("HoYoLAB route must be a JSON object".to_owned()))?;
        let payload = root_obj
            .get("payload")
            .or_else(|| root_obj.get("raw"))
            .unwrap_or(raw);
        let path_obj = locate_hoyolab_path_obj(payload)?;
        let raw_sections = path_obj
            .get("sections")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidData("Missing HoYoLAB path.sections".to_owned()))?;
        if raw_sections.is_empty() {
            return Err(CoreError::InvalidData(
                "HoYoLAB route contains no sections".to_owned(),
            ));
        }
        if raw_sections.len() > MAX_ROUTE_SECTIONS {
            return Err(CoreError::InvalidArgument(format!(
                "HoYoLAB route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
            )));
        }

        let explicit_map_id = opt_i64(
            root_obj
                .get("map_id")
                .or_else(|| payload.get("map_id"))
                .or_else(|| path_obj.get("map_id")),
        )
        .map(|v| v as i32)
        .filter(|&m| m > 0);
        let inferred_map_id = explicit_map_id.unwrap_or_else(|| infer_map_id_from_sections(raw_sections));

        let path_id = opt_str(
            root_obj
                .get("path_id")
                .or_else(|| path_obj.get("obj_id"))
                .or_else(|| path_obj.get("path_id")),
        );
        let share_url = opt_str(
            root_obj
                .get("share_url")
                .or_else(|| path_obj.get("share_url"))
                .or_else(|| path_obj.get("post_link")),
        );
        let title = opt_str(
            root_obj
                .get("title")
                .or_else(|| root_obj.get("path_name"))
                .or_else(|| path_obj.get("name"))
                .or_else(|| path_obj.get("path_name"))
                .or_else(|| path_obj.get("post_title")),
        )
        .unwrap_or_default();
        let description = opt_str(
            root_obj
                .get("description")
                .or_else(|| root_obj.get("content"))
                .or_else(|| path_obj.get("content")),
        )
        .unwrap_or_default();
        let author = opt_str(root_obj.get("author").or_else(|| path_obj.get("author")));

        let section_names: Vec<String> = root_obj
            .get("section_names")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|v| v.as_str().unwrap_or("").trim().to_owned())
                    .collect()
            })
            .unwrap_or_default();

        let label_names = build_label_name_map(root_obj);
        let mut sections = Vec::with_capacity(raw_sections.len());
        let mut cumulative_stops = 0usize;
        let mut cumulative_relations = 0usize;

        for (sec_idx, sec_val) in raw_sections.iter().enumerate() {
            let Some(sec_obj) = sec_val.as_object() else {
                continue;
            };
            let raw_sys = sec_obj
                .get("system_points")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let raw_cust = sec_obj
                .get("custom_points")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let raw_sec_total = raw_sys.saturating_add(raw_cust);
            if raw_sec_total > MAX_ROUTE_NODES * 2 {
                return Err(CoreError::InvalidArgument(format!(
                    "HoYoLAB route section raw point count exceeds maximum ({raw_sec_total})"
                )));
            }
            let color_id = opt_i64(sec_obj.get("color_id")).unwrap_or((sec_idx + 1) as i64);
            let explicit_color = opt_str(sec_obj.get("color"));
            let color = explicit_color
                .filter(|c| c.starts_with('#'))
                .unwrap_or_else(|| palette_color(color_id.max(1) as usize, sec_idx));

            let sec_name = section_names
                .get(sec_idx)
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| opt_str(sec_obj.get("name")))
                .unwrap_or_else(|| format!("Route Section {}", sec_idx + 1));

            let nodes = collect_section_nodes(sec_obj, inferred_map_id, &label_names, db);
            if nodes.is_empty() {
                continue;
            }
            cumulative_stops = cumulative_stops.saturating_add(nodes.len());
            if cumulative_stops > MAX_ROUTE_NODES {
                return Err(CoreError::InvalidArgument(format!(
                    "HoYoLAB route exceeds maximum cumulative stops ({cumulative_stops} > {MAX_ROUTE_NODES})"
                )));
            }
            let relations = sec_obj
                .get("relation")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            cumulative_relations = cumulative_relations.saturating_add(relations.len());
            if cumulative_relations > MAX_ROUTE_RELATIONS {
                return Err(CoreError::InvalidArgument(format!(
                    "HoYoLAB route exceeds maximum cumulative relations ({cumulative_relations} > {MAX_ROUTE_RELATIONS})"
                )));
            }
            let (mut stops, edges) = linearize_nodes(&nodes, relations);
            for stop in &mut stops {
                enrich_stop_floor(stop, inferred_map_id, db);
            }
            let anchor_teleport = resolve_section_anchor(&stops, inferred_map_id, db);

            sections.push(RouteSection {
                index: sections.len(),
                name: sec_name,
                color,
                anchor_teleport,
                stops,
                edges,
                ..Default::default()
            });
        }

        if sections.is_empty() {
            return Err(CoreError::InvalidData(
                "No valid stops found in HoYoLAB route".to_owned(),
            ));
        }

        let mut doc = RouteDocument {
            format: ROUTE_FORMAT.to_owned(),
            version: ROUTE_SCHEMA_VERSION,
            title,
            description,
            map_id: inferred_map_id,
            map_name: String::new(),
            source: RouteSource {
                provider: self.provider().to_owned(),
                path_id,
                share_url,
                author,
            },
            sections,
            ..Default::default()
        };
        doc.normalize_and_enrich(db);
        Ok(doc)
    }
}

/// Auto-detects route payload format (`.ghroute.json` v1, BetterGI pathing JSON, or HoYoLAB `get_share_map_spots`).
pub fn parse_route_auto(raw: &Value, db: Option<&MultimapDb>) -> CoreResult<RouteDocument> {
    let gh_candidate = raw
        .get("document")
        .or_else(|| raw.get("raw"))
        .unwrap_or(raw);
    if gh_candidate
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|f| f.trim() == ROUTE_FORMAT)
    {
        return GhRouteJsonAdapter.parse(gh_candidate, db);
    }
    if gh_candidate
        .get("positions")
        .is_some_and(Value::is_array)
    {
        return BetterGiRouteAdapter.parse(gh_candidate, db);
    }
    HoYoLabRouteAdapter.parse(raw, db)
}

/// Validates an exact `https://act.hoyolab.com/` origin (no userinfo, no custom port, no host suffix spoofing,
/// bounded length, and no control/whitespace/HTML/backslash characters).
pub fn is_strict_hoyolab_web_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '\'' | '<' | '>'))
    {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    if !authority.eq_ignore_ascii_case("act.hoyolab.com") {
        return false;
    }
    matches!(rest.as_bytes().get(authority_end), Some(b'/') | Some(b'?') | Some(b'#') | None)
}

/// Extracts `(map_id, share_id)` from HoYoLAB Interactive Map share URLs such as
/// `https://act.hoyolab.com/ys/app/interactive-map/index.html?...#/map/2?share_id=...&share_type=path`.
pub fn parse_hoyolab_route_share_url(raw_url: &str) -> Option<(i32, String)> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || !is_strict_hoyolab_web_url(trimmed) {
        return None;
    }
    let map_id = extract_hash_map_id(trimmed).unwrap_or(2);
    let share_id = extract_query_param(trimmed, "share_id")?;
    if share_id.is_empty() || share_id.len() > 128 {
        return None;
    }
    if !share_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some((map_id, share_id))
}

fn fnv1a32_parts(parts: &[&str]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            h ^= 0x1f;
            h = h.wrapping_mul(0x0100_0193);
        }
        for &b in part.as_bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
    }
    h
}

/// Folds Vietnamese vowels/đ and common Latin diacritics (including Romaji macrons) into lowercase
/// ASCII while preserving non-Latin scripts (Japanese, Chinese, Korean, etc.) lowercased.
pub fn fold_latin_diacritics_to_ascii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        // Drop combining diacritical marks so decomposed UTF-8 (NFD) also folds cleanly.
        if matches!(ch, '\u{0300}'..='\u{036F}') {
            continue;
        }
        let mapped = match ch {
            'á' | 'à' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ấ' | 'ầ'
            | 'ẩ' | 'ẫ' | 'ậ' | 'ä' | 'å' | 'ā' | 'Á' | 'À' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ắ' | 'Ằ'
            | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ấ' | 'Ầ' | 'Ẩ' | 'Ẫ' | 'Ậ' | 'Ä' | 'Å' | 'Ā' => Some("a"),
            'æ' | 'Æ' => Some("ae"),
            'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => Some("c"),
            'đ' | 'Đ' | 'ð' | 'Ð' => Some("d"),
            'é' | 'è' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' | 'ë' | 'ē' | 'ě'
            | 'É' | 'È' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ế' | 'Ề' | 'Ể' | 'Ễ' | 'Ệ' | 'Ë' | 'Ē'
            | 'Ě' => Some("e"),
            'í' | 'ì' | 'ỉ' | 'ĩ' | 'ị' | 'î' | 'ï' | 'ī' | 'Í' | 'Ì' | 'Ỉ' | 'Ĩ' | 'Ị' | 'Î'
            | 'Ï' | 'Ī' => Some("i"),
            'ł' | 'Ł' => Some("l"),
            'ñ' | 'ń' | 'ň' | 'Ñ' | 'Ń' | 'Ň' => Some("n"),
            'ó' | 'ò' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ớ' | 'ờ'
            | 'ở' | 'ỡ' | 'ợ' | 'ö' | 'ø' | 'ō' | 'Ó' | 'Ò' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ố' | 'Ồ'
            | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ớ' | 'Ờ' | 'Ở' | 'Ỡ' | 'Ợ' | 'Ö' | 'Ø' | 'Ō' => Some("o"),
            'œ' | 'Œ' => Some("oe"),
            'ř' | 'Ř' => Some("r"),
            'š' | 'ś' | 'Š' | 'Ś' => Some("s"),
            'ß' => Some("ss"),
            'ú' | 'ù' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' | 'û' | 'ü' | 'ū'
            | 'Ú' | 'Ù' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ứ' | 'Ừ' | 'Ử' | 'Ữ' | 'Ự' | 'Û' | 'Ü'
            | 'Ū' => Some("u"),
            'ý' | 'ỳ' | 'ỷ' | 'ỹ' | 'ỵ' | 'ÿ' | 'Ý' | 'Ỳ' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'Ÿ' => Some("y"),
            'ž' | 'ź' | 'ż' | 'Ž' | 'Ź' | 'Ż' => Some("z"),
            _ => None,
        };
        if let Some(rep) = mapped {
            out.push_str(rep);
        } else if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

pub fn sanitize_route_filename(title: &str) -> String {
    let folded = fold_latin_diacritics_to_ascii(title);
    let mut out = String::with_capacity(folded.len().min(40));
    let mut prev_sep = false;
    for ch in folded.trim().chars() {
        if out.len() >= 40 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if (ch.is_whitespace() || matches!(ch, '-' | '_' | '.'))
            && !prev_sep
            && !out.is_empty()
        {
            out.push('-');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "route".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn is_repeatable_farm_doc(doc: &RouteDocument) -> bool {
    if doc.source.provider.eq_ignore_ascii_case("bettergi") {
        return true;
    }
    let mut has_collectible = false;
    for sec in &doc.sections {
        for stop in &sec.stops {
            if stop.kind == RouteStopKind::Collectible {
                has_collectible = true;
                if !stop.id.starts_with("bgi:") {
                    return false;
                }
            }
        }
    }
    has_collectible
}

pub fn infer_respawn_hours(path_id: &str, title: &str, repeatable: bool) -> Option<u32> {
    if !repeatable {
        return None;
    }
    let hay = format!("{} {}", path_id, title).to_lowercase();
    const ARTIFACT_KEYS: &[&str] = &[
        "artifact",
        "investigation",
        "dogfood",
        "fodder",
        "di vat",
        "di vật",
        "tdv",
        "圣遗物",
        "狗粮",
        "聖遺物",
        "артефакт",
    ];
    if ARTIFACT_KEYS.iter().any(|k| hay.contains(k)) {
        return Some(12);
    }
    const MORA_KEYS: &[&str] = &[
        "mora",
        "elite",
        "monster",
        "mob",
        "quai",
        "quái",
        "锄地",
        "精英",
        "摩拉",
        "モラ",
        "精鋭",
        "мора",
        "элит",
    ];
    if MORA_KEYS.iter().any(|k| hay.contains(k)) {
        return Some(24);
    }
    const MINERAL_KEYS: &[&str] = &[
        "mineral",
        "crystal",
        "ore",
        "mining",
        "quang",
        "quặng",
        "khoang",
        "khoáng",
        "矿",
        "水晶",
        "鉱石",
        "руда",
        "кристалл",
    ];
    if MINERAL_KEYS.iter().any(|k| hay.contains(k)) {
        return Some(72);
    }
    Some(48)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRouteMeta {
    pub filename: String,
    pub title: String,
    pub map_id: i32,
    pub section_count: usize,
    pub collectible_count: usize,
    pub provider: String,
    pub modified_ms: u64,
    #[serde(default)]
    pub done_count: usize,
    #[serde(default)]
    pub active_section_idx: usize,
    #[serde(default)]
    pub last_used_ms: u64,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub repeatable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub respawn_hours: Option<u32>,
    #[serde(default)]
    pub last_completed_at_ms: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub section_completed_at_ms: BTreeMap<usize, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedRouteEntry {
    pub active_section_idx: usize,
    pub collected_ids: Vec<String>,
    pub passed_waypoints: Vec<(usize, String)>,
    pub updated_at_ms: u64,
    pub last_reset_ms: u64,
    pub total_collectibles: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub section_completed_at_ms: BTreeMap<usize, u64>,
}

pub const PERSISTED_ROUTE_STATE_VERSION: u32 = 1;
const MAX_PERSISTED_PROGRESS_ENTRIES: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedRouteState {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_inline_doc: Option<RouteDocument>,
    pub progress_by_key: BTreeMap<String, PersistedRouteEntry>,
}

impl Default for PersistedRouteState {
    fn default() -> Self {
        Self {
            version: PERSISTED_ROUTE_STATE_VERSION,
            active_filename: None,
            active_inline_doc: None,
            progress_by_key: BTreeMap::new(),
        }
    }
}

pub fn load_persisted_route_state(path: &Path) -> PersistedRouteState {
    if !path.exists() {
        return PersistedRouteState::default();
    }
    let Ok(mut file) = atomic_io::open_file_no_follow_read(path) else {
        return PersistedRouteState::default();
    };
    let mut raw = String::new();
    if std::io::Read::read_to_string(&mut file, &mut raw).is_err() {
        return PersistedRouteState::default();
    }
    let mut parsed: PersistedRouteState = serde_json::from_str(&raw).unwrap_or_default();
    if parsed.version == 0 {
        parsed.version = PERSISTED_ROUTE_STATE_VERSION;
    }
    parsed
}

pub fn save_persisted_route_state(path: &Path, state: &PersistedRouteState) -> CoreResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        atomic_io::create_dir_all_no_reparse(parent)?;
    }
    let mut trimmed = state.clone();
    if trimmed.version == 0 {
        trimmed.version = PERSISTED_ROUTE_STATE_VERSION;
    }
    if trimmed.progress_by_key.len() > MAX_PERSISTED_PROGRESS_ENTRIES {
        let active_key = trimmed.active_filename.clone();
        let mut items: Vec<(String, PersistedRouteEntry)> =
            trimmed.progress_by_key.into_iter().collect();
        items.sort_by(|(ka, va), (kb, vb)| {
            let a_active = active_key.as_deref() == Some(ka.as_str());
            let b_active = active_key.as_deref() == Some(kb.as_str());
            b_active
                .cmp(&a_active)
                .then_with(|| vb.updated_at_ms.cmp(&va.updated_at_ms))
                .then_with(|| ka.cmp(kb))
        });
        items.truncate(MAX_PERSISTED_PROGRESS_ENTRIES);
        trimmed.progress_by_key = items.into_iter().collect();
    }
    let val = serde_json::to_value(&trimmed)?;
    atomic_io::write_json_atomic(path, &val)
}

/// Safely copies legacy `*.ghroute.json` files from `%LOCALAPPDATA%\GenshinHelper\routes`
/// into `%APPDATA%\GenshinHelper\routes` without deleting originals (lossless migration).
pub fn migrate_legacy_routes_dir(legacy_dir: &Path, target_dir: &Path) -> usize {
    if !legacy_dir.exists() {
        return 0;
    }
    if atomic_io::ensure_no_reparse_in_path(legacy_dir).is_err() {
        return 0;
    }
    if atomic_io::create_dir_all_no_reparse(target_dir).is_err() {
        return 0;
    }
    if atomic_io::ensure_no_reparse_in_path(target_dir).is_err() {
        return 0;
    }
    let Ok(canon_legacy) = fs::canonicalize(legacy_dir) else {
        return 0;
    };
    let Ok(canon_target) = fs::canonicalize(target_dir) else {
        return 0;
    };
    if canon_legacy == canon_target {
        return 0;
    }
    let Ok(entries) = fs::read_dir(&canon_legacy) else {
        return 0;
    };
    let mut copied = 0usize;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&src_path) else {
            continue;
        };
        if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
            continue;
        }
        let Some(fname) = src_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_library_filename(fname).is_err()
            || !fname.to_ascii_lowercase().ends_with(".ghroute.json")
        {
            continue;
        }
        let dst_path = canon_target.join(fname);
        if fs::symlink_metadata(&dst_path).is_ok() {
            continue;
        }
        let Ok(mut file) = atomic_io::open_file_no_follow_read(&src_path) else {
            continue;
        };
        let mut raw_str = String::new();
        if std::io::Read::read_to_string(&mut file, &mut raw_str).is_err() {
            continue;
        }
        let Ok(doc) = serde_json::from_str::<RouteDocument>(&raw_str) else {
            continue;
        };
        if doc.format != ROUTE_FORMAT {
            continue;
        }
        if let Ok(val) = doc.to_value()
            && atomic_io::write_json_atomic(&dst_path, &val).is_ok()
        {
            copied += 1;
        }
    }
    copied
}

pub fn save_route_to_library(dir: &Path, doc: &RouteDocument) -> CoreResult<PathBuf> {
    atomic_io::create_dir_all_no_reparse(dir)?;
    let fname = doc.suggested_filename();
    let safe_name = validate_library_filename(&fname)?;
    let path = dir.join(safe_name);
    let val = doc.to_value()?;
    atomic_io::write_json_atomic(&path, &val)?;
    Ok(path)
}

pub fn list_saved_routes(dir: &Path) -> CoreResult<Vec<SavedRouteMeta>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    atomic_io::ensure_no_reparse_in_path(dir)?;
    let canon_dir = fs::canonicalize(dir)?;
    let mut out = Vec::new();
    for entry in fs::read_dir(&canon_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_library_filename(fname).is_err() {
            continue;
        }
        let Ok(raw_str) = atomic_io::read_to_string_no_follow_bounded(&path, MAX_ROUTE_FILE_BYTES)
        else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<RouteDocument>(&raw_str) else {
            continue;
        };
        if doc.format != ROUTE_FORMAT {
            continue;
        }
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let repeatable = is_repeatable_farm_doc(&doc);
        out.push(SavedRouteMeta {
            filename: fname.to_owned(),
            title: doc.title.clone(),
            map_id: doc.map_id,
            section_count: doc.sections.len(),
            collectible_count: doc.total_collectibles(),
            provider: doc.source.provider.clone(),
            modified_ms,
            done_count: 0,
            active_section_idx: 0,
            last_used_ms: 0,
            is_active: false,
            repeatable,
            respawn_hours: infer_respawn_hours(
                doc.source.path_id.as_deref().unwrap_or(""),
                &doc.title,
                repeatable,
            ),
            last_completed_at_ms: 0,
            section_completed_at_ms: BTreeMap::new(),
        });
    }
    out.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms).then_with(|| a.filename.cmp(&b.filename)));
    Ok(out)
}

fn is_windows_reserved_device_name(filename: &str) -> bool {
    let stem = filename.split('.').next().unwrap_or(filename);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_library_filename(filename: &str) -> CoreResult<&str> {
    let trimmed = filename.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control())
        || is_windows_reserved_device_name(trimmed)
    {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".ghroute.json") && !lower.ends_with(".json") {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(trimmed),
        _ => Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        )),
    }
}

pub fn load_saved_route(
    dir: &Path,
    filename: &str,
    db: Option<&MultimapDb>,
) -> CoreResult<RouteDocument> {
    let safe_name = validate_library_filename(filename)?;
    atomic_io::ensure_no_reparse_in_path(dir)?;
    let canon_dir = fs::canonicalize(dir)?;
    let candidate = canon_dir.join(safe_name);
    let meta = fs::symlink_metadata(&candidate)?;
    if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    let canon_path = fs::canonicalize(&candidate)?;
    if !canon_path.starts_with(&canon_dir) {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    let raw_str = atomic_io::read_to_string_no_follow_bounded(&canon_path, MAX_ROUTE_FILE_BYTES)?;
    let val: Value = serde_json::from_str(&raw_str)?;
    GhRouteJsonAdapter.parse(&val, db)
}

pub fn delete_saved_route(dir: &Path, filename: &str) -> CoreResult<bool> {
    let safe_name = validate_library_filename(filename)?;
    if !dir.exists() {
        return Ok(false);
    }
    atomic_io::ensure_no_reparse_in_path(dir)?;
    let canon_dir = fs::canonicalize(dir)?;
    let candidate = canon_dir.join(safe_name);
    let meta = match fs::symlink_metadata(&candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    let canon_path = fs::canonicalize(&candidate)?;
    if !canon_path.starts_with(&canon_dir) || !canon_path.is_file() {
        return Err(CoreError::InvalidArgument(
            "Invalid route filename".to_owned(),
        ));
    }
    fs::remove_file(&canon_path)?;
    Ok(true)
}

fn is_valid_hex_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn palette_color(color_id: usize, fallback_idx: usize) -> String {
    let idx = if color_id > 0 {
        (color_id - 1) % HOYOLAB_COLOR_PALETTE.len()
    } else {
        fallback_idx % HOYOLAB_COLOR_PALETTE.len()
    };
    HOYOLAB_COLOR_PALETTE[idx].to_owned()
}

fn locate_hoyolab_path_obj(val: &Value) -> CoreResult<&Map<String, Value>> {
    if let Some(p) = val
        .get("data")
        .and_then(|d| d.get("path"))
        .and_then(Value::as_object)
    {
        return Ok(p);
    }
    if let Some(p) = val
        .get("data")
        .and_then(Value::as_object)
        .filter(|d| d.get("sections").is_some_and(Value::is_array))
    {
        return Ok(p);
    }
    if let Some(p) = val.get("path").and_then(Value::as_object) {
        return Ok(p);
    }
    if let Some(obj) = val.as_object()
        && obj.get("sections").is_some_and(Value::is_array)
    {
        return Ok(obj);
    }
    Err(CoreError::InvalidData(
        "Could not locate HoYoLAB path sections object".to_owned(),
    ))
}

fn infer_map_id_from_sections(raw_sections: &[Value]) -> i32 {
    for sec in raw_sections {
        for key in ["system_points", "custom_points"] {
            if let Some(pts) = sec.get(key).and_then(Value::as_array) {
                for pt in pts {
                    if let Some(mid) = opt_i64(pt.get("map_id")).map(|v| v as i32)
                        && mid > 0
                    {
                        return mid;
                    }
                }
            }
        }
    }
    2
}

fn build_label_name_map(root_obj: &Map<String, Value>) -> HashMap<i32, String> {
    let mut map = HashMap::new();
    if let Some(obj) = root_obj.get("label_names").and_then(Value::as_object) {
        for (k, v) in obj {
            if let (Ok(id), Some(name)) = (k.trim().parse::<i32>(), v.as_str()) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    map.insert(id, trimmed.to_owned());
                }
            }
        }
    }
    map
}

fn collect_section_nodes(
    sec_obj: &Map<String, Value>,
    default_map_id: i32,
    label_names: &HashMap<i32, String>,
    db: Option<&MultimapDb>,
) -> Vec<RawPointNode> {
    let mut nodes = Vec::new();
    let mut seen_keys = HashSet::new();

    for (key_name, pt_type) in [("system_points", 1_i32), ("custom_points", 2_i32)] {
        let Some(arr) = sec_obj.get(key_name).and_then(Value::as_array) else {
            continue;
        };
        for raw_pt in arr {
            let Some(obj) = raw_pt.as_object() else {
                continue;
            };
            let Some(node) =
                parse_raw_point_node(obj, pt_type, default_map_id, label_names, db)
            else {
                continue;
            };
            if seen_keys.insert(node.key.clone()) {
                nodes.push(node);
            }
        }
    }
    nodes
}

fn parse_raw_point_node(
    obj: &Map<String, Value>,
    point_type: i32,
    default_map_id: i32,
    label_names: &HashMap<i32, String>,
    db: Option<&MultimapDb>,
) -> Option<RawPointNode> {
    let lat = opt_f64(obj.get("lat").or_else(|| obj.get("y_pos")))?;
    let lng = opt_f64(obj.get("lng").or_else(|| obj.get("x_pos")))?;
    if !lat.is_finite() || !lng.is_finite() {
        return None;
    }
    let bare_id = opt_str(obj.get("id").or_else(|| obj.get("point_id")))
        .unwrap_or_else(|| format!("{lat:.2},{lng:.2}"));
    let label_id = opt_i64(obj.get("label_id").or_else(|| obj.get("labelId")))
        .unwrap_or(0) as i32;
    let map_id = opt_i64(obj.get("map_id"))
        .map(|v| v as i32)
        .filter(|&m| m > 0)
        .unwrap_or(default_map_id);

    let ext_attrs_map = parse_ext_attrs(obj.get("ext_attrs"));
    let pg_floor_id = obj
        .get("point_group")
        .and_then(Value::as_object)
        .and_then(|pg| pg.get("floor_id"));
    let mut floor_id = opt_str(
        obj.get("floor_id")
            .or_else(|| obj.get("floorId"))
            .or(pg_floor_id)
            .or_else(|| ext_attrs_map.as_ref().and_then(|m| m.get("floor_id"))),
    )
    .filter(|f| f != "0");
    let mut floor_name = opt_str(
        obj.get("floor_name")
            .or_else(|| obj.get("floorName"))
            .or_else(|| ext_attrs_map.as_ref().and_then(|m| m.get("floor_name"))),
    )
    .unwrap_or_default();

    let z_level = opt_i64(obj.get("z_level")).unwrap_or(0);
    let icon_sign = opt_i64(obj.get("icon_sign")).unwrap_or(0);
    let explicit_ug = obj.get("is_underground").and_then(Value::as_bool);

    let mut db_wp: Option<&WaypointEntry> = None;
    if let Some(m) = db.and_then(|d| d.map(map_id)) {
        db_wp = bare_id
            .parse::<i64>()
            .ok()
            .and_then(|id_num| m.waypoints.iter().find(|w| w.id == id_num));
        if floor_id.is_none()
            && let Some(wp) = db_wp
            && let Some(ref pg) = wp.point_group
            && let Some(fid) = pg.floor_id
            && fid > 0
        {
            floor_id = Some(fid.to_string());
        }
    }
    if floor_name.is_empty()
        && let (Some(fid_s), Some(d)) = (floor_id.as_deref(), db)
        && let Ok(fid_num) = fid_s.parse::<i32>()
        && let Some(lbl) = d.resolve_floor_label(map_id, fid_num)
    {
        floor_name = lbl;
    }

    let is_underground = explicit_ug.unwrap_or_else(|| {
        floor_id.is_some() || z_level != 0 || matches!(icon_sign, 1 | 3)
    });

    let raw_name = opt_str(obj.get("name").or_else(|| obj.get("title")));
    let label_title = label_names.get(&label_id).cloned();
    let name = raw_name
        .or_else(|| {
            if let Some(m) = db.and_then(|d| d.map(map_id)) {
                m.landmark_labels
                    .iter()
                    .find(|l| l.id == label_id)
                    .map(|l| l.name.clone())
            } else {
                None
            }
        })
        .or(label_title.clone())
        .unwrap_or_else(|| {
            if point_type == 2 {
                format!("Custom ({bare_id})")
            } else {
                format!("Pin {bare_id}")
            }
        });

    let kind = classify_stop_kind(point_type, label_id, &name, label_title.as_deref(), db, map_id, db_wp);

    let note = opt_str(obj.get("content").or_else(|| obj.get("description"))).unwrap_or_default();
    let img_url = opt_str(obj.get("img").or_else(|| obj.get("image_url"))).unwrap_or_default();
    let video_url = opt_str(obj.get("video")).unwrap_or_default();
    let icon_url = opt_str(obj.get("icon_url")).unwrap_or_default();

    Some(RawPointNode {
        key: format!("{point_type}:{bare_id}"),
        bare_id: bare_id.clone(),
        stop: RouteStop {
            id: bare_id,
            kind,
            lat,
            lng,
            label_id,
            floor_id,
            floor_name,
            is_underground,
            name,
            note,
            img_url,
            video_url,
            icon_url,
            guide_pin_id: None,
        },
    })
}

fn classify_stop_kind(
    point_type: i32,
    label_id: i32,
    name: &str,
    label_name: Option<&str>,
    db: Option<&MultimapDb>,
    map_id: i32,
    db_wp: Option<&WaypointEntry>,
) -> RouteStopKind {
    if TELEPORT_LABEL_IDS.contains(&label_id) || db_wp.is_some_and(|w| w.is_primary) {
        return RouteStopKind::Teleport;
    }
    let name_low = name.to_ascii_lowercase();
    let lbl_low = label_name.unwrap_or("").to_ascii_lowercase();
    let combined = format!("{name_low} {lbl_low}");
    if combined.contains("teleport")
        || combined.contains("dịch chuyển")
        || combined.contains("statue of the seven")
        || combined.contains("thất thiên thần tượng")
    {
        return RouteStopKind::Teleport;
    }

    let _ = point_type;
    if db_wp.is_some()
        || KNOWN_CAVE_WAYPOINT_LABELS.contains(&label_id)
        || db.and_then(|d| d.map(map_id)).is_some_and(|m| {
            m.landmark_labels.iter().any(|l| l.id == label_id)
        })
        || combined.contains("cave entrance")
        || combined.contains("lối vào hang")
        || combined.contains("cửa hang")
        || combined.contains("underground entrance")
        || combined.contains("waverider")
    {
        return RouteStopKind::Waypoint;
    }

    RouteStopKind::Collectible
}

fn linearize_nodes(
    nodes: &[RawPointNode],
    relations: &[Value],
) -> (Vec<RouteStop>, Vec<(usize, usize)>) {
    let mut by_key: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
    let mut by_bare: HashMap<String, Vec<usize>> = HashMap::with_capacity(nodes.len());
    for (idx, n) in nodes.iter().enumerate() {
        by_key.insert(n.key.clone(), idx);
        by_bare.entry(n.bare_id.clone()).or_default().push(idx);
    }

    let lookup_idx = |id_val: Option<&Value>, type_val: Option<&Value>| -> Option<usize> {
        let id_str = opt_str(id_val)?;
        if let Some(t) = opt_i64(type_val) {
            let k = format!("{t}:{id_str}");
            if let Some(&idx) = by_key.get(&k) {
                return Some(idx);
            }
        }
        by_bare.get(&id_str).and_then(|v| v.first().copied())
    };

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut in_deg: Vec<usize> = vec![0; nodes.len()];
    let mut seen_adj: HashSet<(usize, usize)> = HashSet::with_capacity(relations.len().min(MAX_ROUTE_RELATIONS));
    let mut parsed_edges: Vec<(usize, usize)> = Vec::new();

    for rel in relations {
        let Some(obj) = rel.as_object() else {
            continue;
        };
        let Some(from_orig) = lookup_idx(obj.get("start_id"), obj.get("start_type")) else {
            continue;
        };
        let Some(to_orig) = lookup_idx(obj.get("end_id"), obj.get("end_type")) else {
            continue;
        };
        if from_orig == to_orig {
            continue;
        }
        if seen_adj.insert((from_orig, to_orig)) {
            adj[from_orig].push(to_orig);
            in_deg[to_orig] += 1;
        }
        parsed_edges.push((from_orig, to_orig));
    }

    // Order outgoing branches nearest-first from parent coordinates for intuitive pathing.
    for (from_idx, nbrs) in adj.iter_mut().enumerate() {
        if nbrs.len() > 1 {
            let p = &nodes[from_idx].stop;
            nbrs.sort_by(|&a, &b| {
                let da = (nodes[a].stop.lat - p.lat).hypot(nodes[a].stop.lng - p.lng);
                let db = (nodes[b].stop.lat - p.lat).hypot(nodes[b].stop.lng - p.lng);
                da.total_cmp(&db).then_with(|| a.cmp(&b))
            });
        }
    }

    let mut starts: Vec<usize> = (0..nodes.len()).filter(|&i| in_deg[i] == 0).collect();
    starts.sort_by_key(|&i| {
        let prio = match nodes[i].stop.kind {
            RouteStopKind::Teleport => 0,
            RouteStopKind::Waypoint => 1,
            RouteStopKind::Collectible => 2,
        };
        (prio, i)
    });

    let mut visited = vec![false; nodes.len()];
    let mut order_orig = Vec::with_capacity(nodes.len());

    fn dfs_walk(
        start: usize,
        adj: &[Vec<usize>],
        visited: &mut [bool],
        order: &mut Vec<usize>,
    ) {
        if visited[start] {
            return;
        }
        visited[start] = true;
        order.push(start);
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some((cur, edge_idx)) = stack.last_mut() {
            let nbrs = &adj[*cur];
            if *edge_idx < nbrs.len() {
                let nxt = nbrs[*edge_idx];
                *edge_idx += 1;
                if !visited[nxt] {
                    visited[nxt] = true;
                    order.push(nxt);
                    stack.push((nxt, 0));
                }
            } else {
                stack.pop();
            }
        }
    }

    for s in starts {
        dfs_walk(s, &adj, &mut visited, &mut order_orig);
    }

    // Append any nodes trapped in cycles or without explicit start edges.
    // Use O(N) cursor scan on large graphs so 5,000+ disjoint cycles finish in < 5ms.
    let mut unvisited_cursor = 0usize;
    let remaining_approx = nodes.len().saturating_sub(order_orig.len());
    if remaining_approx <= 256 {
        while order_orig.len() < nodes.len() {
            let last_pos = order_orig
                .last()
                .map(|&idx| (nodes[idx].stop.lat, nodes[idx].stop.lng));
            let mut best_next: Option<usize> = None;
            let mut best_score = f64::INFINITY;
            for (idx, n) in nodes.iter().enumerate() {
                if visited[idx] {
                    continue;
                }
                let score = match last_pos {
                    Some((plat, plng)) => {
                        let d = (n.stop.lat - plat).hypot(n.stop.lng - plng);
                        if d.is_finite() { d } else { f64::MAX }
                    }
                    None => idx as f64,
                };
                if best_next.is_none() || score < best_score {
                    best_score = score;
                    best_next = Some(idx);
                }
            }
            let Some(nxt) = best_next else {
                break;
            };
            dfs_walk(nxt, &adj, &mut visited, &mut order_orig);
        }
    } else {
        while unvisited_cursor < nodes.len() {
            if !visited[unvisited_cursor] {
                dfs_walk(unvisited_cursor, &adj, &mut visited, &mut order_orig);
            }
            unvisited_cursor += 1;
        }
    }

    let mut orig_to_new = vec![0usize; nodes.len()];
    let mut stops = Vec::with_capacity(nodes.len());
    for (new_idx, orig_idx) in order_orig.into_iter().enumerate() {
        orig_to_new[orig_idx] = new_idx;
        stops.push(nodes[orig_idx].stop.clone());
    }

    let mut seen_edges = HashSet::new();
    let mut edges = Vec::new();
    for (u, v) in parsed_edges {
        let nu = orig_to_new[u];
        let nv = orig_to_new[v];
        if nu != nv && seen_edges.insert((nu, nv)) {
            edges.push((nu, nv));
        }
    }
    if edges.is_empty() && stops.len() >= 2 {
        for i in 0..stops.len() - 1 {
            edges.push((i, i + 1));
        }
    }

    (stops, edges)
}

fn enrich_stop_floor(stop: &mut RouteStop, map_id: i32, db: Option<&MultimapDb>) {
    stop.name = stop.name.trim().to_owned();
    stop.note = stop.note.trim().to_owned();
    stop.img_url = stop.img_url.trim().to_owned();
    stop.video_url = stop.video_url.trim().to_owned();
    stop.guide_pin_id = sanitize_guide_pin_id(stop.guide_pin_id.as_deref());
    stop.floor_id = stop
        .floor_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0")
        .map(str::to_owned);

    if stop.is_underground && stop.floor_id.is_none()
        && let Some(d) = db
        && let Some((fid, lbl)) = d.infer_unique_underground_floor(map_id, stop.lat, stop.lng, 24.0)
    {
        stop.floor_id = Some(fid.to_string());
        if stop.floor_name.is_empty() {
            stop.floor_name = lbl;
        }
    }
    if stop.floor_name.is_empty()
        && let (Some(fid_s), Some(d)) = (stop.floor_id.as_deref(), db)
        && let Ok(fid_num) = fid_s.parse::<i32>()
        && let Some(lbl) = d.resolve_floor_label(map_id, fid_num)
    {
        stop.floor_name = lbl;
    }
}

fn lookup_section_area_name(db: &MultimapDb, map_id: i32, area_id: i32) -> Option<String> {
    db.maps
        .get(&map_id)
        .and_then(|m| m.areas.iter().find(|a| a.id == area_id))
        .map(|a| a.name.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn resolve_section_area(
    sec: &RouteSection,
    map_id: i32,
    db: &MultimapDb,
) -> Option<(i32, Option<String>)> {
    const AREA_MAX_DIST: f64 = 2500.0;
    let wps = db.waypoints_for_map(map_id);
    if wps.is_empty() {
        return None;
    }
    if let Some(ref anchor) = sec.anchor_teleport
        && !anchor.auto_suggested
        && let Some(pid_str) = anchor.point_id.as_deref()
        && let Ok(pid) = pid_str.trim().parse::<i64>()
        && let Some(wp) = wps.iter().find(|w| w.id == pid && w.area_id > 0)
    {
        return Some((wp.area_id, lookup_section_area_name(db, map_id, wp.area_id)));
    }
    let (lat, lng) = sec
        .anchor_teleport
        .as_ref()
        .filter(|a| !a.auto_suggested)
        .map(|a| (a.lat, a.lng))
        .or_else(|| sec.stops.first().map(|s| (s.lat, s.lng)))?;
    if !lat.is_finite() || !lng.is_finite() {
        return None;
    }
    let (wp, dist) = wps
        .iter()
        .filter(|w| w.area_id > 0 && w.x_pos.is_finite() && w.y_pos.is_finite())
        .map(|w| (w, (w.y_pos - lat).hypot(w.x_pos - lng)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    if dist > AREA_MAX_DIST {
        return None;
    }
    Some((wp.area_id, lookup_section_area_name(db, map_id, wp.area_id)))
}

fn resolve_section_anchor(
    stops: &[RouteStop],
    map_id: i32,
    db: Option<&MultimapDb>,
) -> Option<RouteAnchor> {
    if let Some(tp) = stops.iter().find(|s| s.kind == RouteStopKind::Teleport) {
        return Some(RouteAnchor {
            point_id: Some(tp.id.clone()),
            lat: tp.lat,
            lng: tp.lng,
            label_id: if tp.label_id > 0 { tp.label_id } else { 3 },
            floor_id: tp.floor_id.clone(),
            floor_name: tp.floor_name.clone(),
            is_underground: tp.is_underground,
            auto_suggested: false,
        });
    }
    let ref_stop = stops.first()?;
    let d = db?;
    let wps = d.waypoints_for_map(map_id);
    let want_ug = ref_stop.is_underground;
    let want_fid = ref_stop.floor_id.as_deref().and_then(|s| s.parse::<i32>().ok());

    let mut best: Option<(&WaypointEntry, f64)> = None;
    for wp in wps {
        if !wp.is_primary && !TELEPORT_LABEL_IDS.contains(&wp.label_id) {
            continue;
        }
        let wp_fid = wp
            .point_group
            .as_ref()
            .and_then(|pg| pg.floor_id)
            .filter(|&f| f > 0);
        let wp_ug = wp_fid.is_some();
        let dist = (wp.y_pos - ref_stop.lat).hypot(wp.x_pos - ref_stop.lng);
        // Strongly prefer same floor/layer so underground sections suggest underground waypoints first.
        let penalty = match (want_fid, wp_fid) {
            (Some(wf), Some(pf)) if wf == pf => 0.0,
            _ if want_ug == wp_ug => 40.0,
            _ => 320.0,
        };
        let score = dist + penalty;
        if best.is_none_or(|(_, bscore)| score < bscore) {
            best = Some((wp, score));
        }
    }

    let (wp, _) = best?;
    let wp_fid = wp
        .point_group
        .as_ref()
        .and_then(|pg| pg.floor_id)
        .filter(|&f| f > 0);
    let floor_name = wp_fid
        .and_then(|fid| d.resolve_floor_label(map_id, fid))
        .unwrap_or_default();
    Some(RouteAnchor {
        point_id: Some(wp.id.to_string()),
        lat: wp.y_pos,
        lng: wp.x_pos,
        label_id: wp.label_id,
        floor_id: wp_fid.map(|f| f.to_string()),
        floor_name,
        is_underground: wp_fid.is_some(),
        auto_suggested: true,
    })
}

fn parse_ext_attrs(val: Option<&Value>) -> Option<Map<String, Value>> {
    match val {
        Some(Value::Object(m)) => Some(m.clone()),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                serde_json::from_str::<Map<String, Value>>(trimmed).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn extract_hash_map_id(url: &str) -> Option<i32> {
    let idx = url.find("/map/")?;
    let rest = &url[idx + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i32>().ok().filter(|&m| m > 0)
}

const MAX_ROUTE_FILE_BYTES: usize = 16 * 1024 * 1024;

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    // Check both standard `?query#frag` and SPA hash-router `#/path?query` segments with exact key equality.
    for section in url.split('?').skip(1) {
        let query = section.split('#').next().unwrap_or(section);
        for pair in query.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            if k == key {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    None
}

fn opt_str(val: Option<&Value>) -> Option<String> {
    let v = val?;
    match v {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_owned())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn opt_i64(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn opt_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `(ax, ox, ay, oy)`: a BetterGI point `(x, y)` lies at `lng = ax * x + ox`, `lat = ay * y + oy` beside HoYoLAB's
/// teleport pins. Good enough to find the pin of a teleport; [`bettergi_to_ground`] says where the player stands.
fn bettergi_pin_affine(map_id: i32) -> Option<(f64, f64, f64, f64)> {
    Some(match map_id {
        2 => (-0.999_884_49, -748.1445, -0.999_854_22, 2327.7110),
        7 => (-0.998_865, 199.045, -0.997_924, 271.811),
        9 => (-1.002_076, 545.458, -0.996_720, 609.322),
        34 => (-0.998_180, 3992.190, -0.998_721, 1455.592),
        36 => (-1.001_543, -152.568, -1.004_253, 235.377),
        37 => (-0.948_984_42, 394.8749, -0.938_383_36, 153.0542),
        40 => (-0.574_052_71, 3973.5567, -0.574_938_89, -352.9879),
        _ => return None,
    })
}

/// BetterGI coordinates `(bx = unity_z, by = unity_x)` to HoYoLAB `(lat = y_pos, lng = x_pos)` on the teleport pins.
pub fn bettergi_to_hoyolab(map_id: i32, bx: f64, by: f64) -> Option<(f64, f64)> {
    if !bx.is_finite() || !by.is_finite() {
        return None;
    }
    let (ax, ox, ay, oy) = bettergi_pin_affine(map_id)?;
    let lng = ax * bx + ox;
    let lat = ay * by + oy;
    (lat.is_finite() && lng.is_finite()).then_some((lat, lng))
}

/// Where the player stands at a BetterGI point, `(lat, lng)`.
///
/// Teleport icons sit 8.5 m north of the ground on Teyvat and in The Chasm, and 2 m east of it on Teyvat. The other
/// maps have too few icons for a fit that good: there one step in the game is one step on the map, with offsets from
/// the item and enemy pins. Checked beside BetterGI in the real game (tests/realgame, 200 arrivals) in five regions
/// of map 2 and on maps 9 and 36: at most 1.5 m off to one side.
fn bettergi_to_ground(map_id: i32, bx: f64, by: f64) -> Option<(f64, f64)> {
    let (lat, lng) = bettergi_to_hoyolab(map_id, bx, by)?;
    Some(match map_id {
        2 => (lat + WORLD_ANCHOR_Y_OFFSET, lng - 2.0),
        9 => (lat + WORLD_ANCHOR_Y_OFFSET, lng),
        7 => (269.0 - by, 198.6 - bx),
        34 => (1445.0 - by, 4000.4 - bx),
        36 => (224.5 - by, -152.2 - bx),
        _ => (lat, lng),
    })
}

fn parse_bettergi_map_id(name: &str) -> i32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "" | "teyvat" => 2,
        "enkanomiya" => 7,
        "thechasm" | "the_chasm" | "chasm" => 9,
        "seaofbygoneeras" | "sea_of_bygone_eras" | "remuria" => 34,
        "ancientsacredmountain" | "ancient_sacred_mountain" => 36,
        "templeofspace" | "temple_of_space" => 37,
        "mooncanon" | "moon_canon" | "nodkrai" | "nod_krai" => 40,
        _ => 2,
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

const BGI_COLLECTIBLE_DEDUP_RADIUS_M: f64 = 2.5;

fn is_bettergi_movement_only_script(params: &str) -> bool {
    for raw_tok in params.split([',', ';', '\n', '\r']) {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }
        let low = tok.to_ascii_lowercase();
        let is_movement_cmd = matches!(low.as_str(), "click" | "middle_click" | "j")
            || low.starts_with("wait(")
            || low.starts_with("keypress(")
            || low.starts_with("keydown(")
            || low.starts_with("keyup(")
            || low.starts_with("click(")
            || low.starts_with("moveby(")
            || low.starts_with("mousedown(")
            || low.starts_with("mouseup(")
            || low.starts_with("mouse(");
        if !is_movement_cmd {
            return false;
        }
    }
    true
}

fn is_bettergi_collectible_action(action_low: &str, action_params: &str) -> bool {
    match action_low {
        "" | "stop_flying" | "force_tp" | "up_down_grab_leaf" | "exit_and_relogin"
        | "log_output" | "set_time" | "change_team" => false,
        "fight" | "mining" | "investigate" | "pick_around" | "pick_up_collect" => true,
        "combat_script" => {
            !action_params.trim().is_empty() && !is_bettergi_movement_only_script(action_params)
        }
        other => other.ends_with("_collect"),
    }
}

/// Collapses duplicate/stacked BetterGI (`bgi:`) collectible spots within 2.5 m inside a section,
/// keeping the earliest stop ID so persisted progress stays valid and remapping section edges.
fn dedup_bettergi_section_collectibles(sec: &mut RouteSection) -> bool {
    let mut new_stops: Vec<RouteStop> = Vec::with_capacity(sec.stops.len());
    let mut kept_collectibles: Vec<usize> = Vec::new();
    let mut old_to_new: Vec<usize> = Vec::with_capacity(sec.stops.len());
    let mut dropped = false;

    for stop in &sec.stops {
        let mut merged_into: Option<usize> = None;
        if stop.kind == RouteStopKind::Collectible && stop.id.starts_with("bgi:") {
            for &k in &kept_collectibles {
                let prev = &new_stops[k];
                if prev.is_underground == stop.is_underground
                    && prev.floor_id == stop.floor_id
                    && (prev.lat - stop.lat).hypot(prev.lng - stop.lng)
                        < BGI_COLLECTIBLE_DEDUP_RADIUS_M
                {
                    merged_into = Some(k);
                    break;
                }
            }
        }
        if let Some(k) = merged_into {
            let kept = &mut new_stops[k];
            if kept.guide_pin_id.is_none() && stop.guide_pin_id.is_some() {
                kept.guide_pin_id = stop.guide_pin_id.clone();
            }
            if kept.img_url.trim().is_empty() && !stop.img_url.trim().is_empty() {
                kept.img_url = stop.img_url.clone();
            }
            if kept.video_url.trim().is_empty() && !stop.video_url.trim().is_empty() {
                kept.video_url = stop.video_url.clone();
            }
            if kept.icon_url.trim().is_empty() && !stop.icon_url.trim().is_empty() {
                kept.icon_url = stop.icon_url.clone();
            }
            old_to_new.push(k);
            dropped = true;
        } else {
            let new_idx = new_stops.len();
            if stop.kind == RouteStopKind::Collectible && stop.id.starts_with("bgi:") {
                kept_collectibles.push(new_idx);
            }
            new_stops.push(stop.clone());
            old_to_new.push(new_idx);
        }
    }

    if !dropped {
        return false;
    }

    sec.stops = new_stops;
    let mut new_edges: Vec<(usize, usize)> = Vec::with_capacity(sec.edges.len());
    let mut seen_edges: HashSet<(usize, usize)> = HashSet::with_capacity(sec.edges.len());
    for &(a, b) in &sec.edges {
        if a >= old_to_new.len() || b >= old_to_new.len() {
            continue;
        }
        let na = old_to_new[a];
        let nb = old_to_new[b];
        if na == nb || new_edges.last() == Some(&(nb, na)) || !seen_edges.insert((na, nb)) {
            continue;
        }
        new_edges.push((na, nb));
    }
    sec.edges = new_edges;
    true
}

pub struct BetterGiRouteAdapter;

impl RouteAdapter for BetterGiRouteAdapter {
    fn provider(&self) -> &'static str {
        "bettergi"
    }

    fn parse(&self, raw: &Value, db: Option<&MultimapDb>) -> CoreResult<RouteDocument> {
        let candidate = raw
            .get("document")
            .or_else(|| raw.get("raw"))
            .unwrap_or(raw);
        let obj = candidate
            .as_object()
            .ok_or_else(|| CoreError::InvalidData("BetterGI route must be a JSON object".to_owned()))?;
        let positions = obj
            .get("positions")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidData("BetterGI route missing 'positions' array".to_owned()))?;
        if positions.is_empty() {
            return Err(CoreError::InvalidData(
                "BetterGI route 'positions' array is empty".to_owned(),
            ));
        }
        if positions.len() > MAX_ROUTE_NODES * 4 {
            return Err(CoreError::InvalidArgument(format!(
                "BetterGI route exceeds maximum raw nodes ({} > {})",
                positions.len(),
                MAX_ROUTE_NODES * 4
            )));
        }

        let info = obj.get("info").and_then(Value::as_object);
        let map_name_raw = info
            .and_then(|i| opt_str(i.get("map_name")))
            .unwrap_or_default();
        let map_id = if !map_name_raw.trim().is_empty() {
            parse_bettergi_map_id(&map_name_raw)
        } else {
            opt_i64(obj.get("map_id"))
                .map(|m| m as i32)
                .filter(|&m| m > 0)
                .unwrap_or(2)
        };
        let raw_title = opt_str(obj.get("title"))
            .or_else(|| info.and_then(|i| opt_str(i.get("name"))))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("BetterGI Route (Map {map_id})"));
        let title = truncate_utf8_bytes(&raw_title, MAX_ROUTE_TITLE_BYTES);
        let description = truncate_utf8_bytes(
            &info.and_then(|i| opt_str(i.get("description"))).unwrap_or_default(),
            MAX_ROUTE_TITLE_BYTES,
        );
        let author = info
            .and_then(|i| opt_str(i.get("author")))
            .filter(|s| !s.trim().is_empty())
            .map(|s| truncate_utf8_bytes(&s, MAX_ROUTE_TITLE_BYTES));

        let seed_sig = {
            let mut buf = format!("{map_id}:{title}:{}", positions.len());
            if let Some(first) = positions.first().and_then(Value::as_object)
                && let (Some(x), Some(y)) = (opt_f64(first.get("x")), opt_f64(first.get("y")))
            {
                buf.push_str(&format!(":{x:.2}:{y:.2}"));
            }
            fnv1a64(buf.as_bytes())
        };

        let mut sections_stops: Vec<Vec<RouteStop>> = Vec::new();
        let mut current: Vec<RouteStop> = Vec::new();
        type CachedTeleportSnap = (f64, f64, String, f64, f64, i32, Option<String>, bool);
        let mut last_path_xy: Option<(f64, f64)> = None;
        let mut last_teleport_cache: Option<CachedTeleportSnap> = None;
        let mut total_kept = 0usize;
        let mut cumulative_text_bytes = title.len() + description.len() + author.as_deref().map_or(0, str::len);

        for (pos_idx, raw_pos) in positions.iter().enumerate() {
            let Some(pos_obj) = raw_pos.as_object() else {
                continue;
            };
            let (Some(bx), Some(by)) = (opt_f64(pos_obj.get("x")), opt_f64(pos_obj.get("y"))) else {
                continue;
            };
            let Some((mut lat, mut lng)) = bettergi_to_hoyolab(map_id, bx, by) else {
                continue;
            };

            let pos_type = opt_str(pos_obj.get("type"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let action = opt_str(pos_obj.get("action"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            let action_low = action.to_ascii_lowercase();
            let move_mode = opt_str(pos_obj.get("move_mode"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            let action_params = opt_str(pos_obj.get("action_params"))
                .unwrap_or_default()
                .trim()
                .to_owned();

            if pos_type == "teleport" {
                if current.iter().any(|s| s.kind != RouteStopKind::Teleport) {
                    if sections_stops.len() >= MAX_ROUTE_SECTIONS {
                        return Err(CoreError::InvalidArgument(format!(
                            "BetterGI route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
                        )));
                    }
                    sections_stops.push(std::mem::take(&mut current));
                } else {
                    total_kept = total_kept.saturating_sub(current.len());
                    current.clear();
                }
                last_path_xy = None;
            }

            let is_collectible_action =
                is_bettergi_collectible_action(&action_low, &action_params);
            if pos_type == "orientation" && !is_collectible_action {
                continue;
            }
            let kind = if pos_type == "teleport" {
                RouteStopKind::Teleport
            } else if pos_type == "target" || is_collectible_action {
                RouteStopKind::Collectible
            } else {
                RouteStopKind::Waypoint
            };

            if kind == RouteStopKind::Waypoint
                && let Some((prev_lat, prev_lng)) = last_path_xy
                && (lat - prev_lat).hypot(lng - prev_lng) < 6.0
            {
                continue;
            }
            last_path_xy = Some((lat, lng));

            if total_kept >= MAX_ROUTE_NODES {
                return Err(CoreError::InvalidArgument(format!(
                    "BetterGI route exceeds maximum stops ({MAX_ROUTE_NODES})"
                )));
            }

            let mut stop_id = format!("bgi:{seed_sig:08x}:{pos_idx}");
            let mut label_id = opt_i64(pos_obj.get("label_id")).map(|v| v as i32).unwrap_or(0);
            let mut floor_id = None;
            let mut is_underground = false;

            if kind == RouteStopKind::Teleport
                && let Some(d) = db
            {
                if let Some((cl, cg, ref cid, slat, slng, lid, ref fid, ug)) = last_teleport_cache
                    && (lat - cl).abs() < 1e-6
                    && (lng - cg).abs() < 1e-6
                {
                    stop_id = cid.clone();
                    lat = slat;
                    lng = slng;
                    label_id = lid;
                    floor_id = fid.clone();
                    is_underground = ug;
                } else {
                    let raw_lat = lat;
                    let raw_lng = lng;
                    let snapped = d
                        .waypoints_for_map(map_id)
                        .iter()
                        .filter(|w| w.is_primary)
                        .filter_map(|w| {
                            let dist = (w.y_pos - lat).hypot(w.x_pos - lng);
                            (dist <= 45.0).then_some((dist, w))
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .map(|(_, w)| w);
                    if let Some(wp) = snapped {
                        stop_id = wp.id.to_string();
                        lat = wp.y_pos;
                        lng = wp.x_pos;
                        label_id = wp.label_id;
                        if let Some(pg) = &wp.point_group
                            && let Some(fid) = pg.floor_id.filter(|&f| f > 0)
                        {
                            floor_id = Some(fid.to_string());
                            is_underground = true;
                        }
                    } else if label_id == 0 {
                        label_id = 3;
                    }
                    last_teleport_cache = Some((
                        raw_lat,
                        raw_lng,
                        stop_id.clone(),
                        lat,
                        lng,
                        label_id,
                        floor_id.clone(),
                        is_underground,
                    ));
                }
            } else if let Some(explicit_id) = opt_str(pos_obj.get("id"))
                && !explicit_id.trim().is_empty()
            {
                stop_id = format!("bgi:{seed_sig:08x}:{}", truncate_utf8_bytes(explicit_id.trim(), 128));
            }

            let explicit_name = opt_str(pos_obj.get("point_name"))
                .or_else(|| opt_str(pos_obj.get("name")))
                .unwrap_or_default();
            let raw_name = if !explicit_name.trim().is_empty() {
                explicit_name.trim().to_owned()
            } else if kind == RouteStopKind::Teleport {
                "Teleport Waypoint".to_owned()
            } else if kind == RouteStopKind::Collectible {
                if !action.is_empty() {
                    format!("{title} ({action})")
                } else {
                    title.clone()
                }
            } else if !move_mode.is_empty() {
                move_mode.clone()
            } else {
                title.clone()
            };
            let name = truncate_utf8_bytes(&raw_name, MAX_ROUTE_TITLE_BYTES);

            let mut note_parts = Vec::new();
            if !move_mode.is_empty() {
                note_parts.push(move_mode);
            }
            let skip_movement_combat_note = action_low == "combat_script"
                && is_bettergi_movement_only_script(&action_params);
            if !skip_movement_combat_note {
                if !action.is_empty() {
                    note_parts.push(action);
                }
                if !action_params.is_empty() {
                    note_parts.push(action_params);
                }
            }
            let note = truncate_utf8_bytes(&note_parts.join(" · "), MAX_ROUTE_NOTE_BYTES);
            cumulative_text_bytes = cumulative_text_bytes
                .saturating_add(name.len())
                .saturating_add(note.len());
            if cumulative_text_bytes > MAX_ROUTE_CUMULATIVE_TEXT_BYTES {
                return Err(CoreError::InvalidArgument(
                    "BetterGI route exceeds maximum text memory budget".to_owned(),
                ));
            }

            if stop_id.starts_with("bgi:")
                && let Some(ground) = bettergi_to_ground(map_id, bx, by)
            {
                (lat, lng) = ground;
            }
            let mut stop = RouteStop {
                id: stop_id,
                kind,
                lat,
                lng,
                label_id,
                floor_id,
                floor_name: String::new(),
                is_underground,
                name,
                note,
                img_url: String::new(),
                video_url: String::new(),
                icon_url: String::new(),
                guide_pin_id: None,
            };
            enrich_stop_floor(&mut stop, map_id, db);
            current.push(stop);
            total_kept += 1;
        }

        if current.iter().any(|s| s.kind != RouteStopKind::Teleport) {
            if sections_stops.len() >= MAX_ROUTE_SECTIONS {
                return Err(CoreError::InvalidArgument(format!(
                    "BetterGI route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
                )));
            }
            sections_stops.push(current);
        }

        if sections_stops.is_empty() {
            return Err(CoreError::InvalidData(
                "BetterGI route contained no usable target coordinates".to_owned(),
            ));
        }

        let multi_sec = sections_stops.len() > 1;
        let mut sections = Vec::with_capacity(sections_stops.len());
        for (sec_idx, mut stops) in sections_stops.into_iter().enumerate() {
            if !stops.iter().any(|s| s.kind == RouteStopKind::Collectible)
                && let Some(last_walk) = stops.iter_mut().rev().find(|s| s.kind != RouteStopKind::Teleport)
            {
                last_walk.kind = RouteStopKind::Collectible;
            }
            let edges: Vec<(usize, usize)> = (0..stops.len().saturating_sub(1))
                .map(|i| (i, i + 1))
                .collect();
            let anchor_teleport = resolve_section_anchor(&stops, map_id, db);
            let sec_name = truncate_utf8_bytes(
                &if multi_sec {
                    format!("{title} #{}", sec_idx + 1)
                } else {
                    title.clone()
                },
                MAX_ROUTE_TITLE_BYTES,
            );
            sections.push(RouteSection {
                index: sec_idx,
                name: sec_name,
                color: palette_color(0, sec_idx),
                anchor_teleport,
                stops,
                edges,
                ..Default::default()
            });
        }

        let mut doc = RouteDocument {
            format: ROUTE_FORMAT.to_owned(),
            version: ROUTE_SCHEMA_VERSION,
            title,
            description,
            map_id,
            map_name: db
                .and_then(|d| d.map_name(map_id))
                .map(str::to_owned)
                .unwrap_or_default(),
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: None,
                share_url: None,
                author,
            },
            sections,
            bgi_on_ground: true,
        };
        doc.normalize_and_enrich(db);
        Ok(doc)
    }
}

/// Merges multiple parsed route documents into a single multi-section `RouteDocument`.
pub fn merge_route_documents(
    title: &str,
    docs: Vec<RouteDocument>,
    filter_map_id: Option<i32>,
    db: Option<&MultimapDb>,
) -> CoreResult<RouteDocument> {
    let single_input = docs.len() == 1;
    let mut filtered: Vec<RouteDocument> = docs
        .into_iter()
        .filter(|d| !d.sections.is_empty())
        .filter(|d| filter_map_id.is_none_or(|mid| d.map_id == mid))
        .collect();
    if filtered.is_empty() {
        return Err(CoreError::InvalidArgument(
            "No matching route sections to merge".to_owned(),
        ));
    }

    if single_input && filtered.len() == 1 {
        let mut doc = filtered.remove(0);
        if doc.sections.len() > MAX_ROUTE_SECTIONS {
            return Err(CoreError::InvalidArgument(format!(
                "Merged route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
            )));
        }
        let total_stops: usize = doc.sections.iter().map(|s| s.stops.len()).sum();
        if total_stops > MAX_ROUTE_NODES {
            return Err(CoreError::InvalidArgument(format!(
                "Merged route exceeds maximum stops ({total_stops} > {MAX_ROUTE_NODES})"
            )));
        }
        if !title.trim().is_empty() {
            doc.title = title.trim().to_owned();
        }
        doc.normalize_and_enrich(db);
        return Ok(doc);
    }

    let map_id = filter_map_id.unwrap_or(filtered[0].map_id);
    if let Some(mismatch) = filtered.iter().find(|d| d.map_id != map_id) {
        return Err(CoreError::InvalidArgument(format!(
            "Cannot merge routes from different maps ({map_id} vs {})",
            mismatch.map_id
        )));
    }

    let first_title = filtered[0].title.clone();
    let first_provider = filtered[0].source.provider.trim().to_owned();
    let uniform_provider = filtered
        .iter()
        .all(|d| d.source.provider.trim() == first_provider)
        && !first_provider.is_empty();
    let provider = if uniform_provider {
        first_provider
    } else {
        "merged".to_owned()
    };

    let mut sections = Vec::new();
    let mut total_stops = 0usize;
    for doc in filtered.drain(..) {
        let single_sec = doc.sections.len() == 1;
        let doc_title = doc.title.trim().to_owned();
        for mut sec in doc.sections {
            if sections.len() >= MAX_ROUTE_SECTIONS {
                return Err(CoreError::InvalidArgument(format!(
                    "Merged route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
                )));
            }
            total_stops += sec.stops.len();
            if total_stops > MAX_ROUTE_NODES {
                return Err(CoreError::InvalidArgument(format!(
                    "Merged route exceeds maximum stops ({total_stops} > {MAX_ROUTE_NODES})"
                )));
            }
            if single_sec
                && !doc_title.is_empty()
                && (sec.name.trim().is_empty() || sec.name.starts_with("Segment "))
            {
                sec.name = doc_title.clone();
            }
            let idx = sections.len();
            sec.index = idx;
            sec.color = palette_color(0, idx);
            sections.push(sec);
        }
    }

    let merged_title = if !title.trim().is_empty() {
        title.trim().to_owned()
    } else if !first_title.trim().is_empty() {
        first_title
    } else {
        format!("Merged Route (Map {map_id})")
    };

    let mut out = RouteDocument {
        format: ROUTE_FORMAT.to_owned(),
        version: ROUTE_SCHEMA_VERSION,
        title: merged_title,
        description: String::new(),
        map_id,
        map_name: db
            .and_then(|d| d.map_name(map_id))
            .map(str::to_owned)
            .unwrap_or_default(),
        source: RouteSource {
            provider,
            path_id: None,
            share_url: None,
            author: None,
        },
        sections,
        bgi_on_ground: true,
    };
    out.normalize_and_enrich(db);
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutePinInput {
    pub id: String,
    pub lat: f64,
    pub lng: f64,
    pub name: String,
    pub note: String,
    pub label_id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_id: Option<String>,
    pub floor_name: String,
    #[serde(default, deserialize_with = "crate::deserialize_null_default")]
    pub is_underground: bool,
    pub img_url: String,
    pub icon_url: String,
    #[serde(default, deserialize_with = "crate::deserialize_null_default")]
    pub is_custom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildRouteFromPinsOptions {
    pub optimize: bool,
    pub cluster_by_teleport: bool,
    pub max_stops_per_section: usize,
}

impl Default for BuildRouteFromPinsOptions {
    fn default() -> Self {
        Self {
            optimize: true,
            cluster_by_teleport: true,
            max_stops_per_section: 18,
        }
    }
}

fn nearest_primary_wp_for_pin<'a>(
    pin: &RoutePinInput,
    wps: &[&'a WaypointEntry],
) -> Option<&'a WaypointEntry> {
    if wps.is_empty() {
        return None;
    }
    let pin_fid = pin
        .floor_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&f| f > 0);
    if let Some(fid) = pin_fid
        && let Some(floor_match) = wps
            .iter()
            .copied()
            .filter(|w| {
                w.point_group
                    .as_ref()
                    .and_then(|pg| pg.floor_id)
                    .is_some_and(|f| f == fid)
            })
            .min_by(|a, b| {
                let da = (a.y_pos - pin.lat).powi(2) + (a.x_pos - pin.lng).powi(2);
                let db = (b.y_pos - pin.lat).powi(2) + (b.x_pos - pin.lng).powi(2);
                da.total_cmp(&db)
            })
    {
        return Some(floor_match);
    }
    wps.iter().copied().min_by(|a, b| {
        let da = (a.y_pos - pin.lat).powi(2) + (a.x_pos - pin.lng).powi(2);
        let db = (b.y_pos - pin.lat).powi(2) + (b.x_pos - pin.lng).powi(2);
        da.total_cmp(&db)
    })
}

fn order_pins_tsp(pins: &[RoutePinInput], start_pos: Option<(f64, f64)>) -> Vec<RoutePinInput> {
    if pins.len() <= 1 || pins.len() > MAX_TSP_PINS {
        return pins.to_vec();
    }
    let tsp_inputs: Vec<TspPinInput> = pins
        .iter()
        .enumerate()
        .map(|(i, p)| TspPinInput {
            id: Some(TspId::Int(i as i64)),
            lat: Some(p.lat),
            lng: Some(p.lng),
            name: (!p.name.trim().is_empty()).then(|| p.name.clone()),
            ..Default::default()
        })
        .collect();
    let start = start_pos.map(|(lat, lng)| TspCoordInput::LatLng { lat, lng });
    let Ok(plan) = plan_route(&tsp_inputs, start, None, TspPlanOptions::default()) else {
        return pins.to_vec();
    };
    let mut ordered = Vec::with_capacity(pins.len());
    for tp in plan.ordered_pins {
        if let TspId::Int(idx) = tp.id
            && let Ok(u) = usize::try_from(idx)
            && let Some(orig) = pins.get(u)
        {
            ordered.push(orig.clone());
        }
    }
    if ordered.len() == pins.len() {
        ordered
    } else {
        pins.to_vec()
    }
}

/// Clusters pins by nearest primary teleport (when available), optimizes stop order with
/// open-path NN + 2-opt TSP, splits oversized clusters cleanly, and chains sections.
pub fn build_route_doc_from_pins(
    title: &str,
    map_id: i32,
    provider: &str,
    pins: &[RoutePinInput],
    options: BuildRouteFromPinsOptions,
    db: Option<&MultimapDb>,
) -> CoreResult<RouteDocument> {
    let valid_pins: Vec<RoutePinInput> = pins
        .iter()
        .filter(|p| p.lat.is_finite() && p.lng.is_finite())
        .cloned()
        .collect();
    if valid_pins.is_empty() {
        return Err(CoreError::InvalidArgument(
            "No valid pins with finite coordinates".to_owned(),
        ));
    }
    if valid_pins.len() > MAX_ROUTE_NODES / 2 {
        return Err(CoreError::InvalidArgument(format!(
            "Too many input pins ({} > max {})",
            valid_pins.len(),
            MAX_ROUTE_NODES / 2
        )));
    }

    let resolved_map = if map_id > 0 { map_id } else { 2 };
    let cap = if options.max_stops_per_section == 0 {
        18
    } else {
        options.max_stops_per_section.clamp(3, 80)
    };
    let primary_wps: Vec<&WaypointEntry> = if options.cluster_by_teleport {
        db.map(|d| d.primary_waypoints_for_map(resolved_map))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut grouped: BTreeMap<i64, (Option<WaypointEntry>, Vec<RoutePinInput>)> = BTreeMap::new();
    for pin in valid_pins {
        if let Some(wp) = nearest_primary_wp_for_pin(&pin, &primary_wps) {
            grouped
                .entry(wp.id)
                .or_insert_with(|| (Some(wp.clone()), Vec::new()))
                .1
                .push(pin);
        } else {
            grouped
                .entry(-1)
                .or_insert_with(|| (None, Vec::new()))
                .1
                .push(pin);
        }
    }

    struct DraftSection {
        center: (f64, f64),
        sec: RouteSection,
    }

    let area_names = db.map(|d| d.area_names_map()).unwrap_or_default();
    let mut drafts: Vec<DraftSection> = Vec::new();
    let mut global_idx = 0usize;

    for (_cluster_key, (opt_wp, cluster_pins)) in grouped {
        let start_pos = opt_wp.as_ref().map(|w| (w.y_pos, w.x_pos));
        let ordered_cluster = if options.optimize && cluster_pins.len() > 1 {
            if cluster_pins.len() <= MAX_TSP_PINS {
                order_pins_tsp(&cluster_pins, start_pos)
            } else {
                cluster_pins
            }
        } else {
            cluster_pins
        };

        for chunk in ordered_cluster.chunks(cap) {
            if drafts.len() >= MAX_ROUTE_SECTIONS {
                return Err(CoreError::InvalidArgument(format!(
                    "Generated route exceeds maximum sections ({MAX_ROUTE_SECTIONS})"
                )));
            }
            let chunk_ordered = if options.optimize && chunk.len() > 1 && ordered_cluster.len() > MAX_TSP_PINS {
                order_pins_tsp(chunk, start_pos)
            } else {
                chunk.to_vec()
            };

            let mut stops = Vec::with_capacity(chunk_ordered.len() + usize::from(opt_wp.is_some()));
            let mut sec_name = String::new();
            if let Some(wp) = &opt_wp {
                let floor_id = wp
                    .point_group
                    .as_ref()
                    .and_then(|pg| pg.floor_id.filter(|&f| f > 0))
                    .map(|f| f.to_string());
                let is_ug = floor_id.is_some() || wp.z_level != 0;
                let area_label = area_names.get(&wp.area_id).map(|s| s.trim()).filter(|s| !s.is_empty());
                if let Some(area) = area_label {
                    sec_name = area.to_owned();
                }
                let mut tp_stop = RouteStop {
                    id: wp.id.to_string(),
                    kind: RouteStopKind::Teleport,
                    lat: wp.y_pos,
                    lng: wp.x_pos,
                    label_id: wp.label_id,
                    floor_id,
                    floor_name: String::new(),
                    is_underground: is_ug,
                    name: area_label
                        .map(|a| format!("TP · {a}"))
                        .unwrap_or_else(|| "Teleport Waypoint".to_owned()),
                    note: String::new(),
                    img_url: String::new(),
                    video_url: String::new(),
                    icon_url: String::new(),
                    guide_pin_id: None,
                };
                enrich_stop_floor(&mut tp_stop, resolved_map, db);
                stops.push(tp_stop);
            }

            for p in chunk_ordered {
                global_idx += 1;
                let pid = if p.id.trim().is_empty() {
                    format!("pin:{resolved_map}:{global_idx}")
                } else {
                    p.id.trim().to_owned()
                };
                let mut stop = RouteStop {
                    id: pid,
                    kind: RouteStopKind::Collectible,
                    lat: p.lat,
                    lng: p.lng,
                    label_id: p.label_id,
                    floor_id: p.floor_id.clone(),
                    floor_name: p.floor_name.clone(),
                    is_underground: p.is_underground,
                    name: if p.name.trim().is_empty() {
                        format!("Pin #{global_idx}")
                    } else {
                        p.name.trim().to_owned()
                    },
                    note: p.note.clone(),
                    img_url: p.img_url.clone(),
                    video_url: String::new(),
                    icon_url: p.icon_url.clone(),
                    guide_pin_id: None,
                };
                enrich_stop_floor(&mut stop, resolved_map, db);
                stops.push(stop);
            }

            let edges: Vec<(usize, usize)> = (0..stops.len().saturating_sub(1))
                .map(|i| (i, i + 1))
                .collect();
            let anchor_teleport = resolve_section_anchor(&stops, resolved_map, db);
            let center = stops
                .first()
                .map(|s| (s.lat, s.lng))
                .unwrap_or((0.0, 0.0));
            if sec_name.is_empty() {
                sec_name = format!("Segment {}", drafts.len() + 1);
            }
            drafts.push(DraftSection {
                center,
                sec: RouteSection {
                    index: drafts.len(),
                    name: sec_name,
                    color: palette_color(0, drafts.len()),
                    anchor_teleport,
                    stops,
                    edges,
                    ..Default::default()
                },
            });
        }
    }

    if options.optimize && drafts.len() > 1 {
        let mut remaining = drafts;
        remaining.sort_by(|a, b| {
            (a.center.0 + a.center.1)
                .total_cmp(&(b.center.0 + b.center.1))
        });
        let mut ordered = Vec::with_capacity(remaining.len());
        ordered.push(remaining.remove(0));
        while !remaining.is_empty() {
            let cur = ordered.last().expect("non-empty").center;
            let next_idx = remaining
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da = (a.center.0 - cur.0).hypot(a.center.1 - cur.1);
                    let db_ = (b.center.0 - cur.0).hypot(b.center.1 - cur.1);
                    da.total_cmp(&db_)
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            ordered.push(remaining.remove(next_idx));
        }
        drafts = ordered;
    }

    let sections: Vec<RouteSection> = drafts
        .into_iter()
        .enumerate()
        .map(|(i, mut d)| {
            d.sec.index = i;
            d.sec.color = palette_color(0, i);
            d.sec
        })
        .collect();

    let clean_provider = if provider.trim().is_empty() {
        "custom_tsp"
    } else {
        provider.trim()
    };
    let clean_title = if title.trim().is_empty() {
        format!("Custom TSP Route (Map {resolved_map})")
    } else {
        title.trim().to_owned()
    };

    let mut doc = RouteDocument {
        format: ROUTE_FORMAT.to_owned(),
        version: ROUTE_SCHEMA_VERSION,
        title: clean_title,
        description: String::new(),
        map_id: resolved_map,
        map_name: db
            .and_then(|d| d.map_name(resolved_map))
            .map(str::to_owned)
            .unwrap_or_default(),
        source: RouteSource {
            provider: clean_provider.to_owned(),
            path_id: None,
            share_url: None,
            author: None,
        },
        sections,
        bgi_on_ground: true,
    };
    doc.normalize_and_enrich(db);
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multimap::{FloorEntry, FloorOverlayMeta, MapMeta, PointGroupEntry, WaypointPointGroupRef};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn mock_db() -> MultimapDb {
        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                priority: 1,
                waypoints: vec![
                    WaypointEntry {
                        id: 36674,
                        label_id: 2,
                        is_primary: true,
                        x_pos: -4735.75,
                        y_pos: 4322.5,
                        area_id: 4,
                        map_id: 2,
                        z_level: 0,
                        icon_sign: 0,
                        point_group: None,
                    },
                    WaypointEntry {
                        id: 99001,
                        label_id: 3,
                        is_primary: true,
                        x_pos: 100.0,
                        y_pos: 200.0,
                        area_id: 1,
                        map_id: 2,
                        z_level: 0,
                        icon_sign: 0,
                        point_group: None,
                    },
                    WaypointEntry {
                        id: 99002,
                        label_id: 3,
                        is_primary: true,
                        x_pos: 500.0,
                        y_pos: 600.0,
                        area_id: 1,
                        map_id: 2,
                        z_level: -1,
                        icon_sign: 1,
                        point_group: Some(WaypointPointGroupRef {
                            group_id: 10,
                            floor_id: Some(372),
                        }),
                    },
                ],
                point_groups: vec![PointGroupEntry {
                    id: 10,
                    map_id: 2,
                    name: "Desert Cave".to_owned(),
                    floors: vec![FloorEntry {
                        id: 372,
                        floor_name: "Underground B1".to_owned(),
                        floor_name_en: None,
                        floor_name_short: "B1".to_owned(),
                        index: 0,
                        overlay: Some(FloorOverlayMeta {
                            url: "https://webstatic.hoyoverse.com/cave.png".to_owned(),
                            l_x: 450.0,
                            l_y: 550.0,
                            r_x: 560.0,
                            r_y: 660.0,
                            reflect_y: Some(false),
                            ..Default::default()
                        }),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        MultimapDb {
            version: "4.0.0".to_owned(),
            maps,
        }
    }

    #[test]
    fn parses_hoyolab_route_classifies_nodes_linearizes_and_roundtrips() {
        let db = mock_db();
        let sample = json!({
            "title": "Scarab Harvest Routes",
            "description": "Scarab * 4",
            "map_id": 2,
            "data": {
                "path": {
                    "obj_id": "64b9f7ece2d64a14a41a57aa",
                    "sections": [{
                        "color_id": 2,
                        "relation": [
                            { "start_id": 36674, "start_type": 1, "end_id": 40001, "end_type": 1 },
                            { "start_id": 40001, "start_type": 1, "end_id": 37227, "end_type": 1 }
                        ],
                        "system_points": [
                            {
                                "id": 37227,
                                "map_id": 2,
                                "label_id": 430,
                                "x_pos": 510.0,
                                "y_pos": 610.0,
                                "content": "Under sand dune",
                                "img": "https://webstatic.hoyoverse.com/a.png",
                                "z_level": -1,
                                "icon_sign": 1
                            },
                            {
                                "id": 40001,
                                "map_id": 2,
                                "label_id": 318,
                                "x_pos": 490.0,
                                "y_pos": 595.0,
                                "z_level": 0
                            },
                            {
                                "id": 36674,
                                "map_id": 2,
                                "label_id": 2,
                                "x_pos": -4735.75,
                                "y_pos": 4322.5
                            }
                        ]
                    }]
                }
            }
        });

        let doc = parse_route_auto(&sample, Some(&db)).expect("parse HoYoLAB route");
        assert_eq!(doc.format, ROUTE_FORMAT);
        assert_eq!(doc.version, ROUTE_SCHEMA_VERSION);
        assert_eq!(doc.title, "Scarab Harvest Routes");
        assert_eq!(doc.sections.len(), 1);

        let sec = &doc.sections[0];
        assert_eq!(sec.color, "#ffffff");
        // Linearized start->end even though raw system_points were reversed!
        assert_eq!(
            sec.stops.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["36674", "40001", "37227"]
        );
        assert_eq!(sec.stops[0].kind, RouteStopKind::Teleport);
        assert_eq!(sec.stops[1].kind, RouteStopKind::Waypoint);
        assert_eq!(sec.stops[2].kind, RouteStopKind::Collectible);
        assert!(sec.stops[2].is_underground);
        assert_eq!(sec.stops[2].floor_id.as_deref(), Some("372"));
        assert_eq!(sec.stops[2].floor_name, "B1");
        assert_eq!(sec.edges, vec![(0, 1), (1, 2)]);

        let anchor = sec.anchor_teleport.as_ref().expect("teleport anchor");
        assert_eq!(anchor.point_id.as_deref(), Some("36674"));
        assert!(!anchor.auto_suggested);

        // Lossless .ghroute.json round-trip
        let exported = doc.to_value().unwrap();
        let reimported = parse_route_auto(&exported, Some(&db)).unwrap();
        assert_eq!(reimported, doc);
    }

    #[test]
    fn sea_of_bygone_eras_open_sea_stop_not_abducted_to_cave_floor() {
        let mut maps = BTreeMap::new();
        maps.insert(
            34,
            MapMeta {
                id: 34,
                name: "Sea of Bygone Eras".to_owned(),
                priority: 1,
                point_groups: vec![PointGroupEntry {
                    id: 127,
                    map_id: 34,
                    name: "Capitolium".to_owned(),
                    floors: vec![FloorEntry {
                        id: 159,
                        floor_name: "Old Palace".to_owned(),
                        floor_name_en: None,
                        floor_name_short: "B1".to_owned(),
                        index: 0,
                        overlay: Some(FloorOverlayMeta {
                            url: "https://webstatic.hoyoverse.com/palace.png".to_owned(),
                            l_x: 300.0,
                            l_y: 80.0,
                            r_x: 400.0,
                            r_y: 150.0,
                            reflect_y: Some(false),
                            ..Default::default()
                        }),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let db = MultimapDb {
            version: "4.0.0".to_owned(),
            maps,
        };
        let raw = json!({
            "title": "Sea of Bygone Eras Stops",
            "map_id": 34,
            "data": {
                "path": {
                    "sections": [{
                        "color_id": 1,
                        "relation": [
                            { "start_id": 68764, "start_type": 1, "end_id": 68802, "end_type": 1 },
                            { "start_id": 68802, "start_type": 1, "end_id": 54086, "end_type": 1 }
                        ],
                        "system_points": [
                            { "id": 68764, "map_id": 34, "label_id": 194, "x_pos": 349.75, "y_pos": 113.25, "z_level": 0, "icon_sign": 2, "point_group": null },
                            { "id": 68802, "map_id": 34, "label_id": 18, "x_pos": 376.0, "y_pos": 63.25, "z_level": 0, "icon_sign": 3, "point_group": { "group_id": 127, "floor_id": 159 } },
                            { "id": 54086, "map_id": 34, "label_id": 18, "x_pos": 360.0, "y_pos": 100.0, "z_level": 0, "icon_sign": 2, "point_group": { "group_id": 90, "floor_id": 78 } }
                        ]
                    }]
                }
            }
        });
        let doc = parse_route_auto(&raw, Some(&db)).unwrap();
        let stops = &doc.sections[0].stops;
        let by_id: HashMap<&str, &RouteStop> =
            stops.iter().map(|s| (s.id.as_str(), s)).collect();
        assert!(!by_id["68764"].is_underground);
        assert_eq!(by_id["68764"].floor_id, None);
        assert!(by_id["68802"].is_underground);
        assert_eq!(by_id["68802"].floor_id.as_deref(), Some("159"));
        assert!(by_id["54086"].is_underground);
        assert_eq!(by_id["54086"].floor_id.as_deref(), Some("78"));
    }

    #[test]
    fn suggests_matching_underground_teleport_when_section_has_no_teleport() {
        let db = mock_db();
        let raw = json!({
            "title": "Underground Farm",
            "map_id": 2,
            "data": {
                "path": {
                    "sections": [{
                        "color_id": 1,
                        "relation": [{ "start_id": 50001, "start_type": 1, "end_id": 50002, "end_type": 1 }],
                        "system_points": [
                            { "id": 50001, "map_id": 2, "label_id": 430, "x_pos": 505.0, "y_pos": 605.0, "z_level": -1, "icon_sign": 1 },
                            { "id": 50002, "map_id": 2, "label_id": 430, "x_pos": 520.0, "y_pos": 615.0, "z_level": -1, "icon_sign": 1 }
                        ]
                    }]
                }
            }
        });
        let doc = parse_route_auto(&raw, Some(&db)).unwrap();
        let anchor = doc.sections[0].anchor_teleport.as_ref().expect("auto suggested");
        assert!(anchor.auto_suggested);
        assert_eq!(anchor.point_id.as_deref(), Some("99002"));
        assert_eq!(anchor.floor_id.as_deref(), Some("372"));
        assert!(anchor.is_underground);
    }

    #[test]
    fn linearizes_cyclic_branching_relations_and_parses_share_url() {
        let raw = json!({
            "title": "Branch & Cycle",
            "map_id": 9,
            "sections": [{
                "color_id": 4,
                "relation": [
                    { "start_id": 1, "end_id": 2 },
                    { "start_id": 2, "end_id": 3 },
                    { "start_id": 3, "end_id": 1 },
                    { "start_id": 2, "end_id": 4 }
                ],
                "system_points": [
                    { "id": 1, "label_id": 17, "x_pos": 0.0, "y_pos": 0.0 },
                    { "id": 2, "label_id": 17, "x_pos": 10.0, "y_pos": 0.0 },
                    { "id": 3, "label_id": 17, "x_pos": 30.0, "y_pos": 0.0 },
                    { "id": 4, "label_id": 17, "x_pos": 15.0, "y_pos": 0.0 }
                ]
            }]
        });
        let doc = parse_route_auto(&raw, None).unwrap();
        assert_eq!(doc.map_id, 9);
        assert_eq!(doc.sections[0].stops.len(), 4);

        let parsed = parse_hoyolab_route_share_url(
            "https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=en-us#/map/34?share_id=1768-abc-123&index=15&share_type=path",
        );
        assert_eq!(parsed, Some((34, "1768-abc-123".to_owned())));
    }

    #[test]
    fn route_library_save_list_load_delete_and_path_traversal_guard() {
        let dir = std::env::temp_dir().join(format!("gh_core_routes_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let doc = RouteDocument {
            title: "Inazuma Crystal Route!".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                color: "#38bdf8".to_owned(),
                anchor_teleport: None,
                stops: vec![RouteStop {
                    id: "1".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 10.0,
                    lng: 20.0,
                    ..Default::default()
                }],
                edges: Vec::new(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let saved_path = save_route_to_library(&dir, &doc).unwrap();
        assert!(saved_path.is_file());
        let list = list_saved_routes(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Inazuma Crystal Route!");

        let loaded = load_saved_route(&dir, &list[0].filename, None).unwrap();
        assert_eq!(loaded.title, "Inazuma Crystal Route!");

        assert!(load_saved_route(&dir, "../escape.json", None).is_err());
        assert!(delete_saved_route(&dir, &list[0].filename).unwrap());
        assert!(list_saved_routes(&dir).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_outer_envelope_metadata_and_personal_data_sections_shape() {
        let db = mock_db();
        let enveloped = json!({
            "action": "load",
            "title": "Winter Icelea",
            "description": "Winter Icelea * 69",
            "share_url": "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "path_id": "696714fe",
            "map_id": 2,
            "raw": {
                "retcode": 0,
                "data": {
                    "path": {
                        "obj_id": "696714fe",
                        "post_title": "",
                        "sections": [{
                            "color_id": 1,
                            "system_points": [
                                { "id": 36674, "label_id": 2, "x_pos": -4735.75, "y_pos": 4322.5 },
                                { "id": 77001, "label_id": 770, "x_pos": -4700.0, "y_pos": 4300.0 }
                            ],
                            "relation": [{ "start_id": 36674, "end_id": 77001 }]
                        }]
                    }
                }
            }
        });
        let doc = parse_route_auto(&enveloped, Some(&db)).expect("parse enveloped route");
        assert_eq!(doc.title, "Winter Icelea");
        assert_eq!(doc.description, "Winter Icelea * 69");
        assert_eq!(doc.source.path_id.as_deref(), Some("696714fe"));
        assert!(doc.source.share_url.as_deref().unwrap_or("").contains("share_id=abc"));
        assert_eq!(doc.map_id, 2);

        let personal = json!({
            "action": "load",
            "title": "Personal Route",
            "raw": {
                "retcode": 0,
                "data": {
                    "sections": [{
                        "color_id": 3,
                        "system_points": [
                            { "id": 88001, "map_id": 2, "label_id": 17, "x_pos": 10.0, "y_pos": 20.0 }
                        ]
                    }]
                }
            }
        });
        let pdoc = parse_route_auto(&personal, Some(&db)).expect("parse data.sections shape");
        assert_eq!(pdoc.title, "Personal Route");
        assert_eq!(pdoc.sections.len(), 1);
    }

    #[test]
    fn library_filename_rejects_drive_prefix_ads_reserved_and_non_route_extensions() {
        let dir = std::env::temp_dir().join(format!("gh_route_sec_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        for bad in [
            "D:target.json",
            "C:route.ghroute.json",
            "route.ghroute.json:ads",
            "CON.json",
            "nul.ghroute.json",
            "COM1.json",
            "LPT9.ghroute.json",
            "secret.txt",
            "noext",
            "../escape.json",
            "sub/file.json",
            "bad\nname.json",
        ] {
            assert!(
                load_saved_route(&dir, bad, None).is_err(),
                "load must reject {bad:?}"
            );
            assert!(
                delete_saved_route(&dir, bad).is_err(),
                "delete must reject {bad:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn iterative_dfs_handles_deep_linear_chain_and_caps_oversized_routes() {
        let n = MAX_ROUTE_NODES;
        let nodes: Vec<Value> = (0..n)
            .map(|i| {
                json!({
                    "id": format!("n{i}"),
                    "label_id": 17,
                    "x_pos": i as f64,
                    "y_pos": 0.0
                })
            })
            .collect();
        let rels: Vec<Value> = (0..n - 1)
            .map(|i| json!({ "start_id": format!("n{i}"), "end_id": format!("n{}", i + 1) }))
            .collect();
        let valid_deep = json!({
            "title": "Deep chain",
            "map_id": 2,
            "raw": { "retcode": 0, "data": { "sections": [{ "system_points": nodes, "relation": rels }] } }
        });
        let doc = parse_route_auto(&valid_deep, None).expect("iterative dfs must not overflow stack");
        assert_eq!(doc.sections[0].stops.len(), n);
        assert_eq!(doc.sections[0].stops[0].id, "n0");
        assert_eq!(doc.sections[0].stops[n - 1].id, "n9999");

        let too_many_nodes: Vec<Value> = (0..=MAX_ROUTE_NODES)
            .map(|i| json!({ "id": i + 1, "label_id": 17, "x_pos": 0.0, "y_pos": 0.0 }))
            .collect();
        let oversized = json!({
            "title": "Too many",
            "map_id": 2,
            "raw": { "retcode": 0, "data": { "sections": [{ "system_points": too_many_nodes }] } }
        });
        assert!(parse_route_auto(&oversized, None).is_err());
    }

    #[test]
    fn hoyolab_custom_pin_point_type_2_label_0_is_collectible() {
        let db = mock_db();
        let payload = json!({
            "title": "Personal Pin Route",
            "map_id": 2,
            "raw": {
                "retcode": 0,
                "data": {
                    "sections": [{
                        "name": "Custom S1",
                        "system_points": [
                            { "id": 1001, "label_id": 3, "x_pos": 100.0, "y_pos": 200.0 }
                        ],
                        "custom_points": [
                            { "id": "c_1", "label_id": 0, "x_pos": 130.0, "y_pos": 230.0, "point_name": "My Farm Pin" }
                        ],
                        "relations": [
                            { "point1": { "id": 1001, "point_type": 1 }, "point2": { "id": "c_1", "point_type": 2 } }
                        ]
                    }]
                }
            }
        });
        let doc = parse_route_auto(&payload, Some(&db)).expect("custom pin parse");
        assert_eq!(doc.sections[0].stops[0].kind, RouteStopKind::Teleport);
        assert_eq!(doc.sections[0].stops[1].kind, RouteStopKind::Collectible);
        assert_eq!(doc.sections[0].collectible_count(), 1);
    }

    /// BetterGI records where the character stands, and the farm auto-pass needs the app within 5 m of that.
    #[test]
    fn bettergi_stops_land_on_the_ground_and_old_saved_routes_move_once() {
        // (map, BetterGI x, y, HoYoLAB lat, lng). Maps 2, 9 and 36: where the app saw the player when BetterGI got
        // there in the real game. Maps 7 and 34: the HoYoLAB pin of the same plant or ore.
        let spots = [
            ("Teyvat", -1551.9, 2114.1, 205.2, 800.4),    // Mondstadt
            ("Teyvat", 1655.7, -636.2, 2955.1, -2406.6),  // Liyue
            ("Teyvat", -2381.1, -4130.4, 6447.5, 1629.8), // Inazuma
            ("Teyvat", 3083.4, 3452.5, -1132.1, -3834.2), // Fontaine
            ("Teyvat", 8185.4, -1933.6, 4251.4, -8934.2), // Natlan
            ("Enkanomiya", 573.5, -538.6, 806.2, -377.5),
            ("Enkanomiya", 1479.2, -141.5, 411.2, -1281.7),
            ("Enkanomiya", 542.1, 772.0, -502.0, -344.5),
            ("TheChasm", 640.4, 698.6, -97.9, -97.4),
            ("TheChasm", 285.0, 955.2, -349.6, 258.9),
            ("TheChasm", 700.5, 1050.5, -445.7, -155.9),
            ("SeaOfBygoneEras", 3929.6, 1251.0, 192.2, 73.2),
            ("SeaOfBygoneEras", 4492.3, 1624.3, -179.8, -490.2),
            ("SeaOfBygoneEras", 4627.4, 1734.1, -293.0, -627.0),
            ("AncientSacredMountain", -266.6, -278.8, 502.4, 113.4),
            ("AncientSacredMountain", -96.0, -253.2, 476.0, -58.8),
            ("AncientSacredMountain", 1.9, 539.7, -314.0, -154.1),
        ];
        let route = |map: &str, x: f64, y: f64| {
            json!({
                "info": { "name": "R", "map_name": map },
                "positions": [
                    { "x": x + 60.0, "y": y, "type": "teleport" },
                    { "x": x, "y": y, "type": "target" }
                ]
            })
        };
        for (map, x, y, lat, lng) in spots {
            let doc = parse_route_auto(&route(map, x, y), None).expect("bettergi route");
            let stop = &doc.sections[0].stops[1];
            let miss = (stop.lat - lat).hypot(stop.lng - lng);
            // The player passed this close while running by: 1 to 4.5 m, well inside the auto-pass.
            assert!(miss < 5.0, "{map} ({x}, {y}): {miss:.1} m from where the player stands");
            let again = parse_route_auto(&doc.to_value().unwrap(), None).expect("reload");
            assert_eq!(again.sections, doc.sections, "{map}: a saved route must not move again");

            // Saved by an older version: on the teleport pins, without the marker.
            let mut old = doc.clone();
            old.bgi_on_ground = false;
            for (stop, bx) in old.sections[0].stops.iter_mut().zip([x + 60.0, x]) {
                (stop.lat, stop.lng) = bettergi_to_hoyolab(doc.map_id, bx, y).unwrap();
            }
            let moved = parse_route_auto(&old.to_value().unwrap(), None).expect("old route");
            for (a, b) in moved.sections[0].stops.iter().zip(&doc.sections[0].stops) {
                assert!((a.lat - b.lat).hypot(a.lng - b.lng) < 1e-6, "{map}: {a:?} should be {b:?}");
            }
        }

        // A teleport snapped to its HoYoLAB pin stays on the pin.
        let db = mock_db();
        let doc = parse_route_auto(&route("Teyvat", 100.0, -50.0), Some(&db)).expect("with waypoints");
        for stop in doc.sections[0].stops.iter().filter(|s| !s.id.starts_with("bgi:")) {
            assert!(db.waypoints_for_map(2).iter().any(|w| w.y_pos == stop.lat && w.x_pos == stop.lng));
        }

        // Saved by an older version: no marker, still on the icon anchor.
        let old = json!({
            "format": ROUTE_FORMAT, "version": 1, "title": "Old", "map_id": 2, "source": { "provider": "merged" },
            "sections": [{ "stops": [
                { "id": "42", "kind": "teleport", "lat": 10.0, "lng": 20.0 },
                { "id": "bgi:0123456789abcdef:1", "kind": "collectible", "lat": 30.0, "lng": 40.0 }
            ] }]
        });
        let doc = parse_route_auto(&old, None).expect("old route");
        assert_eq!(doc.sections[0].stops.iter().map(|s| s.lat).collect::<Vec<_>>(), [10.0, 21.5]);
        let again = parse_route_auto(&doc.to_value().unwrap(), None).expect("reload");
        assert_eq!(again.sections, doc.sections);
        let merged = merge_route_documents("Merged", vec![doc.clone(), doc.clone()], None, None).expect("merge");
        let again = parse_route_auto(&merged.to_value().unwrap(), None).expect("reload merged");
        assert_eq!(again.sections, merged.sections);
    }

    #[test]
    fn bettergi_7_map_affine_and_auto_parse_split_teleports() {
        for mid in [2, 7, 9, 34, 36, 37, 40] {
            assert!(bettergi_to_hoyolab(mid, 100.0, -50.0).is_some(), "map {mid}");
        }
        assert!(bettergi_to_hoyolab(999, 0.0, 0.0).is_none());

        let db = mock_db();
        // Reverse solve map 2 TP (100.0, 200.0) into BetterGI coordinates:
        // lng = -0.99988449*bx - 748.1445 = 100 -> bx = -848.2425
        // lat = -0.99985422*by + 2327.7110 = 200 -> by = 2128.0212
        let bgi = json!({
            "info": {
                "name": "Artifact Spot A1",
                "author": "Yang-z",
                "map_name": "Teyvat",
                "description": "Fast investigation spots"
            },
            "positions": [
                { "x": -848.24, "y": 2128.02, "type": "teleport", "move_mode": "walk" },
                { "x": -898.24, "y": 2108.02, "type": "path", "move_mode": "dash" },
                { "x": -948.24, "y": 2088.02, "type": "target", "action": "investigate" },
                { "x": -500.0, "y": 1800.0, "type": "teleport", "move_mode": "walk" },
                { "x": -540.0, "y": 1780.0, "type": "path", "move_mode": "walk" }
            ]
        });
        let doc = parse_route_auto(&bgi, Some(&db)).expect("bettergi parse");
        assert_eq!(doc.source.provider, "bettergi");
        assert_eq!(doc.source.author.as_deref(), Some("Yang-z"));
        assert_eq!(doc.map_id, 2);
        assert_eq!(doc.sections.len(), 2);
        assert_eq!(doc.sections[0].stops[0].kind, RouteStopKind::Teleport);
        assert_eq!(doc.sections[0].stops[0].id, "99001");
        assert_eq!(doc.sections[0].collectible_count(), 1);
        // Second segment had no explicit action/target so its final non-TP stop is promoted
        assert_eq!(doc.sections[1].collectible_count(), 1);
    }

    #[test]
    fn merge_route_documents_preserves_sections_and_rejects_mixed_maps() {
        let db = mock_db();
        let d1 = parse_route_auto(
            &json!({
                "info": { "name": "Spot 1", "map_name": "Teyvat" },
                "positions": [
                    { "x": -848.24, "y": 2128.02, "type": "teleport" },
                    { "x": -880.0, "y": 2100.0, "type": "target" }
                ]
            }),
            Some(&db),
        )
        .unwrap();
        let d2 = parse_route_auto(
            &json!({
                "info": { "name": "Spot 2", "map_name": "Teyvat" },
                "positions": [
                    { "x": -900.0, "y": 2000.0, "type": "teleport" },
                    { "x": -930.0, "y": 1970.0, "type": "target" }
                ]
            }),
            Some(&db),
        )
        .unwrap();
        let d_enka = parse_route_auto(
            &json!({
                "info": { "name": "Enka Spot", "map_name": "Enkanomiya" },
                "positions": [
                    { "x": 100.0, "y": 100.0, "type": "target" }
                ]
            }),
            Some(&db),
        )
        .unwrap();

        let merged = merge_route_documents("Artifact Line A", vec![d1.clone(), d2.clone()], None, Some(&db))
            .expect("same-map merge");
        assert_eq!(merged.sections.len(), 2);
        assert_eq!(merged.sections[0].name, "Spot 1");
        assert_eq!(merged.sections[1].name, "Spot 2");
        assert_eq!(merged.total_collectibles(), 2);

        assert!(merge_route_documents("Mixed", vec![d1.clone(), d_enka.clone()], None, Some(&db)).is_err());
        let filtered = merge_route_documents("Filtered", vec![d1, d2, d_enka], Some(2), Some(&db))
            .expect("filtered merge keeps map 2 only");
        assert_eq!(filtered.sections.len(), 2);
    }

    #[test]
    fn merge_route_documents_preserves_single_document_metadata_and_colors() {
        let db = mock_db();
        let single = RouteDocument {
            format: ROUTE_FORMAT.to_owned(),
            version: ROUTE_SCHEMA_VERSION,
            title: "Liyue Crystal Custom".to_owned(),
            description: "Bring Zhongli + claymore".to_owned(),
            map_id: 2,
            map_name: "Teyvat".to_owned(),
            source: RouteSource {
                provider: "hoyolab".to_owned(),
                path_id: Some("path_42".to_owned()),
                share_url: Some("https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=42".to_owned()),
                author: Some("Traveler".to_owned()),
            },
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Mt. Aocang".to_owned(),
                    color: "#abcdef".to_owned(),
                    stops: vec![RouteStop {
                        id: "s1_1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 100.0,
                        lng: 100.0,
                        name: "Crystal Chunk".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Guyun Stone Forest".to_owned(),
                    color: "#123456".to_owned(),
                    stops: vec![RouteStop {
                        id: "s2_1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 120.0,
                        lng: 130.0,
                        name: "Crystal Chunk 2".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let out = merge_route_documents("", vec![single.clone()], None, Some(&db))
            .expect("single-doc import");
        assert_eq!(out.title, "Liyue Crystal Custom");
        assert_eq!(out.description, "Bring Zhongli + claymore");
        assert_eq!(out.source.provider, "hoyolab");
        assert_eq!(out.source.path_id.as_deref(), Some("path_42"));
        assert_eq!(
            out.source.share_url.as_deref(),
            Some("https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=42")
        );
        assert_eq!(out.source.author.as_deref(), Some("Traveler"));
        assert_eq!(out.sections[0].color, "#abcdef");
        assert_eq!(out.sections[1].color, "#123456");

        // Merging multiple files keeps today's behaviour (palette re-coloring, cleared description/source links).
        let merged = merge_route_documents("Combined", vec![single.clone(), single], None, Some(&db))
            .expect("multi-doc merge");
        assert_eq!(merged.title, "Combined");
        assert!(merged.description.is_empty());
        assert!(merged.source.path_id.is_none());
        assert!(merged.source.share_url.is_none());
        assert!(merged.source.author.is_none());
        assert_eq!(merged.sections[0].color, palette_color(0, 0));
        assert_eq!(merged.sections[1].color, palette_color(0, 1));
    }

    #[test]
    fn build_route_doc_from_pins_clusters_by_teleport_splits_chunks_and_runs_tsp() {
        let mut db = mock_db();
        db.maps.get_mut(&2).unwrap().waypoints.push(WaypointEntry {
            id: 2002,
            label_id: 3,
            is_primary: true,
            x_pos: 2000.0,
            y_pos: 2000.0,
            area_id: 0,
            map_id: 2,
            z_level: 0,
            icon_sign: 0,
            point_group: None,
        });
        let pins = vec![
            RoutePinInput { id: "p1".into(), lat: 210.0, lng: 140.0, name: "Far A".into(), is_custom: true, ..Default::default() },
            RoutePinInput { id: "p2".into(), lat: 205.0, lng: 110.0, name: "Near A".into(), is_custom: true, ..Default::default() },
            RoutePinInput { id: "p3".into(), lat: 2020.0, lng: 2030.0, name: "Cluster B 1".into(), ..Default::default() },
            RoutePinInput { id: "p4".into(), lat: 2010.0, lng: 2010.0, name: "Cluster B 2".into(), ..Default::default() },
        ];
        let doc = build_route_doc_from_pins(
            "My Farm",
            2,
            "hoyolab",
            &pins,
            BuildRouteFromPinsOptions {
                optimize: true,
                cluster_by_teleport: true,
                max_stops_per_section: 3,
            },
            Some(&db),
        )
        .expect("build TSP route");
        assert_eq!(doc.sections.len(), 2);
        assert_eq!(doc.total_collectibles(), 4);
        assert_eq!(doc.sections[0].stops[0].kind, RouteStopKind::Teleport);
        assert_eq!(doc.sections[0].stops[1].id, "p2");
        assert_eq!(doc.sections[0].stops[2].id, "p1");

        // Chunk splitting when cluster exceeds max_stops_per_section (minimum 3)
        let many_pins: Vec<RoutePinInput> = (0..7)
            .map(|i| RoutePinInput {
                id: format!("m{i}"),
                lat: 200.0 + f64::from(i) * 5.0,
                lng: 100.0 + f64::from(i) * 5.0,
                ..Default::default()
            })
            .collect();
        let split = build_route_doc_from_pins(
            "Chunked",
            2,
            "hoyolab",
            &many_pins,
            BuildRouteFromPinsOptions {
                optimize: true,
                cluster_by_teleport: true,
                max_stops_per_section: 3,
            },
            Some(&db),
        )
        .expect("split large cluster");
        assert_eq!(split.sections.len(), 3);
        assert_eq!(split.total_collectibles(), 7);
    }

    #[test]
    fn suggested_filename_folds_diacritics_and_avoids_multilingual_collisions() {
        assert_eq!(
            fold_latin_diacritics_to_ascii("Tuyến Đường Thánh Di Vật Đỏ"),
            "tuyen duong thanh di vat do"
        );
        let d_zh_1 = RouteDocument {
            title: "蒲公英籽 (3 files)".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_dir:repo/pathing/地方特产/蒙德/蒲公英籽/".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let d_zh_2 = RouteDocument {
            title: "水晶块 (3 files)".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_dir:repo/pathing/矿物/水晶块/".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let d_ja_1 = RouteDocument {
            title: "聖遺物ルート A".to_owned(),
            map_id: 2,
            ..Default::default()
        };
        let d_ja_2 = RouteDocument {
            title: "聖遺物ルート B".to_owned(),
            map_id: 2,
            ..Default::default()
        };
        let d_vi = RouteDocument {
            title: "Tuyến Đường Thánh Di Vật".to_owned(),
            map_id: 2,
            ..Default::default()
        };
        let f_zh_1 = d_zh_1.suggested_filename();
        let f_zh_2 = d_zh_2.suggested_filename();
        let f_ja_1 = d_ja_1.suggested_filename();
        let f_ja_2 = d_ja_2.suggested_filename();
        let f_vi = d_vi.suggested_filename();

        assert_ne!(f_zh_1, f_zh_2);
        assert_ne!(f_ja_1, f_ja_2);
        assert!(f_vi.starts_with("tuyen-duong-thanh-di-vat-"));
        assert!(f_vi.ends_with(".ghroute.json"));
        assert_eq!(f_zh_1, d_zh_1.suggested_filename(), "deterministic hash");
    }

    #[test]
    fn legacy_routes_migration_and_persisted_state_roundtrip_and_cap() {
        let base = std::env::temp_dir().join(format!("gh_route_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let legacy = base.join("legacy");
        let target = base.join("target");
        let state_path = base.join("route_state.json");

        let doc1 = RouteDocument {
            title: "Legacy Farm 1".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![RouteStop {
                    id: "bgi:1".to_owned(),
                    kind: RouteStopKind::Collectible,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let saved_legacy = save_route_to_library(&legacy, &doc1).unwrap();
        let fname = saved_legacy.file_name().unwrap().to_string_lossy().to_string();

        assert_eq!(migrate_legacy_routes_dir(&legacy, &target), 1);
        assert_eq!(migrate_legacy_routes_dir(&legacy, &target), 0, "idempotent skip");
        assert!(target.join(&fname).is_file());
        assert!(saved_legacy.is_file(), "lossless migration preserves legacy copy");

        let list = list_saved_routes(&target).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].repeatable);

        let mut pstate = PersistedRouteState {
            version: PERSISTED_ROUTE_STATE_VERSION,
            active_filename: Some("keep-active.ghroute.json".to_owned()),
            active_inline_doc: None,
            progress_by_key: BTreeMap::new(),
        };
        for i in 0..230usize {
            pstate.progress_by_key.insert(
                if i == 0 {
                    "keep-active.ghroute.json".to_owned()
                } else {
                    format!("route-{i}.ghroute.json")
                },
                PersistedRouteEntry {
                    active_section_idx: i % 5,
                    collected_ids: vec![format!("s{i}")],
                    passed_waypoints: vec![(0, format!("w{i}"))],
                    updated_at_ms: i as u64,
                    last_reset_ms: 0,
                    total_collectibles: 10,
                    ..Default::default()
                },
            );
        }
        save_persisted_route_state(&state_path, &pstate).unwrap();
        let reloaded = load_persisted_route_state(&state_path);
        assert_eq!(reloaded.progress_by_key.len(), 200);
        assert!(reloaded.progress_by_key.contains_key("keep-active.ghroute.json"));
        assert!(reloaded.progress_by_key.contains_key("route-229.ghroute.json"));
        assert!(!reloaded.progress_by_key.contains_key("route-1.ghroute.json"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn wave3_route_doc_bounds_title_ram_cycles_and_multisection_totals() {
        // 1. 10,000 BetterGI stops with a 100 KiB title stays tightly capped (<< 8 MiB)
        let huge_title = "X".repeat(100 * 1024);
        let positions: Vec<Value> = (0..10_000)
            .map(|i| {
                json!({
                    "x": (i as f64) * 10.0,
                    "y": (i as f64) * 10.0,
                    "type": "path",
                    "move_mode": "walk"
                })
            })
            .collect();
        let bgi = json!({
            "info": { "name": huge_title, "map_name": "Teyvat" },
            "positions": positions
        });
        let doc_bgi = BetterGiRouteAdapter.parse(&bgi, None).unwrap();
        assert!(doc_bgi.title.len() <= MAX_ROUTE_TITLE_BYTES);
        assert!(doc_bgi.sections[0].stops[0].name.len() <= MAX_ROUTE_TITLE_BYTES);

        // 2. 5,000 disjoint 2-cycles in HoYoLAB linearize_nodes finish in < 100 ms
        let nodes_5k: Vec<RawPointNode> = (0..10_000)
            .map(|i| RawPointNode {
                key: format!("1:{i}"),
                bare_id: i.to_string(),
                stop: RouteStop {
                    id: i.to_string(),
                    kind: RouteStopKind::Collectible,
                    lat: (i as f64) * 2.0,
                    lng: (i as f64) * 3.0,
                    ..Default::default()
                },
            })
            .collect();
        let mut rels_5k = Vec::with_capacity(10_000);
        for c in 0..5_000 {
            let a = c * 2;
            let b = a + 1;
            rels_5k.push(json!({"start_id": a.to_string(), "start_type": 1, "end_id": b.to_string(), "end_type": 1}));
            rels_5k.push(json!({"start_id": b.to_string(), "start_type": 1, "end_id": a.to_string(), "end_type": 1}));
        }
        let t0 = std::time::Instant::now();
        let (lin_stops, _) = linearize_nodes(&nodes_5k, &rels_5k);
        assert_eq!(lin_stops.len(), 10_000);
        assert!(t0.elapsed() < std::time::Duration::from_millis(150), "took {:?}", t0.elapsed());

        // 3. Multi-section HoYoLAB route exceeding MAX_ROUTE_NODES cumulatively is rejected
        let mk_pts = |start: usize, count: usize| -> Vec<Value> {
            (start..start + count)
                .map(|i| json!({"id": i.to_string(), "lat": i as f64, "lng": i as f64}))
                .collect()
        };
        let multi = json!({
            "path": {
                "sections": [
                    {"name": "S1", "system_points": mk_pts(0, 6_000)},
                    {"name": "S2", "system_points": mk_pts(10_000, 6_000)}
                ]
            }
        });
        assert!(HoYoLabRouteAdapter.parse(&multi, None).is_err());
    }

    #[test]
    fn route_stop_guide_pin_id_sanitization_and_serde_roundtrip() {
        assert_eq!(sanitize_guide_pin_id(Some("  123456 ")), Some("123456".to_owned()));
        assert_eq!(sanitize_guide_pin_id(Some("")), None);
        assert_eq!(sanitize_guide_pin_id(Some("bgi:123")), None);
        assert_eq!(sanitize_guide_pin_id(Some("123/../4")), None);
        assert_eq!(sanitize_guide_pin_id(Some(&"9".repeat(25))), None);

        let raw = json!({
            "format": ROUTE_FORMAT,
            "version": ROUTE_SCHEMA_VERSION,
            "title": "Enriched Route",
            "map_id": 2,
            "sections": [{
                "index": 0,
                "name": "S1",
                "stops": [
                    {
                        "id": "bgi:abcd:1",
                        "kind": "collectible",
                        "lat": 10.0,
                        "lng": 20.0,
                        "guide_pin_id": " 987654 "
                    },
                    {
                        "id": "bgi:abcd:2",
                        "kind": "collectible",
                        "lat": 12.0,
                        "lng": 22.0,
                        "guide_pin_id": "https://evil.example/987"
                    }
                ]
            }]
        });
        let doc = GhRouteJsonAdapter.parse(&raw, None).unwrap();
        assert_eq!(doc.sections[0].stops[0].guide_pin_id.as_deref(), Some("987654"));
        assert_eq!(doc.sections[0].stops[1].guide_pin_id, None);
        let serialized = doc.to_value().unwrap();
        assert_eq!(serialized["sections"][0]["stops"][0]["guide_pin_id"], "987654");
        assert!(serialized["sections"][0]["stops"][1].get("guide_pin_id").is_none());
    }

    #[test]
    fn route_section_disabled_serde_roundtrip() {
        let raw = json!({
            "format": ROUTE_FORMAT,
            "version": ROUTE_SCHEMA_VERSION,
            "title": "Section Filter Test",
            "map_id": 2,
            "sections": [
                {
                    "index": 0,
                    "name": "S1",
                    "stops": [{ "id": "bgi:1", "kind": "collectible", "lat": 1.0, "lng": 2.0 }]
                },
                {
                    "index": 1,
                    "name": "S2",
                    "disabled": true,
                    "stops": [{ "id": "bgi:2", "kind": "collectible", "lat": 3.0, "lng": 4.0 }]
                }
            ]
        });
        let doc = GhRouteJsonAdapter.parse(&raw, None).unwrap();
        assert!(!doc.sections[0].disabled);
        assert!(doc.sections[1].disabled);

        let serialized = doc.to_value().unwrap();
        assert!(serialized["sections"][0].get("disabled").is_none());
        assert_eq!(serialized["sections"][1]["disabled"], true);

        let roundtrip = GhRouteJsonAdapter.parse(&serialized, None).unwrap();
        assert!(!roundtrip.sections[0].disabled);
        assert!(roundtrip.sections[1].disabled);
    }

    #[test]
    fn route_section_area_enrichment_and_serde_roundtrip() {
        use crate::multimap::{AreaEntry, MapMeta};
        use std::collections::BTreeMap;

        let mut maps = BTreeMap::new();
        maps.insert(
            2,
            MapMeta {
                id: 2,
                name: "Teyvat".to_owned(),
                areas: vec![
                    AreaEntry {
                        id: 2,
                        name: "Liyue".to_owned(),
                        name_en: Some("Liyue".to_owned()),
                    },
                    AreaEntry {
                        id: 11,
                        name: "Natlan".to_owned(),
                        name_en: Some("Natlan".to_owned()),
                    },
                ],
                waypoints: vec![
                    WaypointEntry {
                        id: 1748,
                        label_id: 3,
                        is_primary: true,
                        x_pos: -1473.0,
                        y_pos: 1263.0,
                        area_id: 2,
                        map_id: 2,
                        ..Default::default()
                    },
                    WaypointEntry {
                        id: 9001,
                        label_id: 3,
                        is_primary: true,
                        x_pos: -4500.0,
                        y_pos: -800.0,
                        area_id: 11,
                        map_id: 2,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let db = MultimapDb {
            maps,
            ..Default::default()
        };

        let raw = json!({
            "format": ROUTE_FORMAT,
            "version": ROUTE_SCHEMA_VERSION,
            "title": "Cross-Nation Route",
            "map_id": 2,
            "sections": [
                {
                    "index": 0,
                    "name": "Liyue Part",
                    "anchor_teleport": { "point_id": "1748", "lat": 1263.0, "lng": -1473.0 },
                    "stops": [{ "id": "bgi:1", "kind": "collectible", "lat": 1260.0, "lng": -1520.0 }]
                },
                {
                    "index": 1,
                    "name": "Natlan Part",
                    "stops": [{ "id": "bgi:2", "kind": "collectible", "lat": -820.0, "lng": -4490.0 }]
                },
                {
                    "index": 2,
                    "name": "Far Unknown",
                    "stops": [{ "id": "bgi:3", "kind": "collectible", "lat": 20000.0, "lng": 20000.0 }]
                }
            ]
        });
        let doc = GhRouteJsonAdapter.parse(&raw, Some(&db)).unwrap();
        assert_eq!(doc.sections[0].area_id, Some(2));
        assert_eq!(doc.sections[0].area_name.as_deref(), Some("Liyue"));
        assert_eq!(doc.sections[1].area_id, Some(11));
        assert_eq!(doc.sections[1].area_name.as_deref(), Some("Natlan"));
        assert_eq!(doc.sections[2].area_id, None);
        assert_eq!(doc.sections[2].area_name, None);

        let serialized = doc.to_value().unwrap();
        assert_eq!(serialized["sections"][0]["area_id"], 2);
        assert_eq!(serialized["sections"][0]["area_name"], "Liyue");
        assert!(serialized["sections"][2].get("area_id").is_none());
        assert!(serialized["sections"][2].get("area_name").is_none());

        let roundtrip = GhRouteJsonAdapter.parse(&serialized, None).unwrap();
        assert_eq!(roundtrip.sections[0].area_id, Some(2));
        assert_eq!(roundtrip.sections[1].area_name.as_deref(), Some("Natlan"));
    }

    #[test]
    fn bettergi_deduplicates_stacked_targets_and_skips_orientation_and_movement_scripts() {
        let bgi = json!({
            "info": { "name": "Artifact Line Test", "map_name": "Teyvat" },
            "positions": [
                { "x": -848.24, "y": 2128.02, "type": "teleport" },
                // Camera orientation helper right before a path at the exact same coords: must not suppress the path.
                { "x": -855.00, "y": 2120.00, "type": "orientation" },
                { "x": -855.00, "y": 2120.00, "type": "path", "move_mode": "walk" },
                // Movement-only scripts & traversal helpers on path must stay Waypoints.
                { "x": -880.00, "y": 2100.00, "type": "path", "move_mode": "dash", "action": "combat_script", "action_params": "keypress(VK_SPACE),wait(0.5),click" },
                { "x": -900.00, "y": 2080.00, "type": "path", "action": "up_down_grab_leaf" },
                { "x": -920.00, "y": 2060.00, "type": "path", "action": "exit_and_relogin" },
                { "x": -940.00, "y": 2040.00, "type": "path", "action": "stop_flying" },
                // Stacked artifact targets: 0.0m, 0.2m, 1.8m collapse into 1; 2.9m stays distinct.
                { "x": -960.00, "y": 2020.00, "type": "target", "move_mode": "walk", "action": "combat_script", "action_params": "wait(0.2),keypress(x)" },
                { "x": -960.15, "y": 2020.13, "type": "target", "move_mode": "walk" },
                { "x": -961.80, "y": 2020.00, "type": "target", "move_mode": "walk" },
                { "x": -962.90, "y": 2020.00, "type": "target", "move_mode": "walk" },
                // Real collectible actions on path (skill combat_script, fight, mining, investigate, pick_around, *_collect).
                { "x": -980.00, "y": 2000.00, "type": "path", "action": "combat_script", "action_params": "zhongli e(hold)" },
                { "x": -1000.00, "y": 1980.00, "type": "path", "action": "fight" },
                { "x": -1020.00, "y": 1960.00, "type": "path", "action": "mining" },
                { "x": -1040.00, "y": 1940.00, "type": "path", "action": "investigate" },
                { "x": -1060.00, "y": 1920.00, "type": "path", "action": "pick_around" },
                { "x": -1080.00, "y": 1900.00, "type": "path", "action": "nahida_collect" }
            ]
        });

        let doc = parse_route_auto(&bgi, None).expect("parse bettergi");
        assert_eq!(doc.sections.len(), 1);
        let sec = &doc.sections[0];

        // 2 distinct target spots (-960 & -962.9) + 6 genuine collectible action paths = 8 collectibles.
        assert_eq!(sec.collectible_count(), 8);

        // Path at (-855, 2120) survived orientation skip as a Waypoint.
        let (exp_lat, exp_lng) = bettergi_to_ground(2, -855.0, 2120.0).unwrap();
        assert!(sec.stops.iter().any(|s| {
            s.kind == RouteStopKind::Waypoint
                && (s.lat - exp_lat).abs() < 1e-4
                && (s.lng - exp_lng).abs() < 1e-4
        }));

        // Movement-only path helpers became Waypoints, not Collectibles.
        for wp_bx in [-880.0, -900.0, -920.0, -940.0] {
            let (wlat, wlng) = bettergi_to_ground(2, wp_bx, 2980.0 + wp_bx).unwrap();
            assert!(
                sec.stops.iter().any(|s| {
                    s.kind == RouteStopKind::Waypoint
                        && (s.lat - wlat).abs() < 1e-4
                        && (s.lng - wlng).abs() < 1e-4
                }),
                "expected Waypoint for bx={wp_bx}"
            );
        }

        // Peaceful movement-only combat_script on target did not emit "combat_script" in stop.note.
        let first_col = sec
            .stops
            .iter()
            .find(|s| s.kind == RouteStopKind::Collectible)
            .unwrap();
        assert!(!first_col.note.contains("combat_script"));
        assert!(!first_col.note.contains("wait("));
        assert_eq!(first_col.note, "walk");

        // Edges stay valid, acyclic per step, and free of self-loops.
        assert!(!sec.edges.is_empty());
        for w in sec.edges.windows(2) {
            assert_ne!(w[0], (w[1].1, w[1].0));
        }
        for &(a, b) in &sec.edges {
            assert_ne!(a, b);
            assert!(a < sec.stops.len() && b < sec.stops.len());
        }
    }

    #[test]
    fn bettergi_dedup_respects_floor_and_legacy_ghroute_json_while_preserving_hoyolab() {
        // Legacy saved .ghroute.json from BetterGI gets deduplicated on load, keeping the first
        // stop ID, migrating guide metadata from the collapsed duplicate, and respecting floors.
        let raw_bgi_saved = json!({
            "format": ROUTE_FORMAT,
            "version": ROUTE_SCHEMA_VERSION,
            "title": "Artifact Investigation Line A",
            "map_id": 2,
            "source": { "provider": "bettergi" },
            "sections": [{
                "index": 0,
                "name": "S1",
                "stops": [
                    { "id": "1748", "kind": "teleport", "lat": 1263.0, "lng": -1473.0 },
                    { "id": "bgi:251ad0ad9bcda2e0:11", "kind": "collectible", "lat": 1386.27, "lng": -1390.24 },
                    {
                        "id": "bgi:251ad0ad9bcda2e0:12",
                        "kind": "collectible",
                        "lat": 1386.11,
                        "lng": -1390.12,
                        "guide_pin_id": "5641",
                        "img_url": "https://example.com/guide.jpg"
                    },
                    {
                        "id": "bgi:251ad0ad9bcda2e0:13",
                        "kind": "collectible",
                        "lat": 1386.27,
                        "lng": -1390.24,
                        "is_underground": true,
                        "floor_id": "999"
                    }
                ],
                "edges": [[0, 1], [1, 2], [2, 3]]
            }]
        });
        let doc_bgi = GhRouteJsonAdapter.parse(&raw_bgi_saved, None).unwrap();
        let s = &doc_bgi.sections[0];
        assert_eq!(s.stops.len(), 3);
        assert_eq!(s.collectible_count(), 2);
        assert_eq!(s.stops[1].id, "bgi:251ad0ad9bcda2e0:11");
        assert_eq!(s.stops[1].guide_pin_id.as_deref(), Some("5641"));
        assert_eq!(s.stops[1].img_url, "https://example.com/guide.jpg");
        assert_eq!(s.stops[2].id, "bgi:251ad0ad9bcda2e0:13");
        assert_eq!(s.edges, vec![(0, 1), (1, 2)]);

        // Non-BetterGI (HoYoLAB) routes keep close collectibles untouched.
        let raw_hoyolab = json!({
            "format": ROUTE_FORMAT,
            "version": ROUTE_SCHEMA_VERSION,
            "title": "HoYoLAB Close Chests",
            "map_id": 2,
            "source": { "provider": "hoyolab" },
            "sections": [{
                "index": 0,
                "name": "S1",
                "stops": [
                    { "id": "1001", "kind": "collectible", "lat": 1386.27, "lng": -1390.24 },
                    { "id": "1002", "kind": "collectible", "lat": 1386.11, "lng": -1390.12 }
                ],
                "edges": [[0, 1]]
            }]
        });
        let doc_hoyo = GhRouteJsonAdapter.parse(&raw_hoyolab, None).unwrap();
        assert_eq!(doc_hoyo.sections[0].collectible_count(), 2);
        assert_eq!(doc_hoyo.sections[0].edges, vec![(0, 1)]);
    }

    #[test]
    fn infer_respawn_hours_matches_category_keywords() {
        assert_eq!(infer_respawn_hours("artifacts/route_a", "Di Vật A", true), Some(12));
        assert_eq!(infer_respawn_hours("狗粮/A", "Artifact Investigation", true), Some(12));
        assert_eq!(infer_respawn_hours("mora/elite_400", "Farm Mora", true), Some(24));
        assert_eq!(infer_respawn_hours("monsters/fatui", "Quái Tinh Anh", true), Some(24));
        assert_eq!(infer_respawn_hours("minerals/crystal", "Quặng Thủy Tinh", true), Some(72));
        assert_eq!(infer_respawn_hours("specialties/valberry", "Valberry", true), Some(48));
        assert_eq!(infer_respawn_hours("artifacts/route_a", "One-time chests", false), None);
    }

    #[test]
    fn strict_hoyolab_web_url_and_share_url_reject_spoofing_and_userinfo() {
        assert!(is_strict_hoyolab_web_url(
            "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc_123-XYZ"
        ));
        assert!(is_strict_hoyolab_web_url("https://ACT.HOYOLAB.COM/path"));
        assert!(is_strict_hoyolab_web_url("https://act.hoyolab.com?share_id=1"));
        assert!(is_strict_hoyolab_web_url("https://act.hoyolab.com#map"));

        for bad in [
            "",
            "http://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "https://act.hoyolab.com.evil.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "https://evil.com@act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "https://act.hoyolab.com@evil.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "https://act.hoyolab.com:443/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "https://act.hoyolab.com:8443/ys/app/interactive-map/index.html#/map/2?share_id=abc",
            "javascript:alert(1)",
            "https://sub.act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc",
        ] {
            assert!(!is_strict_hoyolab_web_url(bad), "must reject {bad}");
            assert_eq!(parse_hoyolab_route_share_url(bad), None, "share url must reject {bad}");
        }

        // Reject invalid share_id characters and excessive length.
        assert_eq!(
            parse_hoyolab_route_share_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=bad!id"
            ),
            None
        );
        let long_id = "a".repeat(129);
        assert_eq!(
            parse_hoyolab_route_share_url(&format!(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id={long_id}"
            )),
            None
        );
        assert_eq!(
            parse_hoyolab_route_share_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/34?share_id=valid_id-99"
            ),
            Some((34, "valid_id-99".to_owned()))
        );
        // Reject substring query-key spoofing, whitespace/quotes/backslash/control chars, and >2048 length.
        assert_eq!(
            parse_hoyolab_route_share_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?my_share_id=fake123"
            ),
            None
        );
        assert_eq!(
            parse_hoyolab_route_share_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html?x=1&fake_share_id=bad#/map/2?share_id=real_99"
            ),
            Some((2, "real_99".to_owned()))
        );
        for bad_chars in [
            "https://act.hoyolab.com/ys/map?share_id=a\tb",
            "https://act.hoyolab.com/ys/map?share_id=a\"b",
            "https://act.hoyolab.com/ys/map?share_id=a\\b",
            "https://act.hoyolab.com/ys/map?share_id=a<b>c",
            "https://act.hoyolab.com/ys/map?a=1 2",
        ] {
            assert!(!is_strict_hoyolab_web_url(bad_chars), "must reject {bad_chars:?}");
        }
        let over_2048 = format!("https://act.hoyolab.com/{}", "x".repeat(2050));
        assert!(!is_strict_hoyolab_web_url(&over_2048));
    }

    #[test]
    fn load_and_list_saved_routes_enforce_16mib_cap() {
        let dir = std::env::temp_dir().join(format!(
            "gh_route_cap_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let big_path = dir.join("oversized.ghroute.json");
        let f = fs::File::create(&big_path).unwrap();
        f.set_len((MAX_ROUTE_FILE_BYTES + 1) as u64).unwrap();
        drop(f);
        assert!(load_saved_route(&dir, "oversized.ghroute.json", None).is_err());
        let listed = list_saved_routes(&dir).unwrap();
        assert!(listed.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
