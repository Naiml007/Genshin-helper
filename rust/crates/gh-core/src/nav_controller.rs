//! Navigation Sticky Target Controller & 1-second Collected Hold Guard (`src/nav_controller.py`).
//!
//! Ported from `src/nav_controller.py` plus pure-data normalization helpers from `main.py`.

use crate::route_doc::{
    RouteDocument, RouteStopKind, infer_respawn_hours, is_repeatable_farm_doc,
};
use crate::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f64::consts::PI;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub const ARRIVED_DISTANCE_M: f64 = 12.0;
pub const SPOT_CARD_DISTANCE_M: f64 = 20.0;
pub const PROXIMITY_TAKEOVER_M: f64 = 12.0;
pub const PROXIMITY_TAKEOVER_MARGIN_M: f64 = 8.0;
pub const CLOSER_RATIO: f64 = 0.75;
pub const CLOSER_MARGIN_M: f64 = 5.0;
pub const OFF_AXIS_TARGET_CLOSER_RATIO: f64 = 0.85;
pub const OFF_AXIS_TARGET_CLOSER_MARGIN_M: f64 = 3.5;
pub const CLOSER_DWELL_S: f64 = 0.5;
pub const TELEPORT_JUMP_M: f64 = 50.0;
pub const LOCK_ON_ANGLE_DEG: f64 = 12.0;
pub const BEHIND_ANGLE_DEG: f64 = 135.0;
pub const NAV_MARK_CONFIRM_DIST_M: f64 = 25.0;
pub const AUTO_DETOUR_ENTER_M: f64 = 15.0;
pub const AUTO_DETOUR_EXIT_M: f64 = 20.0;
pub const AUTO_DETOUR_ROUTE_CLEARANCE_ENTER_M: f64 = 25.0;
pub const AUTO_DETOUR_ROUTE_CLEARANCE_EXIT_M: f64 = 22.0;
pub const AUTO_DETOUR_DISMISS_RESET_M: f64 = 40.0;
/// Arrival radius of a later `waypoint` / `collectible` stop when a route catches up.
const ROUTE_CATCH_UP_WAYPOINT_M: f64 = 22.0;
const ROUTE_CATCH_UP_COLLECTIBLE_M: f64 = 12.0;
/// A waypoint counts as passed wide when the player came at least this close to it...
const ROUTE_PASS_WIDE_M: f64 = 50.0;
/// ...and has since moved this much farther away again.
const ROUTE_PASS_LEAVE_M: f64 = 8.0;
/// A stop counts as walked up to when the player got this much closer since the current stop
/// became the target, or stands on it. Keeps a stop that merely lies nearby (up a cliff, or on
/// the way back of a loop) from being taken before the player goes there.
const ROUTE_APPROACH_M: f64 = 6.0;
const ROUTE_ON_STOP_M: f64 = 3.0;
pub const MANUAL_DETOUR_RADIUS_M: f64 = 150.0;
pub const MAX_FOCUS_KEYS: usize = 256;
pub const MAX_FOCUS_KEY_LEN: usize = 64;

/// Normalizes a dynamic focus key (e.g. `"id:5"` or `"cat:anemoculus"`).
/// Rejects empty strings and strings exceeding `MAX_FOCUS_KEY_LEN` bytes.
pub fn normalize_focus_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FOCUS_KEY_LEN {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// Returns `true` when `focus_keys` is empty (no filter) or the pin matches at least one key
/// (`id:<label_id>`, `cat:<category_lower>`, or bare `<category_lower>`).
pub fn pin_matches_focus_keys(
    label_id: Option<i64>,
    category: &str,
    focus_keys: &HashSet<String>,
) -> bool {
    if focus_keys.is_empty() {
        return true;
    }
    if let Some(lid) = label_id
        && lid > 0
        && focus_keys.contains(&format!("id:{lid}"))
    {
        return true;
    }
    let cat = category.trim();
    if !cat.is_empty() {
        let lower = cat.to_ascii_lowercase();
        if focus_keys.contains(&lower) {
            return true;
        }
        let prefixed = format!("cat:{lower}");
        if focus_keys.contains(&prefixed) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq)]
pub enum DetourLockResult {
    Locked(NavPin),
    Cycled(NavPin),
    NoNearbyOffRoute,
}

pub const HEADING_BONUS_MAX_M: f64 = 8.0;
pub const HEADING_ALIGN_FULL_DEG: f64 = 35.0;
pub const HEADING_ALIGN_ZERO_DEG: f64 = 105.0;

pub const DEFAULT_PROTECT_SECONDS: f64 = 8.0;
pub const ROLLBACK_PROTECT_SECONDS: f64 = 5.0;
pub const DEFAULT_HOLD_DURATION_SECONDS: f64 = 1.0;
pub const MANUAL_UNMARK_GRACE_SECS: f64 = 15.0;

pub const TAKEOVER_TARGET_AHEAD_DEG: f64 = 75.0;
pub const TAKEOVER_CAND_BEHIND_DEG: f64 = 110.0;

/// Alt+E cycling: pins within this angle of the camera heading count as ahead and come first.
pub const CYCLE_AHEAD_HALF_DEG: f64 = 45.0;
pub type ExportedRouteProgress = (usize, Vec<String>, Vec<(usize, String)>, usize);

/// Alt+E cycling: walking this far from where a run of presses began starts a new run.
pub const CYCLE_REANCHOR_M: f64 = 20.0;
/// Alt+E cycling: turning the camera this much re-sorts the pins not visited yet, so the next
/// press follows where the player now looks. Smaller wobble keeps the order.
pub const CYCLE_REANCHOR_DEG: f64 = 30.0;
pub const COVERAGE_INSIDE_FACTOR: f64 = 0.97;

pub const GENERIC_PIN_NAMES: &[&str] = &[
    "map pin",
    "điểm đánh dấu",
    "マップピン",
    "метка на карте",
    "метка",
    "маркер",
    "地图点位",
    "pin",
    "mini-hud chỉ đường",
];

pub const TIER6_OCULUS_LABEL_IDS: &[i64] = &[
    5, 6, 194, 403, 508, 626, 694, 833, // Oculi (live)
    141, 357, 470, 554, 834, 791, 271, // Agate, Lumenspar, Plume, Carp, Wing, Memory, Voucher
    147, 210, 345, 395, 559, 575, // Legacy alias IDs
];

pub const TIER5_HIGH_VALUE_LABEL_IDS: &[i64] = &[
    8, 9, 212, 411, 509, 577, 703, 835, // Shrine of Depths
    806, // Kuuhenki Shrine
];

pub const TIER4_CHEST_LABEL_IDS: &[i64] = &[44, 45, 269, 236, 838, 879, 69, 75];

pub const TIER2_PUZZLE_LABEL_IDS: &[i64] = &[18, 148, 205, 64, 70, 71, 77, 547, 600];

pub const TIER6_KEYWORDS: &[&str] = &[
    "thần đồng",
    "oculus",
    "神瞳",
    "mã não",
    "crimson agate",
    "绯红玉髓",
    "lưu minh",
    "lumenspar",
    "流明晶石",
    "thương linh",
    "cá chép",
    "spirit carp",
    "苍灵鲤",
    "tịnh quang vũ",
    "净光翎",
    "giọt cánh",
    "khối ký ức",
    "phiếu quà",
    "анемокул",
    "геокул",
    "электрокул",
    "дендрокул",
    "гидрокул",
    "пирокул",
    "лунокул",
    "криокул",
    "багровый агат",
    "светоносный кристалл",
    "духовный карп",
];

pub const TIER5_KEYWORDS: &[&str] = &[
    "đền địa linh",
    "hòm địa linh",
    "shrine of depths",
    "地灵龛",
    "đền kuuhenki",
    "rương hiếm",
    "rương hoa lệ",
    "luxurious chest",
    "华丽宝箱",
    "华丽的宝箱",
    "усыпальница глубин",
    "роскошный сундук",
];

pub const TIER4_KEYWORDS: &[&str] = &[
    "rương siêu cấp",
    "rương quý",
    "precious chest",
    "珍贵宝箱",
    "珍贵的宝箱",
    "rương cao cấp",
    "rương tinh xảo",
    "exquisite chest",
    "精致宝箱",
    "精致的宝箱",
    "rương kỳ dị",
    "remarkable chest",
    "奇馈宝箱",
    "rương snezhnaya",
    "rương báu",
    "драгоценный сундук",
    "богатый сундук",
    "удивительный сундук",
];

pub const TIER3_KEYWORDS: &[&str] = &["rương thường", "common chest", "普通宝箱", "普通的宝箱", "обычный сундук"];

pub const TIER2_KEYWORDS: &[&str] = &[
    "tiên linh",
    "seelie",
    "仙灵",
    "雷灵",
    "幻写灵",
    "khiêu chiến",
    "time trial",
    "限时挑战",
    "câu đố",
    "puzzle",
    "cơ quan",
    "huyền thoại",
    "bia nguyên tố",
    "challenge",
    "фея",
    "испытание",
    "загадка",
    "маниту",
];

pub const TIER1_KEYWORDS: &[&str] = &[
    "ngọc thạch",
    "spincrystal",
    "旋曜玉帛",
    "ấn khóa",
    "ốc biển",
    "điểm ngắm cảnh",
    "viewpoint",
    "观景点",
    "đặc sản",
    "лучистый кристалл",
    "точка обзора",
];

pub fn tier_bonus_m(tier: i32) -> f64 {
    match tier {
        6 => 8.0,
        5 => 6.0,
        4 => 4.5,
        3 => 3.5,
        2 => 2.0,
        1 => 1.0,
        _ => 0.0,
    }
}

pub fn is_generic_pin_name(name: &str) -> bool {
    let low = name.trim().to_lowercase();
    if low.is_empty() {
        return true;
    }
    if GENERIC_PIN_NAMES.contains(&low.as_str()) {
        return true;
    }
    if let Some(rest) = low.strip_prefix("pin ") {
        let stripped: String = rest
            .chars()
            .filter(|c| !matches!(c, ',' | '.' | '-'))
            .collect();
        return !stripped.is_empty() && stripped.chars().all(|c| c.is_numeric());
    }
    false
}

pub fn norm_floor_id(floor_id: Option<&str>) -> Option<String> {
    floor_id.and_then(|raw| {
        let cleaned = raw.trim();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned.to_owned())
        }
    })
}

fn value_to_trimmed_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        _ => v.to_string(),
    }
}

fn opt_i64(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    match v {
        Value::Null | Value::Bool(_) => None,
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn opt_f64(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    match v {
        Value::Null | Value::Bool(_) => None,
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SpaceKey {
    pub map_id: i32,
    pub floor_tag: String,
}

impl SpaceKey {
    pub fn new(map_id: i32, floor_id: Option<&str>, is_underground: bool) -> Self {
        let floor_tag = match norm_floor_id(floor_id) {
            Some(fid) => {
                if is_underground {
                    format!("ug:{fid}")
                } else {
                    format!("sf:{fid}")
                }
            }
            None => {
                if is_underground {
                    "ug".to_owned()
                } else {
                    "surface".to_owned()
                }
            }
        };
        Self { map_id, floor_tag }
    }

    pub fn parse(&self) -> (i32, Option<&str>, bool) {
        if let Some(rest) = self.floor_tag.strip_prefix("ug:") {
            let trimmed = rest.trim();
            return (
                self.map_id,
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                },
                true,
            );
        }
        if self.floor_tag == "ug" {
            return (self.map_id, None, true);
        }
        if let Some(rest) = self.floor_tag.strip_prefix("sf:") {
            let trimmed = rest.trim();
            return (
                self.map_id,
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                },
                false,
            );
        }
        (self.map_id, None, false)
    }
}

pub fn is_floor_mismatch(
    target: &NavPin,
    player_floor_id: Option<&str>,
    player_is_underground: bool,
) -> bool {
    let t_floor = norm_floor_id(target.floor_id.as_deref());
    if target.is_underground != player_is_underground {
        // Layerless underground pin (underground badge with no floor_id) has no separate
        // in-game floor layer, so it counts as same floor for a surface player.
        if !player_is_underground && target.is_underground && t_floor.is_none() {
            return false;
        }
        return true;
    }
    let p_floor = norm_floor_id(player_floor_id);
    if let (Some(tf), Some(pf)) = (t_floor, p_floor)
        && tf != pf
    {
        return true;
    }
    false
}

pub fn is_same_floor_for_space(pin: &NavPin, space_key: &SpaceKey) -> bool {
    let (p_map, p_fid, p_ug) = space_key.parse();
    if pin.map_id != p_map {
        return false;
    }
    !is_floor_mismatch(pin, p_fid, p_ug)
}

/// Computes `(distance, bearing_cw_north_deg)` in HoYoLAB world CRS.
///
/// HoYoLAB world CRS:
/// - `lng` (`world_x`) increases East (Right)
/// - `lat` (`world_y`) increases South (Down); `-lat` is North (Up)
///
/// Bearing convention: `0° = North, 90° = East, 180° = South, 270° = West`.
pub fn compute_hoyolab_bearing(
    player_lat: f64,
    player_lng: f64,
    target_lat: f64,
    target_lng: f64,
) -> (f64, f64) {
    let dx = target_lng - player_lng;
    let dy = target_lat - player_lat;
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist <= 1e-9 {
        return (0.0, 0.0);
    }
    let mut bearing_deg = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
    if bearing_deg >= 360.0 || !bearing_deg.is_finite() {
        bearing_deg = 0.0;
    }
    (dist, bearing_deg)
}

/// Returns signed relative angle `delta_deg` in `[-180.0, 180.0]`:
/// `0°` = straight ahead, `+90°` = right (CW), `-90°` = left (CCW), `±180°` = behind.
pub fn normalize_angle_delta(bearing_deg: f64, view_heading_deg: f64) -> f64 {
    let diff = bearing_deg - view_heading_deg;
    let mut delta = (diff + 180.0).rem_euclid(360.0) - 180.0;
    if delta == -180.0 && diff.rem_euclid(360.0) == 180.0 {
        delta = 180.0;
    }
    delta
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavPin {
    pub id: String,
    pub map_id: i32,
    pub lat: f64,
    pub lng: f64,
    pub name: String,
    pub category_id: Option<i64>,
    pub floor_id: Option<String>,
    pub floor_name: Option<String>,
    pub icon_url: Option<String>,
    pub priority: i32,
    #[serde(default, deserialize_with = "crate::deserialize_null_default")]
    pub is_underground: bool,
    pub category: String,
    pub image_url: String,
    pub description: String,
    pub cave_entrance: Option<Value>,
    pub label_id: Option<i64>,
    pub parent_label_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_section_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_section_total: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_section_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_pin_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub video_url: String,
}

impl Default for NavPin {
    fn default() -> Self {
        Self {
            id: String::new(),
            map_id: 2,
            lat: 0.0,
            lng: 0.0,
            name: String::new(),
            category_id: None,
            floor_id: None,
            floor_name: None,
            icon_url: None,
            priority: 0,
            is_underground: false,
            category: String::new(),
            image_url: String::new(),
            description: String::new(),
            cave_entrance: None,
            label_id: None,
            parent_label_id: None,
            stop_kind: None,
            route_section_index: None,
            route_section_total: None,
            route_section_name: None,
            guide_pin_id: None,
            video_url: String::new(),
        }
    }
}

impl NavPin {
    pub fn new(id: impl Into<String>, name: impl Into<String>, lat: f64, lng: f64) -> Self {
        let mut pin = Self {
            id: id.into(),
            name: name.into(),
            lat,
            lng,
            ..Default::default()
        };
        pin.normalize();
        pin
    }

    pub fn normalize(&mut self) {
        self.image_url = self.image_url.trim().to_owned();
        self.description = self.description.trim().to_owned();
        self.floor_id = norm_floor_id(self.floor_id.as_deref());
        self.guide_pin_id = crate::route_doc::sanitize_guide_pin_id(self.guide_pin_id.as_deref());
        self.video_url = self.video_url.trim().chars().take(512).collect();
    }

    pub fn space_key(&self) -> SpaceKey {
        SpaceKey::new(self.map_id, self.floor_id.as_deref(), self.is_underground)
    }

    pub fn has_spot_content(&self) -> bool {
        !self.image_url.is_empty() || !self.description.is_empty()
    }

    pub fn floor_name_str(&self) -> &str {
        self.floor_name.as_deref().unwrap_or("")
    }

    /// Human label for HUD: explicit non-generic pin name, else HoYoLAB category name.
    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() && !is_generic_pin_name(name) {
            return name.to_owned();
        }
        let cat = self.category.trim();
        if !cat.is_empty() && !cat.chars().all(|c| c.is_numeric()) {
            return cat.to_owned();
        }
        name.to_owned()
    }

    pub fn from_value(data: &Value) -> Option<Self> {
        let obj = data.as_object()?;
        let lat = opt_f64(obj.get("lat").or_else(|| obj.get("y_pos"))).unwrap_or(0.0);
        let lng = opt_f64(obj.get("lng").or_else(|| obj.get("x_pos"))).unwrap_or(0.0);
        let id = obj
            .get("id")
            .map(value_to_trimmed_string)
            .unwrap_or_default();
        let name = obj
            .get("name")
            .map(value_to_trimmed_string)
            .unwrap_or_default();
        let map_id = opt_i64(obj.get("map_id")).unwrap_or(2) as i32;
        let floor_id_raw = obj.get("floor_id").map(value_to_trimmed_string);
        let floor_id = norm_floor_id(floor_id_raw.as_deref());
        let floor_name = obj
            .get("floor_name")
            .map(value_to_trimmed_string)
            .filter(|s| !s.is_empty());
        let is_underground = obj
            .get("is_underground")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let category = obj
            .get("category")
            .map(value_to_trimmed_string)
            .unwrap_or_default();
        let image_url = obj
            .get("image_url")
            .map(value_to_trimmed_string)
            .unwrap_or_default();
        let description = obj
            .get("description")
            .map(value_to_trimmed_string)
            .unwrap_or_default();
        let cave_entrance = obj
            .get("cave_entrance")
            .and_then(|v| v.as_object().cloned().map(Value::Object));
        let label_id = opt_i64(obj.get("label_id").or_else(|| obj.get("labelId")));
        let parent_label_id = opt_i64(
            obj.get("parent_label_id")
                .or_else(|| obj.get("parentLabelId")),
        );
        let category_id = opt_i64(obj.get("category_id"));
        let icon_url = obj
            .get("icon_url")
            .and_then(|v| v.as_str().map(str::to_owned));
        let priority = opt_i64(obj.get("priority")).unwrap_or(0) as i32;
        let stop_kind = obj
            .get("stop_kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let route_section_index = opt_i64(obj.get("route_section_index")).and_then(|v| usize::try_from(v).ok());
        let route_section_total = opt_i64(obj.get("route_section_total")).and_then(|v| usize::try_from(v).ok());
        let route_section_name = obj
            .get("route_section_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let guide_pin_id = crate::route_doc::sanitize_guide_pin_id(
            obj.get("guide_pin_id").and_then(Value::as_str),
        );
        let video_url = obj
            .get("video_url")
            .or_else(|| obj.get("videoPath"))
            .or_else(|| obj.get("video"))
            .map(value_to_trimmed_string)
            .unwrap_or_default();

        let mut pin = Self {
            id,
            map_id,
            lat,
            lng,
            name,
            category_id,
            floor_id,
            floor_name,
            icon_url,
            priority,
            is_underground,
            category,
            image_url,
            description,
            cave_entrance,
            label_id,
            parent_label_id,
            stop_kind,
            route_section_index,
            route_section_total,
            route_section_name,
            guide_pin_id,
            video_url,
        };
        pin.normalize();
        Some(pin)
    }

    /// Wire-compatible 14-key JSON object matching `NavPin.to_dict()` in Python.
    pub fn to_wire_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".to_owned(), json!(self.id));
        map.insert("name".to_owned(), json!(self.name));
        map.insert("lat".to_owned(), json!(self.lat));
        map.insert("lng".to_owned(), json!(self.lng));
        map.insert("map_id".to_owned(), json!(self.map_id));
        map.insert("floor_id".to_owned(), json!(self.floor_id));
        map.insert("floor_name".to_owned(), json!(self.floor_name_str()));
        map.insert("is_underground".to_owned(), json!(self.is_underground));
        map.insert("category".to_owned(), json!(self.category));
        map.insert("image_url".to_owned(), json!(self.image_url));
        map.insert("description".to_owned(), json!(self.description));
        let cave = match &self.cave_entrance {
            Some(Value::Object(obj)) => Value::Object(obj.clone()),
            _ => Value::Null,
        };
        map.insert("cave_entrance".to_owned(), cave);
        map.insert("label_id".to_owned(), json!(self.label_id));
        map.insert("parent_label_id".to_owned(), json!(self.parent_label_id));
        Value::Object(map)
    }
}

fn split_numbered_suffix(s: &str) -> (&str, Option<&str>) {
    let trimmed = s.trim();
    if let Some(pos) = trimmed.rfind(" #") {
        let digits = &trimmed[pos + 2..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return (&trimmed[..pos], Some(&trimmed[pos..]));
        }
    }
    (trimmed, None)
}

/// True for the placeholder names route waypoints get when their author named none.
pub fn is_generic_waypoint_name(name: &str) -> bool {
    matches!(
        name.trim().to_lowercase().as_str(),
        "" | "điểm dẫn hướng"
            | "path waypoint"
            | "waypoint"
            | "経路ポイント"
            | "путевая точка"
            | "маршрутная точка"
            | "路径点"
    )
}

/// Normalizes upstream HoYoLAB `v1/map/label/tree` bare region names for Shrine of Depths
/// labels `8` and `9` in `en-us` and `ru-ru`.
pub fn normalize_hoyolab_label_name(label_id: i32, raw_name: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw_name.trim();
    match label_id {
        8 => {
            if trimmed.eq_ignore_ascii_case("mondstadt") {
                return std::borrow::Cow::Borrowed("Mondstadt Shrine of Depths");
            }
            if trimmed.to_lowercase() == "мондштадт" {
                return std::borrow::Cow::Borrowed("Усыпальница глубин Мондштадта");
            }
        }
        9 => {
            if trimmed.eq_ignore_ascii_case("liyue") {
                return std::borrow::Cow::Borrowed("Liyue Shrine of Depths");
            }
            if trimmed.to_lowercase() == "ли юэ" {
                return std::borrow::Cow::Borrowed("Усыпальница глубин Ли Юэ");
            }
        }
        _ => {}
    }
    std::borrow::Cow::Borrowed(trimmed)
}

/// Returns the effective localized category label for a pin:
/// - AppSample `o8` (`appsample:*` with `label_id == Some(8)`) covers all regions, so use the
///   region-agnostic Shrine of Depths label rather than HoYoLAB's Mondstadt-only label.
/// - Otherwise normalize upstream HoYoLAB bare region names for labels `8`/`9`.
/// - When `localized_label` is missing (offline / before prefetch), repair bare region names
///   or generic/empty names on HoYoLAB Shrine labels `8`/`9`.
pub fn effective_localized_label_for_pin<'a>(
    pin: &NavPin,
    localized_label: Option<&'a str>,
    lang: &str,
) -> Option<std::borrow::Cow<'a, str>> {
    let short = crate::i18n::normalize_lang_code(Some(lang)).unwrap_or("en");
    if pin.id.starts_with("appsample:") && pin.label_id == Some(8) {
        return Some(std::borrow::Cow::Borrowed(match short {
            "vi" => "Đền Địa Linh",
            "ja" => "地霊壇",
            "ru" => "Усыпальница глубин",
            "zh-hans" => "地灵龛",
            _ => "Shrine of Depths",
        }));
    }
    if let Some(loc) = localized_label.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(lid) = pin.label_id.and_then(|v| i32::try_from(v).ok()) {
            return Some(normalize_hoyolab_label_name(lid, loc));
        }
        return Some(std::borrow::Cow::Borrowed(loc));
    }
    let lid = pin.label_id.and_then(|v| i32::try_from(v).ok())?;
    if lid == 8 || lid == 9 {
        let trimmed_name = pin.name.trim();
        let base_raw = split_numbered_suffix(trimmed_name).0.trim();
        if base_raw.is_empty()
            || is_generic_pin_name(trimmed_name)
            || normalize_hoyolab_label_name(lid, base_raw).as_ref() != base_raw
        {
            return Some(std::borrow::Cow::Borrowed(match (lid, short) {
                (8, "vi") => "Hòm Địa Linh Mondstadt",
                (8, "ja") => "モンドの地霊壇",
                (8, "ru") => "Усыпальница глубин Мондштадта",
                (8, "zh-hans") => "蒙德地灵龛",
                (8, _) => "Mondstadt Shrine of Depths",
                (9, "vi") => "Hòm Địa Linh Liyue",
                (9, "ja") => "璃月の地霊壇",
                (9, "ru") => "Усыпальница глубин Ли Юэ",
                (9, "zh-hans") => "璃月地灵龛",
                (_, _) => "Liyue Shrine of Depths",
            }));
        }
    }
    None
}

/// Resolves the localized display name for a pin using `HoYoLABLabelCatalog` (`localized_label`)
/// whenever the pin uses a generic/category/official-HoYoLAB/route-landmark label, while
/// preserving bespoke custom user titles distinct from `category`.
pub fn resolve_localized_pin_name(
    pin: &NavPin,
    localized_label: Option<&str>,
    lang: &str,
) -> String {
    let raw_name = pin.name.trim();
    let raw_name_l = raw_name.to_lowercase();
    let raw_cat_l = pin.category.trim().to_lowercase();
    let is_numeric_cat = !raw_cat_l.is_empty() && raw_cat_l.chars().all(|c| c.is_ascii_digit());
    let (base_raw, suffix_opt) = split_numbered_suffix(raw_name);
    let base_name_l = base_raw.trim().to_lowercase();
    let matches_category = !raw_cat_l.is_empty()
        && (raw_name_l == raw_cat_l || (suffix_opt.is_some() && base_name_l == raw_cat_l));
    let is_official_hoyolab_pin =
        pin.stop_kind.is_none() && !pin.id.is_empty() && pin.id.chars().all(|c| c.is_ascii_digit());
    let is_generic_teleport = pin.stop_kind.as_deref() == Some("teleport")
        && matches!(
            raw_name_l.as_str(),
            "" | "điểm dịch chuyển"
                | "dich chuyen"
                | "teleport"
                | "teleport waypoint"
                | "ワープポイント"
                | "точка телепортации"
                | "телепорт"
                | "传送锚点"
                | "传送点"
        );
    let is_generic_waypoint =
        pin.stop_kind.as_deref() == Some("waypoint") && is_generic_waypoint_name(raw_name);
    let should_localize = raw_name_l.is_empty()
        || is_generic_pin_name(raw_name)
        || raw_cat_l.is_empty()
        || is_numeric_cat
        || matches_category
        || is_generic_teleport
        || is_official_hoyolab_pin;
    let effective = effective_localized_label_for_pin(pin, localized_label, lang);

    if should_localize
        && let Some(loc) = effective.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        if let Some(suf) = suffix_opt
            && !loc.ends_with(suf)
        {
            return format!("{loc}{suf}");
        }
        return loc.to_owned();
    }

    let short = crate::i18n::normalize_lang_code(Some(lang)).unwrap_or("en");
    if is_generic_teleport {
        return match short {
            "vi" => "Điểm Dịch Chuyển",
            "ja" => "ワープポイント",
            "ru" => "Точка телепортации",
            "zh-hans" => "传送锚点",
            _ => "Teleport Waypoint",
        }
        .to_owned();
    }
    if is_generic_waypoint {
        return match short {
            "vi" => "Điểm dẫn hướng",
            "ja" => "経路ポイント",
            "ru" => "Путевая точка",
            "zh-hans" => "路径点",
            _ => "Path Waypoint",
        }
        .to_owned();
    }
    pin.display_name()
}

pub trait FloorResolver {
    fn infer_unique_underground_floor(
        &self,
        map_id: i32,
        lat: f64,
        lng: f64,
    ) -> Option<(String, String)>;

    fn resolve_floor_label(&self, map_id: i32, floor_id: &str) -> Option<String>;
}

/// Normalizes a raw extension/web-map pin payload into `NavPin` (`main.py::_normalize_raw_nav_pin`).
pub fn normalize_raw_nav_pin(
    raw: &Value,
    default_map_id: i32,
    floor_resolver: Option<&dyn FloorResolver>,
) -> Option<NavPin> {
    let obj = raw.as_object()?;
    let lat_val = opt_f64(obj.get("lat").or_else(|| obj.get("y_pos")))?;
    let lng_val = opt_f64(obj.get("lng").or_else(|| obj.get("x_pos")))?;
    if !lat_val.is_finite() || !lng_val.is_finite() {
        return None;
    }

    let raw_id = obj
        .get("id")
        .or_else(|| obj.get("point_id"))
        .map(value_to_trimmed_string)
        .unwrap_or_default();
    let pin_id = if raw_id.trim().is_empty() {
        format!("{lat_val:.2},{lng_val:.2}")
    } else {
        raw_id
    };

    let floor_id_raw = obj
        .get("floor_id")
        .or_else(|| obj.get("floorId"))
        .and_then(|v| {
            if v.is_null() {
                None
            } else {
                Some(value_to_trimmed_string(v))
            }
        });
    let mut floor_name = obj
        .get("floor_name")
        .or_else(|| obj.get("floorName"))
        .map(|v| {
            if v.is_null() {
                String::new()
            } else {
                value_to_trimmed_string(v).trim().to_owned()
            }
        })
        .unwrap_or_default();

    let is_ug = if let Some(v) = obj.get("is_underground").filter(|v| !v.is_null()) {
        match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
            Value::String(s) => !s.is_empty(),
            _ => true,
        }
    } else if let Some(v) = obj.get("isUnderground").filter(|v| !v.is_null()) {
        match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
            Value::String(s) => !s.is_empty(),
            _ => true,
        }
    } else {
        let fid_ug = floor_id_raw
            .as_deref()
            .is_some_and(|s| !matches!(s.trim(), "" | "0"));
        let fname_ug = !floor_name.is_empty()
            && !matches!(
                floor_name.to_ascii_uppercase().as_str(),
                "G" | "SURFACE" | "GROUND"
            );
        fid_ug || fname_ug
    };

    let map_id = opt_i64(obj.get("map_id").or_else(|| obj.get("mapId")))
        .map(|m| m as i32)
        .unwrap_or(default_map_id);

    let mut floor_id_str = floor_id_raw.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed == "0" {
            None
        } else {
            Some(trimmed.to_owned())
        }
    });

    if is_ug && let Some(resolver) = floor_resolver {
        if floor_id_str.is_none()
            && let Some((fid, lbl)) = resolver.infer_unique_underground_floor(map_id, lat_val, lng_val)
        {
            floor_id_str = Some(fid);
            if floor_name.is_empty() || floor_name.chars().all(|c| c.is_numeric()) {
                floor_name = lbl;
            }
        }
        if let Some(ref fid) = floor_id_str
            && (floor_name.is_empty() || floor_name.chars().all(|c| c.is_numeric()))
            && let Some(resolved_lbl) = resolver.resolve_floor_label(map_id, fid)
            && !resolved_lbl.is_empty()
        {
            floor_name = resolved_lbl;
        }
    }

    let name = obj
        .get("name")
        .filter(|v| !v.is_null())
        .map(value_to_trimmed_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Pin {pin_id}"));

    let category = obj
        .get("category")
        .or_else(|| obj.get("label_id"))
        .or_else(|| obj.get("labelId"))
        .filter(|v| !v.is_null())
        .map(value_to_trimmed_string)
        .unwrap_or_default();

    let image_url = obj
        .get("image_url")
        .or_else(|| obj.get("imageUrl"))
        .filter(|v| !v.is_null())
        .map(value_to_trimmed_string)
        .unwrap_or_default();

    let description = obj
        .get("description")
        .or_else(|| obj.get("content"))
        .filter(|v| !v.is_null())
        .map(value_to_trimmed_string)
        .unwrap_or_default();

    let cave_entrance = obj
        .get("cave_entrance")
        .or_else(|| obj.get("caveEntrance"))
        .and_then(|v| v.as_object().cloned().map(Value::Object));

    let label_id = opt_i64(obj.get("label_id").or_else(|| obj.get("labelId")));
    let parent_label_id = opt_i64(
        obj.get("parent_label_id")
            .or_else(|| obj.get("parentLabelId")),
    );

    let mut pin = NavPin {
        id: pin_id,
        map_id,
        lat: lat_val,
        lng: lng_val,
        name,
        category_id: opt_i64(obj.get("category_id")),
        floor_id: floor_id_str,
        floor_name: if floor_name.is_empty() {
            None
        } else {
            Some(floor_name)
        },
        icon_url: obj
            .get("icon_url")
            .and_then(|v| v.as_str().map(str::to_owned)),
        priority: opt_i64(obj.get("priority")).unwrap_or(0) as i32,
        is_underground: is_ug,
        category,
        image_url,
        description,
        cave_entrance,
        label_id,
        parent_label_id,
        ..Default::default()
    };
    pin.normalize();
    Some(pin)
}

pub fn pin_priority_tier(pin: &NavPin) -> i32 {
    let lid = pin.label_id;
    if lid.is_some_and(|id| TIER6_OCULUS_LABEL_IDS.contains(&id)) {
        return 6;
    }
    let parent_lid = pin.parent_label_id;

    thread_local! {
        static TIER_TEXT_SCRATCH: RefCell<String> = const { RefCell::new(String::new()) };
    }
    TIER_TEXT_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        if pin.category.is_ascii() && pin.name.is_ascii() {
            buf.reserve(pin.category.len() + 1 + pin.name.len());
            for b in pin.category.bytes() {
                buf.push(b.to_ascii_lowercase() as char);
            }
            buf.push(' ');
            for b in pin.name.bytes() {
                buf.push(b.to_ascii_lowercase() as char);
            }
        } else {
            buf.extend(pin.category.chars().flat_map(char::to_lowercase));
            buf.push(' ');
            buf.extend(pin.name.chars().flat_map(char::to_lowercase));
        }
        let text = buf.as_str();

        if TIER6_KEYWORDS.iter().any(|kw| text.contains(kw)) {
            return 6;
        }
        if lid.is_some_and(|id| TIER5_HIGH_VALUE_LABEL_IDS.contains(&id))
            || (lid == Some(46) && matches!(parent_lid, None | Some(13)))
            || TIER5_KEYWORDS.iter().any(|kw| text.contains(kw))
        {
            return 5;
        }
        if lid.is_some_and(|id| TIER4_CHEST_LABEL_IDS.contains(&id))
            || TIER4_KEYWORDS.iter().any(|kw| text.contains(kw))
        {
            return 4;
        }
        if parent_lid == Some(13)
            || (lid == Some(17)
                && parent_lid.is_none()
                && !TIER2_KEYWORDS.iter().any(|kw| text.contains(kw)))
            || TIER3_KEYWORDS.iter().any(|kw| text.contains(kw))
            || ((text.contains("rương") || text.contains("chest") || text.contains("宝箱"))
                && !text.contains("rương giải đố"))
        {
            return 3;
        }
        if parent_lid == Some(186)
            || lid.is_some_and(|id| TIER2_PUZZLE_LABEL_IDS.contains(&id))
            || TIER2_KEYWORDS.iter().any(|kw| text.contains(kw))
        {
            return 2;
        }
        if matches!(parent_lid, Some(4 | 10 | 51))
            || TIER1_KEYWORDS.iter().any(|kw| text.contains(kw))
        {
            return 1;
        }
        0
    })
}

pub fn camera_alignment_score(bearing_deg: f64, view_heading_deg: Option<f64>) -> f64 {
    let Some(heading) = view_heading_deg else {
        return 0.0;
    };
    if !heading.is_finite() || !bearing_deg.is_finite() {
        return 0.0;
    }
    let abs_delta = normalize_angle_delta(bearing_deg, heading).abs();
    if abs_delta <= HEADING_ALIGN_FULL_DEG {
        return 1.0;
    }
    if abs_delta >= HEADING_ALIGN_ZERO_DEG {
        return 0.0;
    }
    let frac = (abs_delta - HEADING_ALIGN_FULL_DEG)
        / (HEADING_ALIGN_ZERO_DEG - HEADING_ALIGN_FULL_DEG);
    0.5 * (1.0 + (PI * frac).cos())
}

pub fn pin_effective_distance(
    pin: &NavPin,
    dist_m: f64,
    bearing_deg: Option<f64>,
    view_heading_deg: Option<f64>,
) -> f64 {
    let heading_bonus = match (bearing_deg, view_heading_deg) {
        (Some(b), Some(h)) => {
            let align = camera_alignment_score(b, Some(h));
            (HEADING_BONUS_MAX_M * align).min(dist_m * 0.22)
        }
        _ => 0.0,
    };
    let tier_bonus = tier_bonus_m(pin_priority_tier(pin)).min(dist_m * 0.25);
    dist_m - heading_bonus - tier_bonus
}

#[derive(Debug, Clone, PartialEq)]
pub struct PinRankKey {
    pub eff_dist: f64,
    pub raw_dist: f64,
    pub neg_tier: i32,
    pub id: String,
}

impl Eq for PinRankKey {}

impl Ord for PinRankKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.eff_dist
            .total_cmp(&other.eff_dist)
            .then_with(|| self.raw_dist.total_cmp(&other.raw_dist))
            .then_with(|| self.neg_tier.cmp(&other.neg_tier))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for PinRankKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, PartialEq)]
struct PinRankRef<'a> {
    eff_dist: f64,
    raw_dist: f64,
    neg_tier: i32,
    id: &'a str,
}

impl Eq for PinRankRef<'_> {}

impl Ord for PinRankRef<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.eff_dist
            .total_cmp(&other.eff_dist)
            .then_with(|| self.raw_dist.total_cmp(&other.raw_dist))
            .then_with(|| self.neg_tier.cmp(&other.neg_tier))
            .then_with(|| self.id.cmp(other.id))
    }
}

impl PartialOrd for PinRankRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn pin_rank_key_ref(
    pin: &NavPin,
    player_lat: f64,
    player_lng: f64,
    view_heading_deg: Option<f64>,
) -> PinRankRef<'_> {
    let (dist, bearing) = compute_hoyolab_bearing(player_lat, player_lng, pin.lat, pin.lng);
    PinRankRef {
        eff_dist: pin_effective_distance(pin, dist, Some(bearing), view_heading_deg),
        raw_dist: dist,
        neg_tier: -pin_priority_tier(pin),
        id: pin.id.as_str(),
    }
}

fn is_excluded_in(
    collected: &HashSet<String>,
    skipped: &HashSet<String>,
    blacklisted: &HashSet<String>,
    id: &str,
) -> bool {
    collected.contains(id) || skipped.contains(id) || blacklisted.contains(id)
}

fn eligible_for_space_in<'a>(
    pin_order: &[String],
    pins_by_id: &'a HashMap<String, NavPin>,
    collected: &HashSet<String>,
    skipped: &HashSet<String>,
    blacklisted: &HashSet<String>,
    space_key: &SpaceKey,
    focus_keys: &HashSet<String>,
) -> Vec<&'a NavPin> {
    let mut same_space = Vec::new();
    for pid in pin_order {
        if is_excluded_in(collected, skipped, blacklisted, pid) {
            continue;
        }
        if let Some(pin) = pins_by_id.get(pid)
            && is_same_floor_for_space(pin, space_key)
            && pin_matches_focus_keys(pin.label_id, &pin.category, focus_keys)
        {
            same_space.push(pin);
        }
    }
    if !same_space.is_empty() {
        return same_space;
    }
    let mut same_map = Vec::new();
    for pid in pin_order {
        if is_excluded_in(collected, skipped, blacklisted, pid) {
            continue;
        }
        if let Some(pin) = pins_by_id.get(pid)
            && pin.map_id == space_key.map_id
            && pin_matches_focus_keys(pin.label_id, &pin.category, focus_keys)
        {
            same_map.push(pin);
        }
    }
    same_map
}

/// A fixed Alt+E cycling order and where it was made (see `cycle_candidates`).
#[derive(Debug, Clone)]
struct CycleOrder {
    space: SpaceKey,
    ids: Vec<String>,
    anchor_pos: Option<(f64, f64)>,
    anchor_heading: Option<f64>,
    /// The target the last press picked; any other target means a new run of presses.
    last_pick: Option<String>,
}

/// The player walked far enough from where the run of presses began to start a new run.
fn cycle_moved(anchor_pos: Option<(f64, f64)>, pos: Option<(f64, f64)>) -> bool {
    match (anchor_pos, pos) {
        (Some((alat, alng)), Some((lat, lng))) => (lat - alat).hypot(lng - alng) > CYCLE_REANCHOR_M,
        (None, Some(_)) => true,
        _ => false,
    }
}

/// The camera turned far enough since the order was sorted to re-sort the unvisited pins. A
/// heading that is lost (map or menu open) keeps the order.
fn cycle_turned(anchor_heading: Option<f64>, heading: Option<f64>) -> bool {
    match (anchor_heading, heading) {
        (Some(was), Some(now)) => normalize_angle_delta(now, was).abs() > CYCLE_REANCHOR_DEG,
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Builds the Alt+E order: `current_id` first, then same-floor pins within
/// [`CYCLE_AHEAD_HALF_DEG`] of `heading` (near to far), then the other same-floor pins (near to
/// far), then `other_floor` (near to far). Without a position it keeps the pin list order.
fn build_cycle_order(
    floor_pins: &[&NavPin],
    other_floor: &[&NavPin],
    current_id: Option<&str>,
    pos: Option<(f64, f64)>,
    heading: Option<f64>,
) -> Vec<String> {
    let is_current = |pin: &NavPin| current_id == Some(pin.id.as_str());
    let mut ids = Vec::with_capacity(floor_pins.len() + other_floor.len());
    if floor_pins
        .iter()
        .copied()
        .chain(other_floor.iter().copied())
        .any(is_current)
    {
        ids.extend(current_id.map(str::to_owned));
    }
    let Some((plat, plng)) = pos else {
        ids.extend(
            floor_pins
                .iter()
                .copied()
                .chain(other_floor.iter().copied())
                .filter(|p| !is_current(p))
                .map(|p| p.id.clone()),
        );
        return ids;
    };

    let mut ahead: Vec<(f64, &NavPin)> = Vec::new();
    let mut around: Vec<(f64, &NavPin)> = Vec::new();
    for &pin in floor_pins.iter().filter(|p| !is_current(p)) {
        let (dist, bearing) = compute_hoyolab_bearing(plat, plng, pin.lat, pin.lng);
        let in_view = heading.is_some_and(|h| {
            dist > 0.0 && normalize_angle_delta(bearing, h).abs() <= CYCLE_AHEAD_HALF_DEG
        });
        if in_view {
            ahead.push((dist, pin));
        } else {
            around.push((dist, pin));
        }
    }
    let mut elsewhere: Vec<(f64, &NavPin)> = other_floor
        .iter()
        .copied()
        .filter(|p| !is_current(p))
        .map(|p| (compute_hoyolab_bearing(plat, plng, p.lat, p.lng).0, p))
        .collect();
    for group in [&mut ahead, &mut around, &mut elsewhere] {
        group.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
        ids.extend(group.iter().map(|(_, p)| p.id.clone()));
    }
    ids
}

pub fn pin_rank_key(
    pin: &NavPin,
    player_lat: f64,
    player_lng: f64,
    view_heading_deg: Option<f64>,
) -> PinRankKey {
    let (dist, bearing) = compute_hoyolab_bearing(player_lat, player_lng, pin.lat, pin.lng);
    PinRankKey {
        eff_dist: pin_effective_distance(pin, dist, Some(bearing), view_heading_deg),
        raw_dist: dist,
        neg_tier: -pin_priority_tier(pin),
        id: pin.id.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavState {
    Tracking,
    Arrived,
    FloorMismatch,
    Lost,
    #[default]
    Idle,
}

impl NavState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tracking => "tracking",
            Self::Arrived => "arrived",
            Self::FloorMismatch => "floor_mismatch",
            Self::Lost => "lost",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavRouteMode {
    Direct,
    CaveEntrance,
    Waypoint,
    #[default]
    None,
}

impl NavRouteMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::CaveEntrance => "cave_entrance",
            Self::Waypoint => "waypoint",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavGuidance {
    pub target: Option<NavPin>,
    pub distance_m: f64,
    pub relative_bearing_deg: f64,
    pub floor_mismatch: bool,
    pub is_route_mode: bool,
    pub remaining_count: usize,
    pub state: NavState,
    pub target_distance_m: Option<f64>,
    pub bearing_deg: Option<f64>,
    pub delta_deg: Option<f64>,
    pub player_floor_id: Option<String>,
    pub player_is_underground: bool,
    pub target_floor_id: Option<String>,
    pub target_floor_name: String,
    pub target_is_underground: bool,
    pub route_mode: NavRouteMode,
    pub route_target_name: String,
    pub route_target_lat: Option<f64>,
    pub route_target_lng: Option<f64>,
    pub show_spot_card: bool,
    pub is_locked_on: bool,
    pub is_behind: bool,
    pub route_step: Option<usize>,
    pub route_total: Option<usize>,
    pub player_floor_name: String,
    #[serde(default)]
    pub route_target_map_id: Option<i32>,
    #[serde(default)]
    pub route_section_label: String,
    #[serde(default)]
    pub route_stop_kind: String,
    #[serde(default)]
    pub is_single_pin_locked: bool,
    #[serde(default)]
    pub route_section_done: usize,
    #[serde(default)]
    pub route_section_total: usize,
    #[serde(default)]
    pub route_section_count: usize,
    #[serde(default)]
    pub focus_active: bool,
    #[serde(default)]
    pub is_detour_target: bool,
}

impl Default for NavGuidance {
    fn default() -> Self {
        Self {
            target: None,
            distance_m: 0.0,
            relative_bearing_deg: 0.0,
            floor_mismatch: false,
            is_route_mode: false,
            remaining_count: 0,
            state: NavState::Idle,
            target_distance_m: None,
            bearing_deg: None,
            delta_deg: None,
            player_floor_id: None,
            player_is_underground: false,
            target_floor_id: None,
            target_floor_name: String::new(),
            target_is_underground: false,
            route_mode: NavRouteMode::None,
            route_target_name: String::new(),
            route_target_lat: None,
            route_target_lng: None,
            show_spot_card: false,
            is_locked_on: false,
            is_behind: false,
            route_step: None,
            route_total: None,
            player_floor_name: String::new(),
            route_target_map_id: None,
            route_section_label: String::new(),
            route_stop_kind: String::new(),
            is_single_pin_locked: false,
            route_section_done: 0,
            route_section_total: 0,
            route_section_count: 0,
            focus_active: false,
            is_detour_target: false,
        }
    }
}

impl NavGuidance {
    pub fn distance_opt_m(&self) -> Option<f64> {
        self.target_distance_m.map(|_| self.distance_m)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavAction {
    Next,
    Prev,
    Skip,
    Undo,
    Refresh,
    ClearRoute,
    Blacklist,
    Mark,
    Guide,
    Layout,
}

impl NavAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Prev => "prev",
            Self::Skip => "skip",
            Self::Undo => "undo",
            Self::Refresh => "refresh",
            Self::ClearRoute => "clear_route",
            Self::Blacklist => "blacklist",
            Self::Mark => "mark",
            Self::Guide => "guide",
            Self::Layout => "layout",
        }
    }

    pub fn parse_server_action(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "next" => Some(Self::Next),
            "prev" => Some(Self::Prev),
            "skip" => Some(Self::Skip),
            "undo" => Some(Self::Undo),
            "refresh" => Some(Self::Refresh),
            "clear_route" => Some(Self::ClearRoute),
            "blacklist" => Some(Self::Blacklist),
            "mark" => Some(Self::Mark),
            "guide" => Some(Self::Guide),
            "layout" => Some(Self::Layout),
            _ => None,
        }
    }

    pub fn parse_command_alias(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "next" | "next_target" => Some(Self::Next),
            "prev" | "previous" | "prev_target" => Some(Self::Prev),
            "skip" | "skip_current" => Some(Self::Skip),
            "blacklist" | "blacklist_current" => Some(Self::Blacklist),
            "mark" | "collect" | "collected" | "mark_collected" => Some(Self::Mark),
            "undo" => Some(Self::Undo),
            "refresh" | "refresh_nearest" => Some(Self::Refresh),
            "clear_route" | "clear_route_queue" => Some(Self::ClearRoute),
            "guide" => Some(Self::Guide),
            "layout" => Some(Self::Layout),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NavigationSummary {
    pub total: usize,
    pub collected: usize,
    pub remaining: usize,
    pub session_skipped: usize,
    pub blacklisted: usize,
    pub route_active: bool,
    pub route_step: Option<usize>,
    pub route_total: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearbyPinSnapshot {
    pub id: String,
    pub name: String,
    pub category: String,
    pub priority_tier: i32,
    pub distance_m: f64,
    pub floor_id: Option<String>,
    pub underground: bool,
    pub status: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryAction {
    Collected,
    Skip,
    Blacklist,
    PassedWaypoint,
}

impl HistoryAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Collected => "collected",
            Self::Skip => "skip",
            Self::Blacklist => "blacklist",
            Self::PassedWaypoint => "passed_waypoint",
        }
    }
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    action: HistoryAction,
    pin_id: String,
    space_key: SpaceKey,
    prev_override_id: Option<String>,
    prev_route_index: Option<usize>,
    prev_section_index: Option<usize>,
}

type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct RouteAdvanceEvent {
    pub section_index: usize,
    pub passed_stop_id: Option<String>,
    pub passed_kind: Option<RouteStopKind>,
    pub snapped_from_section: Option<usize>,
    pub next_target_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SectionCompletedEvent {
    pub finished_section_index: usize,
    pub finished_section_name: String,
    pub next_section_index: Option<usize>,
    pub next_section_name: Option<String>,
    pub route_completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteSectionStepResult {
    NoRoute,
    SingleSection {
        section_index: usize,
        section_name: String,
    },
    Switched {
        section_index: usize,
        section_total: usize,
        section_name: String,
        done: usize,
        total: usize,
        lock_cleared: bool,
    },
}

/// How the player has moved relative to the route's current stop since it became the target.
#[derive(Debug, Clone, Copy)]
struct RouteApproach {
    section_idx: usize,
    route_index: usize,
    start_pos: (f64, f64),
    start_dist: f64,
    min_dist: f64,
    last_pos: (f64, f64),
}

impl RouteApproach {
    fn walked_up_to(&self, pin: &NavPin, now_dist: f64) -> bool {
        let start_dist = (pin.lat - self.start_pos.0).hypot(pin.lng - self.start_pos.1);
        now_dist <= ROUTE_ON_STOP_M || start_dist - now_dist >= ROUTE_APPROACH_M
    }
}

type ExcludedIdsCache = ((u64, usize, usize, usize), Arc<HashSet<String>>);

pub struct NavigationController {
    pub space_debounce_frames: usize,
    pending_space: Option<SpaceKey>,
    pending_space_frames: usize,
    pub arrived_distance_m: f64,
    pub spot_card_distance_m: f64,

    pins_by_id: HashMap<String, NavPin>,
    pin_order: Vec<String>,
    web_pins_by_id: HashMap<String, NavPin>,
    waypoints: Vec<Value>,

    pub collected_ids: HashSet<String>,
    pub skipped_ids: HashSet<String>,
    pub blacklisted_ids: HashSet<String>,
    passed_waypoint_ids: HashSet<(usize, String)>,

    selected_by_space: HashMap<SpaceKey, String>,
    orders: HashMap<SpaceKey, Vec<String>>,
    cycle_order: Option<CycleOrder>,
    last_pos_by_space: HashMap<SpaceKey, (f64, f64)>,
    last_heading_by_space: HashMap<SpaceKey, f64>,
    active_space: Option<SpaceKey>,
    pinned_override_id: Option<String>,
    user_locked_id: Option<String>,
    target_lock_pin: Option<NavPin>,
    last_player_floor: Option<(i32, Option<String>)>,

    clock: ClockFn,
    closer_candidate: Option<String>,
    closer_since: f64,

    route_queue: Option<Vec<String>>,
    route_index: usize,
    active_route: Option<RouteDocument>,
    active_section_idx: usize,
    last_route_player_pos: Option<(i32, f64, f64)>,
    manual_section_anchor: Option<(i32, f64, f64)>,
    manual_section_pending_anchor: bool,
    auto_pass_farm_collectibles: bool,
    auto_detour_nearby: bool,
    auto_detour_pin_id: Option<String>,
    auto_detour_dismissed: HashSet<String>,
    detour_cycle_order: Option<(SpaceKey, Vec<String>)>,
    route_approach: Option<RouteApproach>,
    /// Uncollected stop of the active section the player stands at out of order; guidance shows
    /// it until it is collected or left, then returns to the stop at `route_index`.
    route_near_stop_id: Option<String>,

    history: Vec<HistoryEntry>,
    selection_ready: bool,
    last_guidance: Option<NavGuidance>,

    history_pins: HashMap<String, NavPin>,
    protected_until: BTreeMap<String, f64>,
    collected_at: HashMap<String, f64>,
    web_confirmed_collected: HashSet<String>,
    local_only_collected_ids: HashSet<String>,
    section_completed_at_ms: BTreeMap<usize, u64>,
    prev_section_completed_at_ms: HashMap<usize, Option<u64>>,
    completed_sections_this_run: HashSet<usize>,
    focus_keys: HashSet<String>,
    focus_keys_arc: Option<Arc<HashSet<String>>>,
    focus_generation: u64,
    pins_generation: u64,
    excluded_generation: u64,
    state_generation: u64,
    excluded_cache: Option<ExcludedIdsCache>,
    resolved_cache_key: HashMap<SpaceKey, (u64, u64, u64, usize, usize, usize)>,
}

/// Serializable snapshot of `NavigationController` state captured at session recording start
/// so offline replay can restore carried-over pins, locks, route state, and exclusions before frame 1.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InitialNavControllerState {
    pub pins: Vec<NavPin>,
    pub active_space: Option<SpaceKey>,
    pub selected_by_space: Vec<(SpaceKey, String)>,
    pub target_id: Option<String>,
    pub locked_target_pin: Option<NavPin>,
    pub user_locked_id: Option<String>,
    pub pinned_override_id: Option<String>,
    pub collected_ids: Vec<String>,
    pub skipped_ids: Vec<String>,
    pub blacklisted_ids: Vec<String>,
    pub passed_waypoint_ids: Vec<String>,
    pub active_route_doc: Option<RouteDocument>,
    pub active_section_idx: usize,
    pub route_queue: Option<Vec<String>>,
    pub route_index: usize,
    pub last_guidance: Option<NavGuidance>,
}

pub const MAX_NAV_PINS: usize = 15_000;
const MAX_NAV_HISTORY: usize = 2_000;
const MAX_COLLECTED_IDS: usize = 50_000;
const MAX_PROTECTED_PINS: usize = 2_000;

impl Default for NavigationController {
    fn default() -> Self {
        Self::new()
    }
}

impl NavigationController {
    pub fn new() -> Self {
        let start = Instant::now();
        let clock: ClockFn = Arc::new(move || start.elapsed().as_secs_f64());
        Self {
            space_debounce_frames: 0,
            pending_space: None,
            pending_space_frames: 0,
            arrived_distance_m: ARRIVED_DISTANCE_M,
            spot_card_distance_m: SPOT_CARD_DISTANCE_M,
            pins_by_id: HashMap::new(),
            pin_order: Vec::new(),
            web_pins_by_id: HashMap::new(),
            waypoints: Vec::new(),
            collected_ids: HashSet::new(),
            skipped_ids: HashSet::new(),
            blacklisted_ids: HashSet::new(),
            passed_waypoint_ids: HashSet::new(),
            selected_by_space: HashMap::new(),
            orders: HashMap::new(),
            cycle_order: None,
            last_pos_by_space: HashMap::new(),
            last_heading_by_space: HashMap::new(),
            active_space: None,
            pinned_override_id: None,
            user_locked_id: None,
            target_lock_pin: None,
            last_player_floor: None,
            clock,
            closer_candidate: None,
            closer_since: 0.0,
            route_queue: None,
            route_index: 0,
            active_route: None,
            active_section_idx: 0,
            last_route_player_pos: None,
            manual_section_anchor: None,
            manual_section_pending_anchor: false,
            auto_pass_farm_collectibles: false,
            auto_detour_nearby: false,
            auto_detour_pin_id: None,
            auto_detour_dismissed: HashSet::new(),
            detour_cycle_order: None,
            route_approach: None,
            route_near_stop_id: None,
            history: Vec::new(),
            selection_ready: true,
            last_guidance: None,
            history_pins: HashMap::new(),
            protected_until: BTreeMap::new(),
            collected_at: HashMap::new(),
            web_confirmed_collected: HashSet::new(),
            local_only_collected_ids: HashSet::new(),
            section_completed_at_ms: BTreeMap::new(),
            prev_section_completed_at_ms: HashMap::new(),
            completed_sections_this_run: HashSet::new(),
            focus_keys: HashSet::new(),
            focus_keys_arc: None,
            focus_generation: 0,
            pins_generation: 0,
            excluded_generation: 0,
            state_generation: 0,
            excluded_cache: None,
            resolved_cache_key: HashMap::new(),
        }
    }

    pub fn with_clock(clock: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        let mut ctrl = Self::new();
        ctrl.set_clock(clock);
        ctrl
    }

    pub fn with_pins(pins: Vec<NavPin>) -> Self {
        let mut ctrl = Self::new();
        if !pins.is_empty() {
            ctrl.set_pins(pins, true, None);
        }
        ctrl
    }

    pub fn with_arrived_distance_m(mut self, arrived_distance_m: f64) -> Self {
        self.arrived_distance_m = if arrived_distance_m.is_finite() {
            arrived_distance_m.max(0.5)
        } else {
            ARRIVED_DISTANCE_M
        };
        self.spot_card_distance_m = self.spot_card_distance_m.max(self.arrived_distance_m);
        self
    }

    pub fn with_spot_card_distance_m(mut self, spot_card_distance_m: f64) -> Self {
        self.spot_card_distance_m = if spot_card_distance_m.is_finite() {
            spot_card_distance_m.max(self.arrived_distance_m)
        } else {
            SPOT_CARD_DISTANCE_M.max(self.arrived_distance_m)
        };
        self
    }

    pub fn with_space_debounce_frames(mut self, frames: usize) -> Self {
        self.space_debounce_frames = frames;
        self
    }

    pub fn with_collected_ids(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.collected_ids = ids.into_iter().take(MAX_COLLECTED_IDS).collect();
        self.bump_excluded();
        self
    }

    pub fn with_blacklisted_ids(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.blacklisted_ids = ids.into_iter().collect();
        self.bump_excluded();
        self
    }

    pub fn with_waypoints(mut self, waypoints: Vec<Value>) -> Self {
        self.waypoints = waypoints;
        self
    }

    pub fn set_clock(&mut self, clock: impl Fn() -> f64 + Send + Sync + 'static) {
        self.clock = Arc::new(clock);
    }

    /// Returns the current controller timestamp in seconds from its configured clock.
    pub fn now_s(&self) -> f64 {
        (self.clock)()
    }

    /// Captures a deterministic, serializable snapshot of carried-over navigation state.
    pub fn export_initial_state(&self) -> InitialNavControllerState {
        let mut selected_by_space: Vec<(SpaceKey, String)> = self
            .selected_by_space
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        selected_by_space.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let sorted_vec = |set: &HashSet<String>| -> Vec<String> {
            let mut v: Vec<String> = set.iter().cloned().collect();
            v.sort();
            v
        };

        let target_id = self
            .target_lock_pin
            .as_ref()
            .map(|p| p.id.clone())
            .or_else(|| {
                self.last_guidance
                    .as_ref()
                    .and_then(|g| g.target.as_ref().map(|t| t.id.clone()))
            })
            .or_else(|| {
                self.active_space
                    .as_ref()
                    .and_then(|sp| self.selected_by_space.get(sp).cloned())
            });

        let mut encoded_passed: Vec<String> = self
            .passed_waypoint_ids
            .iter()
            .map(|(sec, pid)| {
                if *sec == self.active_section_idx {
                    pid.clone()
                } else {
                    format!("__sec_{sec}:{pid}")
                }
            })
            .collect();
        encoded_passed.sort();

        InitialNavControllerState {
            pins: self.pins().into_iter().cloned().collect(),
            active_space: self.active_space.clone(),
            selected_by_space,
            target_id,
            locked_target_pin: self.target_lock_pin.clone(),
            user_locked_id: self.user_locked_id.clone(),
            pinned_override_id: self.pinned_override_id.clone(),
            collected_ids: sorted_vec(&self.collected_ids),
            skipped_ids: sorted_vec(&self.skipped_ids),
            blacklisted_ids: sorted_vec(&self.blacklisted_ids),
            passed_waypoint_ids: encoded_passed,
            active_route_doc: self.active_route.clone(),
            active_section_idx: self.active_section_idx,
            route_queue: self.route_queue.clone(),
            route_index: self.route_index,
            last_guidance: self.last_guidance.clone(),
        }
    }

    /// Restores a snapshot produced by [`Self::export_initial_state`] before replay frame 1.
    pub fn restore_initial_state(&mut self, st: InitialNavControllerState) {
        self.pins_by_id.clear();
        self.pin_order.clear();
        self.web_pins_by_id.clear();
        self.selected_by_space.clear();
        self.orders.clear();
        self.cycle_order = None;
        self.last_pos_by_space.clear();
        self.last_heading_by_space.clear();
        self.pending_space = None;
        self.pending_space_frames = 0;
        self.closer_candidate = None;
        self.closer_since = 0.0;
        self.history.clear();
        self.history_pins.clear();
        self.protected_until.clear();
        self.collected_at.clear();
        self.web_confirmed_collected.clear();
        self.local_only_collected_ids.clear();
        self.active_route = None;
        self.active_section_idx = 0;
        self.last_route_player_pos = None;
        self.manual_section_anchor = None;
        self.manual_section_pending_anchor = false;
        self.route_queue = None;
        self.route_index = 0;
        self.target_lock_pin = None;
        self.user_locked_id = None;
        self.pinned_override_id = None;
        self.active_space = None;
        self.last_guidance = None;

        self.collected_ids = st.collected_ids.into_iter().take(MAX_COLLECTED_IDS).collect();
        self.local_only_collected_ids = self.collected_ids.clone();
        self.skipped_ids = st.skipped_ids.into_iter().collect();
        self.blacklisted_ids = st.blacklisted_ids.into_iter().collect();
        self.passed_waypoint_ids = st
            .passed_waypoint_ids
            .into_iter()
            .map(|raw| {
                if let Some(rest) = raw.strip_prefix("__sec_")
                    && let Some((sec_str, pid)) = rest.split_once(':')
                    && let Ok(sec_num) = sec_str.parse::<usize>()
                {
                    (sec_num, pid.to_owned())
                } else {
                    (st.active_section_idx, raw)
                }
            })
            .collect();

        if let Some(doc) = st.active_route_doc {
            let sec_idx = if doc.sections.is_empty() {
                None
            } else {
                Some(st.active_section_idx.min(doc.sections.len().saturating_sub(1)))
            };
            let _ = self.load_route_document(doc, sec_idx, &[]);
        }

        if !st.pins.is_empty() {
            self.set_pins(st.pins, false, None);
        }

        if let Some(rq) = st.route_queue {
            let clamped = st.route_index.min(rq.len());
            self.route_queue = Some(rq);
            self.route_index = clamped;
        }

        if let Some(mut locked) = st.locked_target_pin {
            locked.normalize();
            if !self.pins_by_id.contains_key(&locked.id) {
                self.pin_order.push(locked.id.clone());
                self.pins_by_id.insert(locked.id.clone(), locked.clone());
            }
            self.target_lock_pin = Some(locked);
        }

        for (sp, pid) in st.selected_by_space {
            self.selected_by_space.insert(sp, pid);
        }
        self.active_space = st.active_space;
        if let (Some(sp), Some(tid)) = (&self.active_space, &st.target_id)
            && !self.selected_by_space.contains_key(sp)
            && self.pins_by_id.contains_key(tid)
        {
            self.selected_by_space.insert(sp.clone(), tid.clone());
        }
        self.user_locked_id = st.user_locked_id;
        self.pinned_override_id = st.pinned_override_id;
        self.last_guidance = st.last_guidance;
        self.selection_ready = true;
        self.bump_excluded();
        self.bump_pins();
    }

    pub fn pins(&self) -> Vec<&NavPin> {
        self.pin_order
            .iter()
            .filter_map(|pid| self.pins_by_id.get(pid))
            .collect()
    }

    pub fn last_guidance(&self) -> Option<&NavGuidance> {
        self.last_guidance.as_ref()
    }

    pub fn selection_ready(&self) -> bool {
        self.selection_ready
    }

    pub fn get_pin(&self, pin_id: &str) -> Option<&NavPin> {
        self.pins_by_id
            .get(pin_id)
            .or_else(|| self.history_pins.get(pin_id))
    }

    pub fn get_pin_mut(&mut self, pin_id: &str) -> Option<&mut NavPin> {
        self.pins_by_id.get_mut(pin_id)
    }

    pub fn peek_history(&self) -> Option<(&'static str, &str)> {
        self.history
            .last()
            .map(|entry| (entry.action.as_str(), entry.pin_id.as_str()))
    }

    pub fn protect_pin(&mut self, pin_id: &str, seconds: f64) {
        let now = (self.clock)();
        self.protected_until.retain(|_, &mut until| until > now);
        if self.protected_until.len() >= MAX_PROTECTED_PINS
            && !self.protected_until.contains_key(pin_id)
            && let Some(earliest_key) = self
                .protected_until
                .iter()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .map(|(k, _)| k.clone())
        {
            self.protected_until.remove(&earliest_key);
        }
        let dur = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
        self.protected_until.insert(pin_id.to_owned(), now + dur);
    }

    fn push_history_entry(&mut self, entry: HistoryEntry, pin: NavPin) {
        self.history_pins.insert(entry.pin_id.clone(), pin);
        self.history.push(entry);
        if self.history.len() > MAX_NAV_HISTORY {
            let excess = self.history.len() - MAX_NAV_HISTORY;
            self.history.drain(..excess);
            let live: HashSet<&str> = self.history.iter().map(|e| e.pin_id.as_str()).collect();
            self.history_pins.retain(|k, _| live.contains(k.as_str()));
        }
    }

    fn insert_collected_id_bounded(&mut self, pin_id: &str) -> bool {
        if !self.collected_ids.contains(pin_id) && self.collected_ids.len() >= MAX_COLLECTED_IDS {
            return false;
        }
        self.collected_ids.insert(pin_id.to_owned())
    }

    fn is_protected(&mut self, pin_id: &str) -> bool {
        let Some(&until) = self.protected_until.get(pin_id) else {
            return false;
        };
        if (self.clock)() >= until {
            self.protected_until.remove(pin_id);
            return false;
        }
        true
    }

    fn retained_ids(&mut self) -> Vec<String> {
        let mut keep: BTreeSet<String> = self.selected_by_space.values().cloned().collect();
        let prot_keys: Vec<String> = self.protected_until.keys().cloned().collect();
        for pid in prot_keys {
            if self.is_protected(&pid) {
                keep.insert(pid);
            }
        }
        if let Some(ref ov) = self.pinned_override_id {
            keep.insert(ov.clone());
        }
        if let Some(ref rq) = self.route_queue {
            for pid in rq {
                keep.insert(pid.clone());
            }
        }
        if let Some(ref det_id) = self.auto_detour_pin_id {
            keep.insert(det_id.clone());
        }
        if let Some(ref locked) = self.target_lock_pin {
            keep.insert(locked.id.clone());
        }
        keep.into_iter().collect()
    }

    pub fn collected_ids(&self) -> &HashSet<String> {
        &self.collected_ids
    }

    pub fn skipped_ids(&self) -> &HashSet<String> {
        &self.skipped_ids
    }

    pub fn blacklisted_ids(&self) -> &HashSet<String> {
        &self.blacklisted_ids
    }

    pub fn state_generation(&self) -> u64 {
        self.state_generation
    }

    fn bump_state(&mut self) {
        self.state_generation = self.state_generation.wrapping_add(1);
    }

    fn bump_excluded(&mut self) {
        self.excluded_generation = self.excluded_generation.wrapping_add(1);
        self.excluded_cache = None;
        self.bump_state();
    }

    fn bump_pins(&mut self) {
        self.pins_generation = self.pins_generation.wrapping_add(1);
        self.resolved_cache_key.clear();
        self.bump_state();
    }

    pub fn has_focus_filter(&self) -> bool {
        !self.focus_keys.is_empty()
    }

    pub fn focus_keys_arc(&mut self) -> Arc<HashSet<String>> {
        if let Some(ref arc) = self.focus_keys_arc {
            return Arc::clone(arc);
        }
        let arc = Arc::new(self.focus_keys.clone());
        self.focus_keys_arc = Some(Arc::clone(&arc));
        arc
    }

    /// Updates dynamic starred category focus keys for Free-Roam tracking.
    /// Returns `true` when the normalized key set changed.
    pub fn set_focus_keys<I>(&mut self, keys: I) -> bool
    where
        I: IntoIterator<Item = String>,
    {
        let mut next: HashSet<String> = HashSet::new();
        for raw in keys {
            if next.len() >= MAX_FOCUS_KEYS {
                break;
            }
            if let Some(norm) = normalize_focus_key(&raw) {
                next.insert(norm);
            }
        }
        if next == self.focus_keys {
            return false;
        }
        self.focus_keys = next;
        self.focus_keys_arc = None;
        self.focus_generation = self.focus_generation.wrapping_add(1);
        self.resolved_cache_key.clear();
        self.orders.clear();
        self.selected_by_space.clear();
        self.cycle_order = None;
        self.closer_candidate = None;
        self.auto_detour_pin_id = None;
        self.detour_cycle_order = None;
        if let Some(ref ov_id) = self.pinned_override_id
            && self.has_focus_filter()
            && self
                .pins_by_id
                .get(ov_id)
                .is_some_and(|p| !pin_matches_focus_keys(p.label_id, &p.category, &self.focus_keys))
        {
            self.pinned_override_id = None;
        }
        self.bump_state();
        true
    }

    pub fn is_excluded(&self, id: &str) -> bool {
        is_excluded_in(
            &self.collected_ids,
            &self.skipped_ids,
            &self.blacklisted_ids,
            id,
        )
    }

    pub fn clear_exclusions_for_ids(&mut self, ids: &[String]) {
        let mut changed = false;
        for sid in ids {
            if self.collected_ids.remove(sid) {
                self.clear_collected_tracking(sid);
                changed = true;
            }
            if self.skipped_ids.remove(sid) {
                changed = true;
            }
        }
        if changed {
            self.bump_excluded();
        }
    }

    pub fn excluded_ids_arc(&mut self) -> Arc<HashSet<String>> {
        let key = (
            self.excluded_generation,
            self.collected_ids.len(),
            self.skipped_ids.len(),
            self.blacklisted_ids.len(),
        );
        if let Some((cached_key, ref arc)) = self.excluded_cache
            && cached_key == key
        {
            return Arc::clone(arc);
        }
        let arc = Arc::new(self.excluded_ids());
        self.excluded_cache = Some((key, Arc::clone(&arc)));
        arc
    }

    pub fn excluded_ids(&self) -> HashSet<String> {
        let mut out = self.collected_ids.clone();
        out.extend(self.skipped_ids.iter().cloned());
        out.extend(self.blacklisted_ids.iter().cloned());
        out
    }

    pub fn set_pins(
        &mut self,
        pins: Vec<NavPin>,
        reset_order: bool,
        coverage: Option<(f64, f64, f64)>,
    ) {
        let mut new_by_id: HashMap<String, NavPin> = HashMap::new();
        let mut new_order: Vec<String> = Vec::new();
        let mut incoming_web: HashMap<String, NavPin> = HashMap::new();
        for mut pin in pins {
            pin.normalize();
            if pin.stop_kind.is_none() && pin.route_section_index.is_none() {
                incoming_web.insert(pin.id.clone(), pin.clone());
            }
            if !new_by_id.contains_key(&pin.id) {
                new_order.push(pin.id.clone());
            }
            new_by_id.insert(pin.id.clone(), pin);
        }

        let cov = coverage.and_then(|(c_lat, c_lng, c_rad)| {
            if c_lat.is_finite() && c_lng.is_finite() && c_rad.is_finite() && c_rad > 0.0 {
                Some((c_lat, c_lng, c_rad))
            } else {
                None
            }
        });

        let route_ids: HashSet<String> = self
            .route_queue
            .as_ref()
            .map(|rq| rq.iter().cloned().collect())
            .unwrap_or_default();

        let now = (self.clock)();
        let collected_snapshot: Vec<String> = self.collected_ids.iter().cloned().collect();
        for pid in collected_snapshot {
            if new_by_id.contains_key(&pid) {
                if self.can_externally_unmark(&pid, now) {
                    self.unmark_externally_collected(&pid);
                }
            } else if !reset_order
                && !self.local_only_collected_ids.contains(&pid)
                && let Some((c_lat, c_lng, c_rad)) = cov
                && let Some(old) = self
                    .pins_by_id
                    .get(&pid)
                    .or_else(|| self.history_pins.get(&pid))
            {
                let active_map = self
                    .active_space
                    .as_ref()
                    .map(|sk| sk.map_id)
                    .unwrap_or(old.map_id);
                let inside = (old.lat - c_lat).hypot(old.lng - c_lng)
                    <= c_rad * COVERAGE_INSIDE_FACTOR;
                if inside && old.map_id == active_map {
                    self.web_confirmed_collected.insert(pid);
                }
            }
        }

        let retained = self.retained_ids();
        for pid in retained {
            let is_route_stop = route_ids.contains(&pid);
            if let Some(incoming) = new_by_id.get_mut(&pid) {
                // Preserve RouteDocument metadata when a nearby filter pin shares an ID with an active route stop.
                if is_route_stop && let Some(old) = self.pins_by_id.get(&pid) {
                    if incoming.stop_kind.is_none() {
                        incoming.stop_kind = old.stop_kind.clone();
                    }
                    if incoming.route_section_index.is_none() {
                        incoming.route_section_index = old.route_section_index;
                    }
                    if incoming.route_section_total.is_none() {
                        incoming.route_section_total = old.route_section_total;
                    }
                    if incoming.route_section_name.is_none() {
                        incoming.route_section_name = old.route_section_name.clone();
                    }
                    if incoming.floor_id.is_none() {
                        incoming.floor_id = old.floor_id.clone();
                    }
                    if incoming.floor_name.is_none() {
                        incoming.floor_name = old.floor_name.clone();
                    }
                    if incoming.description.is_empty() {
                        incoming.description = old.description.clone();
                    }
                    if incoming.image_url.is_empty() {
                        incoming.image_url = old.image_url.clone();
                    }
                    if incoming.label_id.is_none() {
                        incoming.label_id = old.label_id;
                    }
                    if incoming.guide_pin_id.is_none() {
                        incoming.guide_pin_id = old.guide_pin_id.clone();
                    }
                    if incoming.video_url.is_empty() {
                        incoming.video_url = old.video_url.clone();
                    }
                }
                continue;
            }
            let is_locked = self
                .target_lock_pin
                .as_ref()
                .is_some_and(|p| p.id == pid);
            let Some(old) = self.pins_by_id.get(&pid).cloned().or_else(|| {
                self.target_lock_pin
                    .as_ref()
                    .filter(|p| p.id == pid)
                    .cloned()
            }) else {
                continue;
            };
            if is_locked || is_route_stop || self.is_protected(&pid) {
                // Keep actively locked pin, active route stop, or protected pin until completed/cleared.
            } else if let Some((c_lat, c_lng, c_rad)) = cov {
                let inside = (old.lat - c_lat).hypot(old.lng - c_lng)
                    <= c_rad * COVERAGE_INSIDE_FACTOR;
                let active_map = self
                    .active_space
                    .as_ref()
                    .map(|sk| sk.map_id)
                    .unwrap_or(old.map_id);
                if inside && old.map_id == active_map {
                    continue;
                }
            } else {
                continue;
            }
            new_by_id.insert(pid.clone(), old);
            new_order.push(pid);
        }

        self.pins_by_id = new_by_id;
        self.pin_order = new_order;

        if reset_order || cov.is_none() {
            self.web_pins_by_id = incoming_web;
        } else {
            if let Some((c_lat, c_lng, c_rad)) = cov {
                let active_map = self.active_space.as_ref().map(|sk| sk.map_id);
                self.web_pins_by_id.retain(|pid, old| {
                    if incoming_web.contains_key(pid) {
                        return true;
                    }
                    if !self.pins_by_id.contains_key(pid) {
                        return false;
                    }
                    let am = active_map.unwrap_or(old.map_id);
                    let inside = (old.lat - c_lat).hypot(old.lng - c_lng)
                        <= c_rad * COVERAGE_INSIDE_FACTOR;
                    !(inside && old.map_id == am)
                });
            }
            self.web_pins_by_id.extend(incoming_web);
        }

        if reset_order {
            self.orders.clear();
        }
        self.selected_by_space
            .retain(|_, pid| self.pins_by_id.contains_key(pid));
        if let Some(ref ov) = self.pinned_override_id
            && !self.pins_by_id.contains_key(ov)
        {
            self.pinned_override_id = None;
        }
        if self.active_space.is_none()
            && let Some(first_id) = self.pin_order.first()
            && let Some(first_pin) = self.pins_by_id.get(first_id)
        {
            self.active_space = Some(first_pin.space_key());
        }
        self.bump_pins();
    }

    pub fn set_waypoints(&mut self, waypoints: Vec<Value>) {
        self.waypoints = waypoints;
    }

    pub fn set_route_queue(&mut self, ordered_pins: Vec<NavPin>) {
        if ordered_pins.is_empty() {
            self.clear_route_queue();
            return;
        }
        let mut queue_ids = Vec::with_capacity(ordered_pins.len());
        let mut seen = HashSet::with_capacity(ordered_pins.len());
        for mut pin in ordered_pins {
            pin.normalize();
            let pid = pin.id.clone();
            if !self.pins_by_id.contains_key(&pid) {
                self.pins_by_id.insert(pid.clone(), pin);
                self.pin_order.push(pid.clone());
            }
            if seen.insert(pid.clone()) {
                queue_ids.push(pid);
            }
        }
        self.install_route_queue(queue_ids);
    }

    pub fn set_route_queue_ids(&mut self, ordered_ids: &[String]) {
        if ordered_ids.is_empty() {
            self.clear_route_queue();
            return;
        }
        let mut queue_ids = Vec::with_capacity(ordered_ids.len());
        let mut seen = HashSet::with_capacity(ordered_ids.len());
        for pid in ordered_ids {
            if self.pins_by_id.contains_key(pid) && seen.insert(pid.clone()) {
                queue_ids.push(pid.clone());
            }
        }
        self.install_route_queue(queue_ids);
    }

    fn install_route_queue(&mut self, queue_ids: Vec<String>) {
        if queue_ids.is_empty() {
            self.clear_route_queue();
            return;
        }
        let first_space = self
            .pins_by_id
            .get(&queue_ids[0])
            .map(NavPin::space_key);
        self.route_queue = Some(queue_ids);
        self.route_index = 0;
        self.route_approach = None;
        self.route_near_stop_id = None;
        self.pinned_override_id = None;
        if self.active_space.is_none() {
            self.active_space = first_space;
        }
        self.sync_route_index_forward();
        self.resolved_cache_key.clear();
        self.bump_state();
    }

    pub fn clear_route_queue(&mut self) {
        self.route_queue = None;
        self.route_index = 0;
        self.route_approach = None;
        self.route_near_stop_id = None;
        self.resolved_cache_key.clear();
        self.bump_state();
    }

    /// Clears transient nearby pins, target lock, and route queue when the active
    /// browser tab switches between different map providers (e.g. HoYoLAB <-> AppSample
    /// or Kongying), preventing stale pin IDs from one provider from being marked on another.
    pub fn clear_for_provider_switch(&mut self) -> bool {
        let had_lock = self.target_lock_pin.is_some();
        self.pins_by_id.clear();
        self.pin_order.clear();
        self.web_pins_by_id.clear();
        self.selected_by_space.clear();
        self.orders.clear();
        self.cycle_order = None;
        self.pinned_override_id = None;
        self.target_lock_pin = None;
        self.user_locked_id = None;
        self.closer_candidate = None;
        self.auto_detour_pin_id = None;
        self.auto_detour_dismissed.clear();
        self.detour_cycle_order = None;
        self.route_queue = None;
        self.route_index = 0;
        self.last_guidance = None;
        if self.active_route.is_some() {
            let sec_idx = self.active_section_idx;
            self.install_active_route_section(sec_idx);
        }
        self.bump_pins();
        had_lock
    }

    /// Inserts or updates a single synthetic pin in O(1) without cloning all active pins.
    pub fn upsert_synthetic_pin(&mut self, mut pin: NavPin) -> bool {
        pin.normalize();
        let pid = pin.id.clone();
        if !self.pins_by_id.contains_key(&pid) {
            if self.pins_by_id.len() >= MAX_NAV_PINS {
                return false;
            }
            self.pin_order.push(pid.clone());
        }
        self.pins_by_id.insert(pid, pin.clone());
        if self.active_space.is_none() {
            self.active_space = Some(pin.space_key());
        }
        self.bump_pins();
        true
    }

    /// Locks navigation onto a single target pin until collected/skipped/blacklisted,
    /// cleared via [`Self::clear_target_lock`], or replaced by a loaded route.
    pub fn lock_target_pin(&mut self, mut pin: NavPin) -> NavPin {
        pin.normalize();
        let pid = pin.id.clone();
        if let Some(existing) = self.pins_by_id.get(&pid) {
            if pin.floor_id.is_none() {
                pin.floor_id = existing.floor_id.clone();
            }
            if pin.floor_name.is_none() {
                pin.floor_name = existing.floor_name.clone();
            }
            if pin.image_url.is_empty() {
                pin.image_url = existing.image_url.clone();
            }
            if pin.description.is_empty() {
                pin.description = existing.description.clone();
            }
            if pin.category.is_empty() {
                pin.category = existing.category.clone();
            }
            if pin.label_id.is_none() {
                pin.label_id = existing.label_id;
            }
            if pin.parent_label_id.is_none() {
                pin.parent_label_id = existing.parent_label_id;
            }
            if pin.guide_pin_id.is_none() {
                pin.guide_pin_id = existing.guide_pin_id.clone();
            }
            if pin.video_url.is_empty() {
                pin.video_url = existing.video_url.clone();
            }
            self.pins_by_id.insert(pid.clone(), pin.clone());
        } else {
            if self.pins_by_id.len() >= MAX_NAV_PINS {
                let route_ids: HashSet<&str> = self
                    .route_queue
                    .as_ref()
                    .map(|rq| rq.iter().map(String::as_str).collect())
                    .unwrap_or_default();
                let evict_idx = self.pin_order.iter().position(|id| {
                    self.user_locked_id.as_deref() != Some(id.as_str())
                        && self.pinned_override_id.as_deref() != Some(id.as_str())
                        && !route_ids.contains(id.as_str())
                });
                if let Some(idx) = evict_idx {
                    let evicted = self.pin_order.remove(idx);
                    self.pins_by_id.remove(&evicted);
                }
            }
            if self.pins_by_id.len() < MAX_NAV_PINS {
                self.pin_order.push(pid.clone());
                self.pins_by_id.insert(pid.clone(), pin.clone());
            }
        }
        self.skipped_ids.remove(&pid);
        self.blacklisted_ids.remove(&pid);
        self.target_lock_pin = Some(pin.clone());
        self.user_locked_id = Some(pid);
        self.closer_candidate = None;
        if self.active_space.is_none() {
            self.active_space = Some(pin.space_key());
        }
        self.bump_excluded();
        self.bump_pins();
        pin
    }

    /// Clears the active single-pin target lock. Returns `true` if a lock was active.
    pub fn clear_target_lock(&mut self) -> bool {
        let Some(locked) = self.target_lock_pin.take() else {
            return false;
        };
        if self.user_locked_id.as_deref() == Some(locked.id.as_str()) {
            self.user_locked_id = None;
        }
        if self.pinned_override_id.as_deref() == Some(locked.id.as_str()) {
            self.pinned_override_id = None;
        }
        self.resolved_cache_key.clear();
        self.bump_state();
        true
    }

    /// Clears any manual user lock (single-pin target lock, cycle/selection lock,
    /// or cross-floor override) and points guidance straight back at the nearest pin, the same
    /// pick as after a mark. Returns `true` if any user lock was active.
    pub fn clear_user_locks(&mut self) -> bool {
        let cleared_target = self.clear_target_lock();
        let cleared_user = self.user_locked_id.take().is_some();
        let cleared_override = self.pinned_override_id.take().is_some();
        let cleared_auto_detour = if let Some(det_id) = self.auto_detour_pin_id.take() {
            self.auto_detour_dismissed.insert(det_id);
            true
        } else if let Some(near_id) = self.route_near_stop_id.take() {
            self.auto_detour_dismissed.insert(near_id);
            true
        } else {
            false
        };
        let had_cycle = self.detour_cycle_order.take().is_some();
        let cleared = cleared_target || cleared_user || cleared_override || cleared_auto_detour || had_cycle;
        if cleared {
            self.closer_candidate = None;
            self.cycle_order = None;
            self.resolved_cache_key.clear();
            self.bump_state();
            self.reselect_nearest();
        }
        cleared
    }

    /// Selects the active space's nearest pin. Without it an unlocked target stays on the old
    /// pick until proximity takeover fires, which can take a while or never happen when the old
    /// pin is ahead and the nearest is behind. Routes keep their own order.
    fn reselect_nearest(&mut self) {
        if self.route_queue.is_some() {
            return;
        }
        let Some(space) = self.active_space.clone() else {
            return;
        };
        let pos = self.last_pos_by_space.get(&space).copied();
        let heading = self.last_heading_by_space.get(&space).copied();
        let nearest_id = {
            let eligible = eligible_for_space_in(
                &self.pin_order,
                &self.pins_by_id,
                &self.collected_ids,
                &self.skipped_ids,
                &self.blacklisted_ids,
                &space,
                &self.focus_keys,
            );
            Self::nearest_of_refs(&eligible, pos, heading).map(|p| p.id.clone())
        };
        if let Some(nid) = nearest_id {
            self.resolved_cache_key.remove(&space);
            self.selected_by_space.insert(space, nid);
            self.bump_state();
        }
    }

    /// Returns the currently locked single target pin, if any.
    pub fn locked_target_pin(&self) -> Option<&NavPin> {
        let locked = self.target_lock_pin.as_ref()?;
        self.pins_by_id.get(&locked.id).or(Some(locked))
    }

    /// Returns the user-locked (cycle/selection) pin ID, if any.
    pub fn user_locked_id(&self) -> Option<&str> {
        self.user_locked_id.as_deref()
    }

    /// Resets local progress for the active route document or route queue without touching HoYoLAB.
    pub fn reset_route_progress(&mut self) -> bool {
        if let Some(doc) = self.active_route.as_ref() {
            let stop_ids: Vec<String> = doc
                .sections
                .iter()
                .flat_map(|sec| sec.stops.iter().map(|s| s.id.clone()))
                .collect();
            for id in &stop_ids {
                self.collected_ids.remove(id);
                self.clear_collected_tracking(id);
                self.skipped_ids.remove(id);
            }
            self.passed_waypoint_ids.clear();
            self.completed_sections_this_run.clear();
            self.prev_section_completed_at_ms.clear();
            self.clear_target_lock();
            self.auto_detour_pin_id = None;
            self.auto_detour_dismissed.clear();
            self.detour_cycle_order = None;
            self.manual_section_anchor = None;
            self.manual_section_pending_anchor = false;
            self.active_section_idx = 0;
            self.bump_excluded();
            self.install_active_route_section(0);
            return true;
        }
        if let Some(rq) = self.route_queue.clone() {
            let rq_set: HashSet<&str> = rq.iter().map(String::as_str).collect();
            for id in &rq {
                self.collected_ids.remove(id);
                self.clear_collected_tracking(id);
                self.skipped_ids.remove(id);
            }
            self.passed_waypoint_ids
                .retain(|(_, pid)| !rq_set.contains(pid.as_str()));
            self.clear_target_lock();
            self.route_index = 0;
            let _ = self.sync_route_index_forward();
            self.bump_excluded();
            return true;
        }
        false
    }

    /// Resets local progress for a single section (`section_idx`, or active section when `None`),
    /// preserving collected stops and passed waypoints in all other sections.
    pub fn reset_route_section_progress(&mut self, section_idx: Option<usize>) -> Option<usize> {
        let (target_idx, target_stop_ids, other_stop_ids) = {
            let doc = self.active_route.as_ref()?;
            let sec_len = doc.sections.len();
            if sec_len == 0 {
                return None;
            }
            let target_idx = section_idx.unwrap_or(self.active_section_idx.min(sec_len - 1));
            if target_idx >= sec_len {
                return None;
            }
            let other_ids: HashSet<String> = doc
                .sections
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != target_idx)
                .flat_map(|(_, sec)| sec.stops.iter().map(|s| s.id.clone()))
                .collect();
            let target_ids: Vec<String> = doc.sections[target_idx]
                .stops
                .iter()
                .map(|s| s.id.clone())
                .collect();
            (target_idx, target_ids, other_ids)
        };

        for id in &target_stop_ids {
            if !other_stop_ids.contains(id) {
                self.collected_ids.remove(id);
                self.clear_collected_tracking(id);
                self.skipped_ids.remove(id);
            }
        }
        self.passed_waypoint_ids
            .retain(|(s_idx, _)| *s_idx != target_idx);
        self.completed_sections_this_run.remove(&target_idx);
        self.prev_section_completed_at_ms.remove(&target_idx);
        self.bump_excluded();

        if target_idx == self.active_section_idx {
            self.clear_target_lock();
            self.auto_detour_pin_id = None;
            self.auto_detour_dismissed.clear();
            self.detour_cycle_order = None;
            self.manual_section_anchor = None;
            self.manual_section_pending_anchor = false;
            self.install_active_route_section(target_idx);
        }
        Some(target_idx)
    }

    /// Puts the sections of a repeatable farm route whose spots have respawned back to 0 % and
    /// returns how many. A finished section counts from its completion, an unfinished one from
    /// `last_progress_ms`. A half-run route stays on its section; a finished one starts over.
    pub fn restart_respawned_sections(&mut self, now_ms: u64, last_progress_ms: u64) -> usize {
        let Some(doc) = self.active_route.as_ref() else {
            return 0;
        };
        let Some(hours) = infer_respawn_hours(
            doc.source.path_id.as_deref().unwrap_or(""),
            &doc.title,
            Self::is_repeatable_farm_route(doc),
        ) else {
            return 0;
        };
        let respawn_ms = u64::from(hours) * 3_600_000;
        let taken = |id: &str| self.collected_ids.contains(id) || self.skipped_ids.contains(id);
        let due: Vec<usize> = doc
            .sections
            .iter()
            .enumerate()
            .filter(|(i, sec)| {
                let since = self
                    .section_completed_at_ms
                    .get(i)
                    .filter(|_| self.completed_sections_this_run.contains(i))
                    .copied()
                    .unwrap_or(last_progress_ms);
                now_ms.saturating_sub(since) >= respawn_ms && sec.stops.iter().any(|s| taken(&s.id))
            })
            .map(|(i, _)| i)
            .collect();
        let finished = !doc.sections.iter().filter(|sec| !sec.disabled).any(|sec| {
            sec.stops
                .iter()
                .any(|s| s.kind == RouteStopKind::Collectible && !self.is_excluded(&s.id))
        });
        let start_over = due
            .iter()
            .copied()
            .find(|&i| finished && !doc.sections[i].disabled);
        for &i in &due {
            self.reset_route_section_progress(Some(i));
        }
        if let Some(idx) = start_over {
            self.install_active_route_section(idx);
        }
        due.len()
    }

    pub fn is_route_stop_done_in_section(&self, section_idx: usize, pid: &str) -> bool {
        self.collected_ids.contains(pid)
            || self.skipped_ids.contains(pid)
            || self.blacklisted_ids.contains(pid)
            || (self.route_queue.is_some()
                && self.passed_waypoint_ids.contains(&(section_idx, pid.to_owned())))
    }

    pub fn is_route_stop_done(&self, pid: &str) -> bool {
        self.is_route_stop_done_in_section(self.active_section_idx, pid)
    }

    pub fn is_repeatable_farm_route(doc: &RouteDocument) -> bool {
        is_repeatable_farm_doc(doc)
    }

    pub fn set_auto_pass_farm_collectibles(&mut self, enabled: bool) {
        if self.auto_pass_farm_collectibles != enabled {
            self.auto_pass_farm_collectibles = enabled;
            self.bump_state();
        }
    }

    pub fn auto_pass_farm_collectibles(&self) -> bool {
        self.auto_pass_farm_collectibles
    }

    pub fn set_auto_detour_nearby(&mut self, enabled: bool) {
        self.auto_detour_nearby = enabled;
        if !enabled {
            self.auto_detour_pin_id = None;
            self.auto_detour_dismissed.clear();
        }
        self.bump_state();
    }

    pub fn auto_detour_nearby(&self) -> bool {
        self.auto_detour_nearby
    }

    pub fn export_route_progress(&self) -> Option<ExportedRouteProgress> {
        let doc = self.active_route.as_ref()?;
        if doc.sections.is_empty() {
            return None;
        }
        let sec_idx = self.active_section_idx.min(doc.sections.len() - 1);
        let mut route_collectible_ids = HashSet::new();
        let mut total_collectibles = 0usize;
        for sec in &doc.sections {
            for stop in &sec.stops {
                if stop.kind == RouteStopKind::Collectible {
                    total_collectibles += 1;
                    route_collectible_ids.insert(stop.id.as_str());
                }
            }
        }
        let mut collected: Vec<String> = self
            .collected_ids
            .iter()
            .filter(|id| route_collectible_ids.contains(id.as_str()))
            .cloned()
            .collect();
        collected.sort();
        let mut passed: Vec<(usize, String)> = self.passed_waypoint_ids.iter().cloned().collect();
        passed.sort();
        Some((sec_idx, collected, passed, total_collectibles))
    }

    pub fn restore_route_progress(
        &mut self,
        section_idx: usize,
        collected_ids: &[String],
        passed_waypoints: &[(usize, String)],
    ) {
        let Some(ref doc) = self.active_route else {
            return;
        };
        if doc.sections.is_empty() {
            return;
        }
        let clamped_sec = section_idx.min(doc.sections.len() - 1);
        for raw_id in collected_ids {
            let pid = raw_id.trim();
            if !pid.is_empty()
                && self.insert_collected_id_bounded(pid)
                && self.local_only_collected_ids.len() < MAX_COLLECTED_IDS
            {
                self.local_only_collected_ids.insert(pid.to_owned());
            }
        }
        for (sec_i, pid) in passed_waypoints {
            let trimmed = pid.trim();
            if !trimmed.is_empty() {
                self.passed_waypoint_ids
                    .insert((*sec_i, trimmed.to_owned()));
            }
        }
        self.bump_excluded();
        self.install_active_route_section(clamped_sec);
    }

    pub fn active_route_doc(&self) -> Option<(&RouteDocument, usize)> {
        let doc = self.active_route.as_ref()?;
        Some((doc, self.active_section_idx.min(doc.sections.len().saturating_sub(1))))
    }

    pub fn active_route_section_index(&self) -> Option<usize> {
        self.active_route_doc().map(|(_, idx)| idx)
    }

    pub fn clear_route_document(&mut self) {
        let mut route_stop_ids: HashSet<String> = HashSet::new();
        if let Some(ref doc) = self.active_route {
            for sec in &doc.sections {
                for stop in &sec.stops {
                    route_stop_ids.insert(stop.id.clone());
                }
            }
        }
        if let Some(ref rq) = self.route_queue {
            for pid in rq {
                route_stop_ids.insert(pid.clone());
            }
        }
        for (pid, pin) in &self.pins_by_id {
            if pin.route_section_index.is_some() || pin.stop_kind.is_some() {
                route_stop_ids.insert(pid.clone());
            }
        }

        self.active_route = None;
        self.active_section_idx = 0;
        self.manual_section_anchor = None;
        self.manual_section_pending_anchor = false;
        self.auto_detour_pin_id = None;
        self.auto_detour_dismissed.clear();
        self.detour_cycle_order = None;
        self.passed_waypoint_ids.clear();
        self.section_completed_at_ms.clear();
        self.prev_section_completed_at_ms.clear();
        self.completed_sections_this_run.clear();
        self.clear_route_queue();

        if !route_stop_ids.is_empty() {
            let mut remove_ids: HashSet<String> = HashSet::new();
            for pid in &route_stop_ids {
                if let Some(web_pin) = self.web_pins_by_id.get(pid).cloned() {
                    self.pins_by_id.insert(pid.clone(), web_pin);
                } else {
                    remove_ids.insert(pid.clone());
                }
            }
            if !remove_ids.is_empty() {
                self.pins_by_id.retain(|pid, _| !remove_ids.contains(pid));
                self.pin_order.retain(|pid| !remove_ids.contains(pid));
                self.selected_by_space
                    .retain(|_, pid| !remove_ids.contains(pid));
                for order in self.orders.values_mut() {
                    order.retain(|pid| !remove_ids.contains(pid));
                }
                self.orders.retain(|_, order| !order.is_empty());
                if let Some(ref mut cycle) = self.cycle_order {
                    cycle.ids.retain(|pid| !remove_ids.contains(pid));
                    if cycle.ids.is_empty() {
                        self.cycle_order = None;
                    }
                }
                if self
                    .pinned_override_id
                    .as_ref()
                    .is_some_and(|pid| remove_ids.contains(pid))
                {
                    self.pinned_override_id = None;
                }
                if self
                    .user_locked_id
                    .as_ref()
                    .is_some_and(|pid| remove_ids.contains(pid))
                {
                    self.user_locked_id = None;
                }
                if self
                    .target_lock_pin
                    .as_ref()
                    .is_some_and(|p| remove_ids.contains(&p.id))
                {
                    self.target_lock_pin = None;
                }
                if self
                    .closer_candidate
                    .as_ref()
                    .is_some_and(|pid| remove_ids.contains(pid))
                {
                    self.closer_candidate = None;
                }
            }
            self.last_guidance = None;
            self.bump_pins();
        }
    }

    fn refresh_completed_sections_without_stamping(&mut self) {
        self.completed_sections_this_run.clear();
        let Some(ref doc) = self.active_route else {
            return;
        };
        for (i, sec) in doc.sections.iter().enumerate() {
            let sec_total = sec.collectible_count();
            if sec_total == 0 {
                continue;
            }
            let sec_done = sec
                .stops
                .iter()
                .filter(|s| {
                    s.kind == RouteStopKind::Collectible
                        && is_excluded_in(
                            &self.collected_ids,
                            &self.skipped_ids,
                            &self.blacklisted_ids,
                            &s.id,
                        )
                })
                .count();
            if sec_done >= sec_total {
                self.completed_sections_this_run.insert(i);
            }
        }
    }

    /// Updates per-section completion timestamps when any section transitions between
    /// incomplete and complete, preserving prior timestamps across resets and restoring
    /// them on immediate undo/unmark.
    pub fn sync_section_completion_timestamps(&mut self, now_ms: u64) {
        let Some(ref doc) = self.active_route else {
            return;
        };
        for (i, sec) in doc.sections.iter().enumerate() {
            let sec_total = sec.collectible_count();
            if sec_total == 0 {
                continue;
            }
            let sec_done = sec
                .stops
                .iter()
                .filter(|s| {
                    s.kind == RouteStopKind::Collectible
                        && is_excluded_in(
                            &self.collected_ids,
                            &self.skipped_ids,
                            &self.blacklisted_ids,
                            &s.id,
                        )
                })
                .count();
            if sec_done >= sec_total {
                if self.completed_sections_this_run.insert(i) {
                    self.prev_section_completed_at_ms
                        .entry(i)
                        .or_insert_with(|| self.section_completed_at_ms.get(&i).copied());
                    self.section_completed_at_ms.insert(i, now_ms);
                }
            } else if self.completed_sections_this_run.remove(&i)
                && let Some(prev) = self.prev_section_completed_at_ms.remove(&i)
            {
                match prev {
                    Some(ts) => {
                        self.section_completed_at_ms.insert(i, ts);
                    }
                    None => {
                        self.section_completed_at_ms.remove(&i);
                    }
                }
            }
        }
    }

    fn sync_section_completion_timestamps_now(&mut self) {
        if self.active_route.is_some() {
            self.sync_section_completion_timestamps(now_epoch_ms());
        }
    }

    pub fn restore_section_completed_at(&mut self, map: &BTreeMap<usize, u64>) {
        self.section_completed_at_ms.clear();
        self.prev_section_completed_at_ms.clear();
        if let Some(ref doc) = self.active_route {
            let sec_len = doc.sections.len();
            for (&idx, &ts) in map {
                if idx < sec_len && ts > 0 {
                    self.section_completed_at_ms.insert(idx, ts);
                }
            }
        }
        self.refresh_completed_sections_without_stamping();
    }

    pub fn export_section_completed_at(&self) -> BTreeMap<usize, u64> {
        self.section_completed_at_ms.clone()
    }

    /// Synchronizes collected state for collectible stops of the active `RouteDocument` without
    /// altering non-route pins in `collected_ids`. Returns `true` if any route stop changed.
    pub fn sync_route_marked_ids(&mut self, marked_ids: &[String]) -> bool {
        let Some(ref doc) = self.active_route else {
            return false;
        };
        let mut route_collectibles: HashSet<String> = HashSet::new();
        for sec in &doc.sections {
            for stop in &sec.stops {
                if stop.kind == RouteStopKind::Collectible {
                    route_collectibles.insert(stop.id.clone());
                }
            }
        }
        if route_collectibles.is_empty() {
            return false;
        }
        let incoming: HashSet<&str> = marked_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();

        let mut changed = false;
        let mut any_unmarked = false;
        for cid in route_collectibles {
            if incoming.contains(cid.as_str()) {
                if self.insert_collected_id_bounded(&cid) {
                    changed = true;
                }
                if self.collected_ids.contains(&cid) {
                    if self.web_confirmed_collected.len() < MAX_COLLECTED_IDS {
                        self.web_confirmed_collected.insert(cid.clone());
                    }
                    self.local_only_collected_ids.remove(&cid);
                    self.collected_at.remove(&cid);
                }
            } else if self.collected_ids.remove(&cid) {
                self.clear_collected_tracking(&cid);
                changed = true;
                any_unmarked = true;
            }
        }
        if changed {
            if any_unmarked {
                self.route_index = 0;
            }
            let _ = self.sync_route_index_forward();
            self.sync_section_completion_timestamps_now();
            self.bump_excluded();
        }
        changed
    }

    pub fn load_route_document(
        &mut self,
        doc: RouteDocument,
        section_idx: Option<usize>,
        initially_marked_ids: &[String],
    ) -> Option<usize> {
        self.clear_target_lock();
        self.auto_detour_pin_id = None;
        self.auto_detour_dismissed.clear();
        self.detour_cycle_order = None;
        self.manual_section_anchor = None;
        self.manual_section_pending_anchor = false;
        self.section_completed_at_ms.clear();
        self.prev_section_completed_at_ms.clear();
        self.completed_sections_this_run.clear();
        for raw_id in initially_marked_ids {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() && self.insert_collected_id_bounded(trimmed) {
                if self.web_confirmed_collected.len() < MAX_COLLECTED_IDS {
                    self.web_confirmed_collected.insert(trimmed.to_owned());
                }
                self.local_only_collected_ids.remove(trimmed);
                self.collected_at.remove(trimmed);
            }
        }
        self.passed_waypoint_ids.clear();
        if doc.sections.is_empty() {
            self.clear_route_document();
            return None;
        }

        let chosen_idx = match section_idx {
            Some(i) if i < doc.sections.len() => i,
            _ => doc
                .sections
                .iter()
                .position(|sec| {
                    !sec.disabled
                        && sec
                            .stops
                            .iter()
                            .any(|s| s.kind == RouteStopKind::Collectible && !self.is_excluded(&s.id))
                })
                .or_else(|| doc.sections.iter().position(|sec| !sec.disabled))
                .unwrap_or(0),
        };
        self.bump_excluded();
        self.active_route = Some(doc);
        self.install_active_route_section(chosen_idx);
        self.refresh_completed_sections_without_stamping();
        Some(chosen_idx)
    }

    pub fn set_route_sections_enabled(
        &mut self,
        disabled_indices: &HashSet<usize>,
    ) -> Result<bool, String> {
        let Some(ref doc) = self.active_route else {
            return Err("No active route".to_owned());
        };
        if doc.sections.is_empty() {
            return Err("No active route".to_owned());
        }
        let sec_len = doc.sections.len();
        let enabled_count = (0..sec_len)
            .filter(|i| !disabled_indices.contains(i))
            .count();
        if enabled_count == 0 {
            return Err("At least one route section must remain enabled".to_owned());
        }
        let mut changed = false;
        let cur = self.active_section_idx.min(sec_len - 1);
        let mut next_enabled_if_disabled: Option<usize> = None;
        if let Some(ref mut doc_mut) = self.active_route {
            for (i, sec) in doc_mut.sections.iter_mut().enumerate() {
                let dis = disabled_indices.contains(&i);
                if sec.disabled != dis {
                    sec.disabled = dis;
                    changed = true;
                }
            }
            if doc_mut.sections[cur].disabled {
                next_enabled_if_disabled = (1..sec_len)
                    .map(|off| (cur + off) % sec_len)
                    .find(|&i| !doc_mut.sections[i].disabled);
            }
        }
        if changed {
            self.bump_state();
        }
        if let Some(next_idx) = next_enabled_if_disabled {
            self.select_route_section(next_idx);
        }
        Ok(changed)
    }

    pub fn select_route_section(&mut self, section_idx: usize) -> bool {
        let Some(ref doc) = self.active_route else {
            return false;
        };
        if section_idx >= doc.sections.len() {
            return false;
        }
        let doc_map_id = doc.map_id;
        let anchor = self
            .last_route_player_pos
            .filter(|(m, _, _)| *m == doc_map_id)
            .or_else(|| self.manual_section_anchor.filter(|(m, _, _)| *m == doc_map_id))
            .or_else(|| {
                self.last_pos_by_space
                    .iter()
                    .find(|(sp, _)| sp.map_id == doc_map_id)
                    .map(|(sp, &(lat, lng))| (sp.map_id, lat, lng))
            });
        self.clear_target_lock();
        self.auto_detour_pin_id = None;
        self.auto_detour_dismissed.clear();
        self.detour_cycle_order = None;
        self.manual_section_anchor = anchor;
        self.manual_section_pending_anchor = anchor.is_none();
        self.install_active_route_section(section_idx);
        true
    }

    pub fn step_route_section(&mut self, delta: isize) -> RouteSectionStepResult {
        let (section_total, enabled, cur_idx) = {
            let Some(doc) = self.active_route.as_ref() else {
                return RouteSectionStepResult::NoRoute;
            };
            if doc.sections.is_empty() {
                return RouteSectionStepResult::NoRoute;
            }
            let enabled: Vec<usize> = doc
                .sections
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (!s.disabled).then_some(i))
                .collect();
            let cur = self.active_section_idx.min(doc.sections.len() - 1);
            if enabled.len() <= 1 {
                let single_idx = enabled.first().copied().unwrap_or(cur);
                return RouteSectionStepResult::SingleSection {
                    section_index: single_idx,
                    section_name: doc.sections[single_idx].name.clone(),
                };
            }
            (doc.sections.len(), enabled, cur)
        };
        let next_idx = if let Some(pos) = enabled.iter().position(|&i| i == cur_idx) {
            let next_pos = ((pos as isize) + delta).rem_euclid(enabled.len() as isize) as usize;
            enabled[next_pos]
        } else if delta >= 0 {
            enabled
                .iter()
                .copied()
                .find(|&i| i > cur_idx)
                .unwrap_or(enabled[0])
        } else {
            enabled
                .iter()
                .copied()
                .rfind(|&i| i < cur_idx)
                .unwrap_or(*enabled.last().unwrap_or(&enabled[0]))
        };
        let had_lock = self.target_lock_pin.is_some();
        self.select_route_section(next_idx);
        let lock_cleared = had_lock && self.target_lock_pin.is_none();

        let (section_name, done, total) = self
            .active_route
            .as_ref()
            .and_then(|doc| doc.sections.get(next_idx))
            .map(|sec| {
                let mut total = 0usize;
                let mut done = 0usize;
                for s in &sec.stops {
                    if s.kind == RouteStopKind::Collectible {
                        total += 1;
                        if self.is_excluded(&s.id) {
                            done += 1;
                        }
                    }
                }
                (sec.name.clone(), done, total)
            })
            .unwrap_or_default();

        RouteSectionStepResult::Switched {
            section_index: next_idx,
            section_total,
            section_name,
            done,
            total,
            lock_cleared,
        }
    }

    fn install_active_route_section(&mut self, sec_idx: usize) {
        let Some(doc) = self.active_route.as_ref() else {
            return;
        };
        if sec_idx >= doc.sections.len() {
            return;
        }
        let map_id = doc.map_id;
        let total_secs = doc.sections.len();
        let sec = &doc.sections[sec_idx];

        let mut queue_ids = Vec::with_capacity(sec.stops.len());
        let mut seen = HashSet::with_capacity(sec.stops.len());
        for s in &sec.stops {
            let mut pin = NavPin {
                id: s.id.clone(),
                map_id,
                lat: s.lat,
                lng: s.lng,
                name: s.name.clone(),
                floor_id: s.floor_id.clone(),
                floor_name: if s.floor_name.is_empty() {
                    None
                } else {
                    Some(s.floor_name.clone())
                },
                is_underground: s.is_underground,
                image_url: s.img_url.clone(),
                description: s.note.clone(),
                label_id: if s.label_id > 0 {
                    Some(s.label_id as i64)
                } else {
                    None
                },
                stop_kind: Some(s.kind.as_str().to_owned()),
                route_section_index: Some(sec_idx),
                route_section_total: Some(total_secs),
                route_section_name: Some(sec.name.clone()),
                guide_pin_id: s.guide_pin_id.clone(),
                video_url: s.video_url.clone(),
                ..Default::default()
            };
            pin.normalize();
            if let Some(existing) = self.pins_by_id.get(&pin.id) {
                if pin.floor_id.is_none() {
                    pin.floor_id = existing.floor_id.clone();
                }
                if pin.floor_name.is_none() {
                    pin.floor_name = existing.floor_name.clone();
                }
                if pin.image_url.is_empty() {
                    pin.image_url = existing.image_url.clone();
                }
                if pin.description.is_empty() {
                    pin.description = existing.description.clone();
                }
                if pin.category.is_empty() {
                    pin.category = existing.category.clone();
                }
                if pin.guide_pin_id.is_none() {
                    pin.guide_pin_id = existing.guide_pin_id.clone();
                }
                if pin.video_url.is_empty() {
                    pin.video_url = existing.video_url.clone();
                }
            }
            let pid = pin.id.clone();
            if !self.pins_by_id.contains_key(&pid) {
                self.pin_order.push(pid.clone());
            }
            self.pins_by_id.insert(pid.clone(), pin);
            if seen.insert(pid.clone()) {
                queue_ids.push(pid);
            }
        }

        self.active_section_idx = sec_idx;
        if let Some(first_id) = queue_ids.first()
            && let Some(first_pin) = self.pins_by_id.get(first_id)
        {
            self.active_space = Some(first_pin.space_key());
        }
        self.user_locked_id = None;
        self.install_route_queue(queue_ids);
        self.bump_pins();
    }

    /// Attaches resolved numeric HoYoLAB `guide_pin_id`s onto active route stops and cached pins
    /// without mutating `stop.id` or overwriting existing IDs.
    pub fn update_route_guide_pins(&mut self, updates: &HashMap<String, String>) -> usize {
        if updates.is_empty() {
            return 0;
        }
        let mut clean_updates: HashMap<&str, String> = HashMap::new();
        for (sid, raw_gid) in updates {
            if let Some(gid) = crate::route_doc::sanitize_guide_pin_id(Some(raw_gid)) {
                clean_updates.insert(sid.as_str(), gid);
            }
        }
        if clean_updates.is_empty() {
            return 0;
        }

        let mut updated_ids: HashSet<String> = HashSet::new();
        if let Some(ref mut doc) = self.active_route {
            for sec in &mut doc.sections {
                for stop in &mut sec.stops {
                    if stop.guide_pin_id.is_none()
                        && let Some(gid) = clean_updates.get(stop.id.as_str())
                    {
                        stop.guide_pin_id = Some(gid.clone());
                        updated_ids.insert(stop.id.clone());
                    }
                }
            }
        }
        for (&sid, gid) in &clean_updates {
            if let Some(pin) = self.pins_by_id.get_mut(sid)
                && pin.guide_pin_id.is_none()
            {
                pin.guide_pin_id = Some(gid.clone());
                updated_ids.insert(sid.to_owned());
            }
        }
        if let Some(ref mut locked) = self.target_lock_pin
            && locked.guide_pin_id.is_none()
            && let Some(gid) = clean_updates.get(locked.id.as_str())
        {
            locked.guide_pin_id = Some(gid.clone());
            updated_ids.insert(locked.id.clone());
        }
        if !updated_ids.is_empty() {
            self.bump_pins();
        }
        updated_ids.len()
    }

    /// Returns nearby non-route `appsample:*` pins compatible with `pin`'s map and floor,
    /// sorted by `(same_layer_rank, distance)`.
    pub fn nearby_appsample_candidates(
        &self,
        pin: &NavPin,
        max_radius_m: f64,
    ) -> Vec<(String, String, String)> {
        if !max_radius_m.is_finite() || max_radius_m <= 0.0 {
            return Vec::new();
        }
        let mut matches: Vec<(u8, f64, &NavPin)> = self
            .pins_by_id
            .values()
            .filter(|cand| {
                if cand.stop_kind.is_some()
                    || !cand.id.starts_with("appsample:")
                    || cand.map_id != pin.map_id
                {
                    return false;
                }
                if let (Some(pf), Some(cf)) = (pin.floor_id.as_deref(), cand.floor_id.as_deref())
                    && pf != cf
                {
                    return false;
                }
                let dist = (cand.lat - pin.lat).hypot(cand.lng - pin.lng);
                dist.is_finite() && dist <= max_radius_m
            })
            .map(|cand| {
                let same_layer_rank = if cand.is_underground == pin.is_underground {
                    0u8
                } else {
                    1u8
                };
                let dist = (cand.lat - pin.lat).hypot(cand.lng - pin.lng);
                (same_layer_rank, dist, cand)
            })
            .collect();
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        matches
            .into_iter()
            .map(|(_, _, cand)| {
                (
                    cand.id.clone(),
                    cand.description.clone(),
                    cand.image_url.clone(),
                )
            })
            .collect()
    }

    /// Evaluates continuous minimap coordinates against the active RouteDocument:
    /// 1. Snaps out-of-order to another uncompleted section when the player teleports directly there.
    /// 2. Auto-passes `teleport` (<= 55u) and `waypoint` (<= 22u, checking `floor_id` when both
    ///    player and waypoint floors are known) stops in order without manual marking.
    /// 3. Keeps `collectible` stops strictly manual (`Alt + K`).
    pub fn advance_route_on_position(
        &mut self,
        player_map_id: i32,
        player_lat: f64,
        player_lng: f64,
    ) -> Option<RouteAdvanceEvent> {
        let tracked_floor = self
            .last_player_floor
            .as_ref()
            .filter(|(mid, _)| *mid == player_map_id)
            .and_then(|(_, fid)| fid.clone());
        self.advance_route_on_position_on_floor(
            player_map_id,
            player_lat,
            player_lng,
            tracked_floor.as_deref(),
        )
    }

    /// Floor-aware variant of [`Self::advance_route_on_position`].
    pub fn advance_route_on_position_on_floor(
        &mut self,
        player_map_id: i32,
        player_lat: f64,
        player_lng: f64,
        player_floor_id: Option<&str>,
    ) -> Option<RouteAdvanceEvent> {
        if !player_lat.is_finite() || !player_lng.is_finite() {
            return None;
        }
        let prev_route_pos = self.last_route_player_pos;
        self.last_route_player_pos = Some((player_map_id, player_lat, player_lng));
        if self.target_lock_pin.is_some() {
            return None;
        }
        let doc = self.active_route.as_ref()?;
        if doc.map_id != player_map_id || doc.sections.is_empty() {
            return None;
        }
        if self.manual_section_pending_anchor {
            self.manual_section_anchor = Some((player_map_id, player_lat, player_lng));
            self.manual_section_pending_anchor = false;
        }

        let jump_dist = prev_route_pos
            .filter(|(m, _, _)| *m == player_map_id)
            .map(|(_, plat, plng)| (player_lat - plat).hypot(player_lng - plng))
            .unwrap_or(0.0);

        let cur_idx = self.active_section_idx.min(doc.sections.len() - 1);
        let best_other_sec = {
            let mut best: Option<(usize, f64)> = None;
            for (idx, sec) in doc.sections.iter().enumerate() {
                if idx == cur_idx || sec.disabled {
                    continue;
                }
                let has_uncollected = sec.stops.iter().any(|s| {
                    s.kind == RouteStopKind::Collectible
                        && !is_excluded_in(
                            &self.collected_ids,
                            &self.skipped_ids,
                            &self.blacklisted_ids,
                            &s.id,
                        )
                });
                if !has_uncollected {
                    continue;
                }
                let mut d_min = sec
                    .anchor_teleport
                    .as_ref()
                    .map(|a| (a.lat - player_lat).hypot(a.lng - player_lng))
                    .unwrap_or(f64::INFINITY);
                for s in &sec.stops {
                    if !is_excluded_in(
                        &self.collected_ids,
                        &self.skipped_ids,
                        &self.blacklisted_ids,
                        &s.id,
                    ) {
                        d_min = d_min.min((s.lat - player_lat).hypot(s.lng - player_lng));
                    }
                }
                if d_min <= 65.0 && best.is_none_or(|(_, bd)| d_min < bd) {
                    best = Some((idx, d_min));
                }
            }
            best
        };

        let mut allow_out_of_order_snap = true;
        if let Some((anchor_map, anchor_lat, anchor_lng)) = self.manual_section_anchor {
            if anchor_map != player_map_id {
                self.manual_section_anchor = None;
            } else {
                let anchor_dist = (player_lat - anchor_lat).hypot(player_lng - anchor_lng);
                let teleport_jump = jump_dist > 200.0;
                let walked_to_other_section = anchor_dist > 180.0 && best_other_sec.is_some();
                if teleport_jump || walked_to_other_section {
                    self.manual_section_anchor = None;
                } else {
                    allow_out_of_order_snap = false;
                }
            }
        }

        let cur_sec = &doc.sections[cur_idx];
        let min_dist_cur = {
            let mut best = f64::INFINITY;
            if let Some(ref anchor) = cur_sec.anchor_teleport {
                best = best.min((anchor.lat - player_lat).hypot(anchor.lng - player_lng));
            }
            for s in &cur_sec.stops {
                if !self.is_route_stop_done(&s.id) {
                    best = best.min((s.lat - player_lat).hypot(s.lng - player_lng));
                }
            }
            best
        };

        let mut snapped_from: Option<usize> = None;
        if allow_out_of_order_snap
            && min_dist_cur > 300.0
            && let Some((next_idx, _)) = best_other_sec
        {
            self.install_active_route_section(next_idx);
            snapped_from = Some(cur_idx);
        }

        let auto_farm_eligible = self.auto_pass_farm_collectibles
            && self
                .active_route
                .as_ref()
                .is_some_and(Self::is_repeatable_farm_route);
        let norm_p_floor = norm_floor_id(player_floor_id);
        let mut passed_stop_id =
            self.catch_up_route_nav_stops((player_lat, player_lng), norm_p_floor.as_deref());
        let mut passed_kind = passed_stop_id.is_some().then_some(RouteStopKind::Waypoint);
        for _ in 0..4 {
            let cur_pin = self.current_target().cloned();
            let Some(pin) = cur_pin else {
                break;
            };
            let threshold = match pin.stop_kind.as_deref() {
                Some("teleport") => 55.0,
                Some("waypoint") => 22.0,
                Some("collectible") if auto_farm_eligible => 5.0,
                _ => break,
            };
            if matches!(pin.stop_kind.as_deref(), Some("waypoint" | "collectible"))
                && let (Some(pf), Some(wf)) = (
                    norm_p_floor.as_deref(),
                    pin.floor_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                )
                && pf != wf
            {
                break;
            }
            let dist = (pin.lat - player_lat).hypot(pin.lng - player_lng);
            if dist > threshold {
                break;
            }
            let kind = match pin.stop_kind.as_deref() {
                Some("teleport") => {
                    self.passed_waypoint_ids
                        .insert((self.active_section_idx, pin.id.clone()));
                    RouteStopKind::Teleport
                }
                Some("collectible") => {
                    let prev_route_idx = Some(self.route_index);
                    let prev_sec_idx = Some(self.active_section_idx);
                    let space_key = pin.space_key();
                    if self.insert_collected_id_bounded(&pin.id) {
                        self.mark_local_only_collected(&pin.id);
                    }
                    let pin_id = pin.id.clone();
                    let pin_for_hist = pin.clone();
                    self.push_history_entry(
                        HistoryEntry {
                            action: HistoryAction::Collected,
                            pin_id,
                            space_key,
                            prev_override_id: self.pinned_override_id.clone(),
                            prev_route_index: prev_route_idx,
                            prev_section_index: prev_sec_idx,
                        },
                        pin_for_hist,
                    );
                    RouteStopKind::Collectible
                }
                _ => {
                    self.passed_waypoint_ids
                        .insert((self.active_section_idx, pin.id.clone()));
                    RouteStopKind::Waypoint
                }
            };
            passed_stop_id = Some(pin.id.clone());
            passed_kind = Some(kind);
            if let Some(ref rq) = self.route_queue
                && self.route_index < rq.len()
                && rq[self.route_index] == pin.id
            {
                self.route_index = rq.len().min(self.route_index + 1);
            }
            let _ = self.sync_route_index_forward();
        }

        if snapped_from.is_none() && passed_stop_id.is_none() {
            return None;
        }
        if passed_stop_id.is_some() {
            self.bump_excluded();
        }
        if passed_kind == Some(RouteStopKind::Collectible) {
            self.sync_section_completion_timestamps_now();
        }
        let next_name = self
            .current_target()
            .map(NavPin::display_name)
            .unwrap_or_default();
        Some(RouteAdvanceEvent {
            section_index: self.active_section_idx,
            passed_stop_id,
            passed_kind,
            snapped_from_section: snapped_from,
            next_target_name: next_name,
        })
    }

    /// Undone collectible the player stands at out of order, if still valid.
    fn route_near_stop(&self) -> Option<&NavPin> {
        let id = self.route_near_stop_id.as_deref()?;
        if self.is_route_stop_done(id) {
            return None;
        }
        self.pins_by_id.get(id)
    }

    /// Queue index of the stop guidance shows: the stop under the player, else the current one.
    fn shown_route_index(&self) -> usize {
        self.route_near_stop()
            .and_then(|near| self.route_queue.as_ref()?.iter().position(|id| *id == near.id))
            .unwrap_or(self.route_index)
    }

    /// The player deliberately moved guidance off `left_id`: do not snap back to it while they
    /// still stand next to it.
    fn leave_route_stop(&mut self, left_id: String) {
        self.route_near_stop_id = None;
        self.auto_detour_dismissed.insert(left_id);
    }

    /// Refreshes [`RouteApproach`] for the stop at `route_index`.
    fn update_route_approach(&mut self, pos: (f64, f64)) -> Option<RouteApproach> {
        let cur = self.sync_route_index_forward()?;
        let dist = (cur.lat - pos.0).hypot(cur.lng - pos.1);
        let (section_idx, route_index) = (self.active_section_idx, self.route_index);
        let approach = match self.route_approach {
            // A teleport is not walking: start over from where the player lands.
            Some(mut a)
                if a.section_idx == section_idx
                    && a.route_index == route_index
                    && (a.last_pos.0 - pos.0).hypot(a.last_pos.1 - pos.1) <= TELEPORT_JUMP_M =>
            {
                a.min_dist = a.min_dist.min(dist);
                a.last_pos = pos;
                a
            }
            _ => RouteApproach {
                section_idx,
                route_index,
                start_pos: pos,
                start_dist: dist,
                min_dist: dist,
                last_pos: pos,
            },
        };
        self.route_approach = Some(approach);
        Some(approach)
    }

    /// Passes nav-only stops the player has already left behind, so a cut corner never leaves
    /// guidance pointing backwards. Stops are passed when the player walks up to a later stop, or
    /// goes by the current waypoint at a distance and heads on toward the next stop. Never passes
    /// an uncollected collectible. Returns the last stop passed.
    fn catch_up_route_nav_stops(
        &mut self,
        pos: (f64, f64),
        player_floor: Option<&str>,
    ) -> Option<String> {
        let mut last_passed: Option<String> = None;
        loop {
            let Some(approach) = self.update_route_approach(pos) else {
                return last_passed;
            };
            let rq = self.route_queue.as_ref()?;
            let dist_to = |pin: &NavPin| (pin.lat - pos.0).hypot(pin.lng - pos.1);
            let floor_ok = |pin: &NavPin| {
                let pin_floor = pin.floor_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                player_floor.is_none() || pin_floor.is_none() || player_floor == pin_floor
            };

            // The nav-only stops from the current one on, up to the next undone collectible.
            let mut skipped: Vec<&str> = Vec::new();
            let mut next: Option<&NavPin> = None;
            let mut reached = 0usize;
            for id in &rq[self.route_index..] {
                if self.is_route_stop_done(id) {
                    continue;
                }
                let Some(pin) = self.pins_by_id.get(id) else {
                    break;
                };
                let nav_only = self.is_route_nav_only_pin(id);
                if !skipped.is_empty() {
                    next = next.or(Some(pin));
                    let radius = if nav_only {
                        ROUTE_CATCH_UP_WAYPOINT_M
                    } else {
                        ROUTE_CATCH_UP_COLLECTIBLE_M
                    };
                    let d = dist_to(pin);
                    if d <= radius && floor_ok(pin) && approach.walked_up_to(pin, d) {
                        reached = skipped.len();
                    }
                }
                if !nav_only {
                    break;
                }
                skipped.push(id);
            }

            if reached == 0
                && let Some(cur) = skipped.first().and_then(|id| self.pins_by_id.get(*id))
                && cur.stop_kind.as_deref() == Some("waypoint")
                && let Some(next) = next
                && floor_ok(cur)
                && approach.min_dist <= ROUTE_PASS_WIDE_M
                && approach.start_dist - approach.min_dist >= ROUTE_APPROACH_M
                && dist_to(cur) - approach.min_dist >= ROUTE_PASS_LEAVE_M
                && dist_to(next) < (next.lat - cur.lat).hypot(next.lng - cur.lng)
            {
                reached = 1;
            }
            if reached == 0 {
                return last_passed;
            }
            let passed: Vec<String> = skipped[..reached].iter().map(|id| (*id).to_owned()).collect();
            for id in passed {
                self.passed_waypoint_ids
                    .insert((self.active_section_idx, id.clone()));
                last_passed = Some(id);
            }
        }
    }

    /// Tracks the undone collectible of the active section the player stands at when it is not
    /// the route's current stop, so `Alt+F` marks the spot under the player.
    fn update_route_near_stop(&mut self, space_key: &SpaceKey, pos: (f64, f64)) {
        if self.route_queue.is_none() || self.target_lock_pin.is_some() {
            self.route_near_stop_id = None;
            return;
        }
        self.forget_left_dismissals(space_key, pos);
        let dist_to = |pin: &NavPin| (pin.lat - pos.0).hypot(pin.lng - pos.1);
        let near = self.update_route_approach(pos).and_then(|approach| {
            let rq = self.route_queue.as_ref()?;
            let cur_id = rq.get(self.route_index)?;
            let cur_dist = dist_to(self.pins_by_id.get(cur_id)?);
            let keep_id = self.route_near_stop_id.as_deref();
            rq.iter()
                .filter_map(|id| self.pins_by_id.get(id))
                .map(|pin| (dist_to(pin), pin))
                // Distance first: it is cheap and rules out nearly every stop.
                .filter(|(d, pin)| *d <= AUTO_DETOUR_EXIT_M && pin.id != *cur_id)
                .filter(|(_, pin)| {
                    !self.auto_detour_dismissed.contains(&pin.id)
                        && !self.is_route_nav_only_pin(&pin.id)
                        && !self.is_route_stop_done(&pin.id)
                })
                .filter(|(d, pin)| {
                    let (enter, margin) = if keep_id == Some(pin.id.as_str()) {
                        (AUTO_DETOUR_EXIT_M, 0.0)
                    } else {
                        (PROXIMITY_TAKEOVER_M, PROXIMITY_TAKEOVER_MARGIN_M)
                    };
                    *d <= enter
                        && cur_dist > d + margin
                        && is_same_floor_for_space(pin, space_key)
                        && (margin == 0.0 || approach.walked_up_to(pin, *d))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, pin)| pin.id.clone())
        });
        if near != self.route_near_stop_id {
            self.route_near_stop_id = near;
            self.bump_state();
        }
    }

    pub fn check_and_advance_completed_section(&mut self) -> Option<SectionCompletedEvent> {
        let doc = self.active_route.as_ref()?;
        if doc.sections.is_empty() {
            return None;
        }
        let cur_idx = self.active_section_idx.min(doc.sections.len() - 1);
        let cur_sec = &doc.sections[cur_idx];
        let cur_collectibles = cur_sec.collectible_count();
        if cur_collectibles == 0 {
            return None;
        }
        let cur_remaining = cur_sec
            .stops
            .iter()
            .filter(|s| {
                s.kind == RouteStopKind::Collectible
                    && !is_excluded_in(
                        &self.collected_ids,
                        &self.skipped_ids,
                        &self.blacklisted_ids,
                        &s.id,
                    )
            })
            .count();
        if cur_remaining > 0 {
            return None;
        }

        let finished_name = cur_sec.name.clone();
        let total = doc.sections.len();
        let mut next_idx_opt: Option<usize> = None;
        for offset in 1..total {
            let cand_idx = (cur_idx + offset) % total;
            let cand_sec = &doc.sections[cand_idx];
            if cand_sec.disabled {
                continue;
            }
            if cand_sec.stops.iter().any(|s| {
                s.kind == RouteStopKind::Collectible
                    && !is_excluded_in(
                        &self.collected_ids,
                        &self.skipped_ids,
                        &self.blacklisted_ids,
                        &s.id,
                    )
            }) {
                next_idx_opt = Some(cand_idx);
                break;
            }
        }

        if let Some(next_idx) = next_idx_opt {
            let next_name = doc.sections[next_idx].name.clone();
            let doc_map_id = doc.map_id;
            let anchor = self
                .last_route_player_pos
                .filter(|(m, _, _)| *m == doc_map_id)
                .or_else(|| {
                    self.last_pos_by_space
                        .iter()
                        .find(|(sp, _)| sp.map_id == doc_map_id)
                        .map(|(sp, &(lat, lng))| (sp.map_id, lat, lng))
                });
            self.manual_section_anchor = anchor;
            self.manual_section_pending_anchor = anchor.is_none();
            self.install_active_route_section(next_idx);
            Some(SectionCompletedEvent {
                finished_section_index: cur_idx,
                finished_section_name: finished_name,
                next_section_index: Some(next_idx),
                next_section_name: Some(next_name),
                route_completed: false,
            })
        } else {
            Some(SectionCompletedEvent {
                finished_section_index: cur_idx,
                finished_section_name: finished_name,
                next_section_index: None,
                next_section_name: None,
                route_completed: true,
            })
        }
    }

    fn section_overview_points(sec: &crate::route_doc::RouteSection) -> Vec<[f64; 2]> {
        const MAX_OVERVIEW_PTS: usize = 64;
        let mut pts: Vec<[f64; 2]> = Vec::new();
        let mut push_unique = |lat: f64, lng: f64| {
            if !lat.is_finite() || !lng.is_finite() {
                return;
            }
            if let Some(last) = pts.last()
                && (lat - last[0]).hypot(lng - last[1]) < 1.0
            {
                return;
            }
            pts.push([lat, lng]);
        };
        if let Some(ref anchor) = sec.anchor_teleport {
            push_unique(anchor.lat, anchor.lng);
        }
        for s in &sec.stops {
            push_unique(s.lat, s.lng);
        }
        if pts.len() <= MAX_OVERVIEW_PTS {
            return pts;
        }
        let last_idx = pts.len() - 1;
        (0..MAX_OVERVIEW_PTS)
            .map(|i| pts[i * last_idx / (MAX_OVERVIEW_PTS - 1)])
            .collect()
    }

    pub fn route_status_json(&self) -> Value {
        let Some(doc) = self.active_route.as_ref() else {
            return json!({ "active": false });
        };
        let sec_idx = self.active_section_idx.min(doc.sections.len().saturating_sub(1));
        let enabled_section_count = doc.sections.iter().filter(|s| !s.disabled).count();
        let mut route_done = 0usize;
        let mut route_total = 0usize;
        let sections_summary: Vec<Value> = doc
            .sections
            .iter()
            .enumerate()
            .map(|(i, sec)| {
                let sec_total = sec.collectible_count();
                let sec_done = sec
                    .stops
                    .iter()
                    .filter(|s| s.kind == RouteStopKind::Collectible && self.is_excluded(&s.id))
                    .count();
                if !sec.disabled || enabled_section_count == 0 {
                    route_done += sec_done;
                    route_total += sec_total;
                }
                json!({
                    "index": i,
                    "name": sec.name,
                    "color": sec.color,
                    "done": sec_done,
                    "total": sec_total,
                    "enabled": !sec.disabled,
                    "area_id": sec.area_id,
                    "area_name": sec.area_name,
                    "anchor_teleport": sec.anchor_teleport,
                    "points": Self::section_overview_points(sec),
                    "last_completed_at_ms": self.section_completed_at_ms.get(&i).copied(),
                })
            })
            .collect();

        let cur_sec = doc.sections.get(sec_idx);
        let section_done = cur_sec
            .map(|sec| {
                sec.stops
                    .iter()
                    .filter(|s| s.kind == RouteStopKind::Collectible && self.is_excluded(&s.id))
                    .count()
            })
            .unwrap_or(0);
        let section_total = cur_sec.map(|s| s.collectible_count()).unwrap_or(0);
        let active_stops: Vec<Value> = cur_sec
            .map(|sec| {
                sec.stops
                    .iter()
                    .enumerate()
                    .map(|(idx, s)| {
                        json!({
                            "index": idx,
                            "id": s.id,
                            "kind": s.kind.as_str(),
                            "lat": s.lat,
                            "lng": s.lng,
                            "label_id": s.label_id,
                            "floor_id": s.floor_id,
                            "floor_name": s.floor_name,
                            "is_underground": s.is_underground,
                            "name": s.name,
                            "collected": self.is_route_stop_done(&s.id),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let next_section_start = if doc.source.provider.eq_ignore_ascii_case("appsample")
            && let Some(next_first) = doc.sections.get(sec_idx + 1).and_then(|s| s.stops.first())
        {
            Some(json!({
                "id": next_first.id,
                "lat": next_first.lat,
                "lng": next_first.lng,
                "collected": self.is_route_stop_done_in_section(sec_idx + 1, &next_first.id),
            }))
        } else {
            None
        };

        json!({
            "active": true,
            "title": doc.title,
            "description": doc.description,
            "map_id": doc.map_id,
            "map_name": doc.map_name,
            "provider": doc.source.provider,
            "path_id": doc.source.path_id,
            "share_url": doc.source.share_url,
            "active_section": sec_idx,
            "section_count": doc.sections.len(),
            "enabled_section_count": enabled_section_count,
            "section_name": cur_sec.map(|s| s.name.as_str()).unwrap_or(""),
            "section_area_id": cur_sec.and_then(|s| s.area_id),
            "section_area_name": cur_sec.and_then(|s| s.area_name.as_deref()),
            "section_color": cur_sec.map(|s| s.color.as_str()).unwrap_or("#38bdf8"),
            "section_done": section_done,
            "section_total": section_total,
            "route_done": route_done,
            "route_total": route_total,
            "auto_pass_farm": self.auto_pass_farm_collectibles,
            "auto_detour_nearby": self.auto_detour_nearby,
            "is_repeatable_farm": Self::is_repeatable_farm_route(doc),
            "respawn_hours": infer_respawn_hours(
                doc.source.path_id.as_deref().unwrap_or(""),
                &doc.title,
                Self::is_repeatable_farm_route(doc),
            ),
            "anchor_teleport": cur_sec.and_then(|s| s.anchor_teleport.as_ref()),
            "next_section_start": next_section_start,
            "active_edges": cur_sec.map(|s| &s.edges),
            "active_stops": active_stops,
            "sections_summary": sections_summary,
        })
    }

    pub fn is_route_mode(&self) -> bool {
        self.active_route.is_some() || self.route_queue.as_ref().is_some_and(|q| !q.is_empty())
    }

    fn is_route_nav_only_pin(&self, pid: &str) -> bool {
        self.pins_by_id
            .get(pid)
            .is_some_and(|p| matches!(p.stop_kind.as_deref(), Some("waypoint" | "teleport")))
    }

    pub fn upcoming_collectible_for_nav_only_stop(&self, stop_id: &str) -> Option<NavPin> {
        if !self.is_route_nav_only_pin(stop_id) {
            return None;
        }
        let has_authored_guide = if let Some(stop) = self
            .active_route
            .as_ref()
            .and_then(|doc| doc.sections.get(self.active_section_idx))
            .and_then(|sec| sec.stops.iter().find(|s| s.id == stop_id))
        {
            !stop.img_url.trim().is_empty()
                || !stop.note.trim().is_empty()
                || stop.guide_pin_id.is_some()
        } else {
            self.pins_by_id.get(stop_id).is_some_and(|p| {
                !p.image_url.is_empty() || !p.description.is_empty() || p.guide_pin_id.is_some()
            })
        };
        if has_authored_guide {
            return None;
        }
        let rq = self.route_queue.as_ref()?;
        let cur_idx = rq.iter().position(|id| id == stop_id)?;
        ((cur_idx + 1)..rq.len()).chain(0..cur_idx).find_map(|idx| {
            let pid = &rq[idx];
            (!self.is_route_stop_done(pid) && !self.is_route_nav_only_pin(pid))
                .then(|| self.pins_by_id.get(pid).cloned())
                .flatten()
        })
    }

    pub fn route_progress(&self) -> Option<(usize, usize)> {
        let rq = self.route_queue.as_ref()?;
        if rq.is_empty() {
            return None;
        }
        let route_index = self.shown_route_index();
        let collectible_indices: Vec<usize> = rq
            .iter()
            .enumerate()
            .filter_map(|(idx, pid)| (!self.is_route_nav_only_pin(pid)).then_some(idx))
            .collect();
        if collectible_indices.is_empty() {
            let total = rq.len();
            return if route_index >= total {
                Some((total, total))
            } else {
                Some((route_index + 1, total))
            };
        }
        let total_c = collectible_indices.len();
        if route_index >= rq.len() {
            return Some((total_c, total_c));
        }
        if let Some(pos) = collectible_indices
            .iter()
            .position(|&idx| idx >= route_index)
        {
            Some((pos + 1, total_c))
        } else {
            Some((total_c, total_c))
        }
    }

    fn nearest_of_refs<'a>(
        candidates: &[&'a NavPin],
        pos: Option<(f64, f64)>,
        view_heading_deg: Option<f64>,
    ) -> Option<&'a NavPin> {
        let (plat, plng) = pos?;
        candidates
            .iter()
            .copied()
            .min_by_key(|p| pin_rank_key_ref(p, plat, plng, view_heading_deg))
    }

    fn sync_route_index_forward(&mut self) -> Option<NavPin> {
        let rq = self.route_queue.as_ref()?;
        if rq.is_empty() {
            return None;
        }
        let start = self.route_index.min(rq.len());
        for (idx, pid) in rq.iter().enumerate().skip(start) {
            if !self.is_route_stop_done(pid)
                && let Some(pin) = self.pins_by_id.get(pid)
            {
                self.route_index = idx;
                return Some(pin.clone());
            }
        }
        for (idx, pid) in rq.iter().enumerate().take(start) {
            if !self.is_route_stop_done(pid)
                && let Some(pin) = self.pins_by_id.get(pid)
            {
                self.route_index = idx;
                return Some(pin.clone());
            }
        }
        self.route_index = rq.len();
        None
    }

    fn resolve_target(
        &mut self,
        space_key: &SpaceKey,
        player_pos: Option<(f64, f64)>,
        view_heading_deg: Option<f64>,
    ) -> Option<NavPin> {
        if let Some(locked_id) = self.target_lock_pin.as_ref().map(|p| p.id.clone()) {
            let locked = self
                .pins_by_id
                .get(&locked_id)
                .cloned()
                .or_else(|| self.target_lock_pin.clone())?;
            if locked.map_id == space_key.map_id {
                self.selected_by_space
                    .insert(space_key.clone(), locked.id.clone());
            }
            return Some(locked);
        }

        if self.route_queue.is_some() {
            if let Some(near) = self.route_near_stop().filter(|p| p.map_id == space_key.map_id) {
                return Some(near.clone());
            }
            if self.auto_detour_nearby
                && let Some(ref det_id) = self.auto_detour_pin_id
                && !self.is_excluded(det_id)
                && let Some(det_pin) = self.pins_by_id.get(det_id).cloned()
                && det_pin.map_id == space_key.map_id
            {
                return Some(det_pin);
            }
            let pin = self.sync_route_index_forward();
            if let Some(ref p) = pin {
                self.selected_by_space
                    .insert(space_key.clone(), p.id.clone());
            } else {
                self.selected_by_space.remove(space_key);
            }
            return pin;
        }

        if self.route_queue.is_none()
            && self.has_focus_filter()
            && self.auto_detour_nearby
            && let Some(ref det_id) = self.auto_detour_pin_id
            && !self.is_excluded(det_id)
            && let Some(det_pin) = self.pins_by_id.get(det_id).cloned()
            && det_pin.map_id == space_key.map_id
        {
            return Some(det_pin);
        }

        if let Some(ref ov_id) = self.pinned_override_id.clone() {
            if let Some(override_pin) = self.pins_by_id.get(ov_id).cloned()
                && !self.is_excluded(&override_pin.id)
                && override_pin.map_id == space_key.map_id
                && pin_matches_focus_keys(override_pin.label_id, &override_pin.category, &self.focus_keys)
            {
                self.selected_by_space
                    .insert(space_key.clone(), override_pin.id.clone());
                return Some(override_pin);
            }
            self.pinned_override_id = None;
        }

        let cache_key = (
            self.pins_generation,
            self.excluded_generation,
            self.focus_generation,
            self.collected_ids.len(),
            self.skipped_ids.len(),
            self.blacklisted_ids.len(),
        );
        if self.resolved_cache_key.get(space_key) == Some(&cache_key)
            && self.orders.contains_key(space_key)
            && let Some(selected_id) = self.selected_by_space.get(space_key)
            && !self.is_excluded(selected_id)
            && let Some(pin) = self.pins_by_id.get(selected_id)
            && pin_matches_focus_keys(pin.label_id, &pin.category, &self.focus_keys)
        {
            return Some(pin.clone());
        }

        let pos = player_pos.or_else(|| self.last_pos_by_space.get(space_key).copied());
        let heading =
            view_heading_deg.or_else(|| self.last_heading_by_space.get(space_key).copied());
        let eligible = eligible_for_space_in(
            &self.pin_order,
            &self.pins_by_id,
            &self.collected_ids,
            &self.skipped_ids,
            &self.blacklisted_ids,
            space_key,
            &self.focus_keys,
        );
        if eligible.is_empty() {
            self.orders.remove(space_key);
            self.selected_by_space.remove(space_key);
            self.resolved_cache_key.remove(space_key);
            return None;
        }

        let mut by_id: HashMap<&str, &NavPin> = HashMap::with_capacity(eligible.len());
        for &p in &eligible {
            by_id.insert(p.id.as_str(), p);
        }

        let chosen_id: String = {
            let need_rebuild = !self
                .orders
                .get(space_key)
                .is_some_and(|ord| ord.iter().any(|pid| by_id.contains_key(pid.as_str())));
            if need_rebuild {
                let mut sorted_pins = eligible;
                if let Some((plat, plng)) = pos {
                    sorted_pins.sort_by_key(|p| pin_rank_key_ref(p, plat, plng, heading));
                }
                let new_order: Vec<String> = sorted_pins.iter().map(|p| p.id.clone()).collect();
                let first_id = new_order[0].clone();
                let selected = self
                    .selected_by_space
                    .get(space_key)
                    .filter(|sid| by_id.contains_key(sid.as_str()))
                    .cloned()
                    .unwrap_or_else(|| {
                        Self::nearest_of_refs(&sorted_pins, pos, heading)
                            .map(|p| p.id.clone())
                            .unwrap_or(first_id)
                    });
                self.orders.insert(space_key.clone(), new_order);
                selected
            } else {
                let mut order = self.orders.get(space_key).cloned().unwrap_or_default();
                let existing: HashSet<&str> = order
                    .iter()
                    .filter(|pid| by_id.contains_key(pid.as_str()))
                    .map(String::as_str)
                    .collect();
                let mut extras: Vec<&NavPin> = eligible
                    .iter()
                    .copied()
                    .filter(|p| !existing.contains(p.id.as_str()))
                    .collect();
                if !extras.is_empty() {
                    if let Some((plat, plng)) = pos {
                        extras.sort_by_key(|p| pin_rank_key_ref(p, plat, plng, heading));
                    }
                    let mut rebuilt: Vec<String> = Vec::with_capacity(existing.len() + extras.len());
                    for pid in &order {
                        if by_id.contains_key(pid.as_str()) {
                            rebuilt.push(pid.clone());
                        }
                    }
                    for p in &extras {
                        rebuilt.push(p.id.clone());
                    }
                    order = rebuilt;
                    self.orders.insert(space_key.clone(), order.clone());
                }
                if let Some(selected_id) = self.selected_by_space.get(space_key)
                    && by_id.contains_key(selected_id.as_str())
                {
                    selected_id.clone()
                } else {
                    Self::nearest_of_refs(&eligible, pos, heading)
                        .map(|p| p.id.clone())
                        .or_else(|| order.iter().find(|pid| by_id.contains_key(pid.as_str())).cloned())
                        .unwrap_or_else(|| eligible[0].id.clone())
                }
            }
        };

        let chosen = self.pins_by_id.get(&chosen_id).cloned()?;
        self.selected_by_space.insert(space_key.clone(), chosen_id);
        self.resolved_cache_key.insert(space_key.clone(), cache_key);
        Some(chosen)
    }

    pub fn current_target_peek(&self) -> Option<&NavPin> {
        if let Some(ref locked) = self.target_lock_pin {
            return self.pins_by_id.get(&locked.id).or(Some(locked));
        }
        if self.route_queue.is_some()
            && let Some(near) = self.route_near_stop()
        {
            return Some(near);
        }
        if self.route_queue.is_some()
            && self.auto_detour_nearby
            && let Some(ref det_id) = self.auto_detour_pin_id
            && !self.is_excluded(det_id)
            && let Some(pin) = self.pins_by_id.get(det_id)
        {
            return Some(pin);
        }
        if let Some(ref rq) = self.route_queue {
            for pid in rq.iter().skip(self.route_index) {
                if !self.is_route_stop_done(pid)
                    && let Some(pin) = self.pins_by_id.get(pid)
                {
                    return Some(pin);
                }
            }
            return None;
        }
        if self.has_focus_filter()
            && self.auto_detour_nearby
            && let Some(ref det_id) = self.auto_detour_pin_id
            && !self.is_excluded(det_id)
            && let Some(pin) = self.pins_by_id.get(det_id)
        {
            return Some(pin);
        }
        if let Some(ref ov_id) = self.pinned_override_id
            && !self.is_excluded(ov_id)
            && let Some(pin) = self.pins_by_id.get(ov_id)
            && pin_matches_focus_keys(pin.label_id, &pin.category, &self.focus_keys)
        {
            return Some(pin);
        }
        let active = self.active_space.as_ref()?;
        let pid = self.selected_by_space.get(active)?;
        if !self.is_excluded(pid) {
            self.pins_by_id.get(pid)
        } else {
            None
        }
    }

    pub fn current_target(&mut self) -> Option<&NavPin> {
        if let Some(ref locked) = self.target_lock_pin {
            return self.pins_by_id.get(&locked.id).or(Some(locked));
        }
        if self.route_queue.is_some() {
            if let Some(near_id) = self.route_near_stop().map(|p| p.id.clone()) {
                return self.pins_by_id.get(&near_id);
            }
            if self.auto_detour_nearby
                && let Some(ref det_id) = self.auto_detour_pin_id
                && !self.is_excluded(det_id)
                && self.pins_by_id.contains_key(det_id)
            {
                return self.pins_by_id.get(det_id);
            }
            let mut hit_id: Option<String> = None;
            if let Some(ref rq) = self.route_queue
                && self.route_index < rq.len()
            {
                let pid = &rq[self.route_index];
                if !self.is_route_stop_done(pid) && self.pins_by_id.contains_key(pid) {
                    hit_id = Some(pid.clone());
                }
            }
            let target_id = if let Some(id) = hit_id {
                Some(id)
            } else {
                self.sync_route_index_forward().map(|p| p.id)
            };
            return target_id.and_then(|id| self.pins_by_id.get(&id));
        }

        if self.has_focus_filter()
            && self.auto_detour_nearby
            && let Some(ref det_id) = self.auto_detour_pin_id
            && !self.is_excluded(det_id)
            && self.pins_by_id.contains_key(det_id)
        {
            return self.pins_by_id.get(det_id);
        }
        if let Some(ref ov_id) = self.pinned_override_id
            && !self.is_excluded(ov_id)
            && let Some(pin) = self.pins_by_id.get(ov_id)
            && pin_matches_focus_keys(pin.label_id, &pin.category, &self.focus_keys)
        {
            return self.pins_by_id.get(ov_id);
        }

        let active = self.active_space.clone()?;
        if let Some(pid) = self.selected_by_space.get(&active)
            && !self.is_excluded(pid)
            && self.pins_by_id.contains_key(pid)
        {
            let pid_owned = pid.clone();
            return self.pins_by_id.get(&pid_owned);
        }
        let resolved_id = self.resolve_target(&active, None, None).map(|p| p.id)?;
        self.pins_by_id.get(&resolved_id)
    }

    pub fn summary(&self) -> NavigationSummary {
        let mut total = 0usize;
        let mut collected = 0usize;
        let mut skipped = 0usize;
        let mut blacklisted = 0usize;
        let mut remaining = 0usize;

        let mut count_id = |pid: &str| {
            total += 1;
            let is_col = self.collected_ids.contains(pid);
            let is_skip = self.skipped_ids.contains(pid);
            let is_bl = self.blacklisted_ids.contains(pid);
            if is_col {
                collected += 1;
            }
            if is_skip {
                skipped += 1;
            }
            if is_bl {
                blacklisted += 1;
            }
            if !is_col && !is_skip && !is_bl {
                remaining += 1;
            }
        };

        if let Some(ref rq) = self.route_queue {
            if rq.len() > 1 {
                let mut seen: HashSet<&str> = HashSet::with_capacity(rq.len());
                for pid in rq {
                    if self.pins_by_id.contains_key(pid) && seen.insert(pid.as_str()) {
                        count_id(pid);
                    }
                }
            } else {
                for pid in rq {
                    if self.pins_by_id.contains_key(pid) {
                        count_id(pid);
                    }
                }
            }
        } else if let Some(ref active) = self.active_space {
            let map_id = active.map_id;
            for (pid, p) in &self.pins_by_id {
                if p.map_id == map_id {
                    count_id(pid);
                }
            }
        } else {
            for pid in self.pins_by_id.keys() {
                count_id(pid);
            }
        }

        let rp = self.route_progress();
        NavigationSummary {
            total,
            collected,
            remaining,
            session_skipped: skipped,
            blacklisted,
            route_active: self.is_route_mode(),
            route_step: rp.map(|r| r.0),
            route_total: rp.map(|r| r.1),
        }
    }

    pub fn nearby_snapshot(
        &self,
        lat: f64,
        lng: f64,
        map_id: i32,
        limit: usize,
    ) -> Vec<NearbyPinSnapshot> {
        let mut rows: Vec<NearbyPinSnapshot> = self
            .pins()
            .into_iter()
            .filter(|pin| pin.map_id == map_id)
            .map(|pin| {
                let status = if self.collected_ids.contains(&pin.id) {
                    "collected"
                } else if self.skipped_ids.contains(&pin.id) {
                    "skipped"
                } else if self.blacklisted_ids.contains(&pin.id) {
                    "blacklisted"
                } else {
                    "eligible"
                };
                let dist = (pin.lng - lng).hypot(pin.lat - lat);
                NearbyPinSnapshot {
                    id: pin.id.clone(),
                    name: pin.display_name(),
                    category: pin.category.clone(),
                    priority_tier: pin_priority_tier(pin),
                    distance_m: (dist * 10.0).round() / 10.0,
                    floor_id: pin.floor_id.clone(),
                    underground: pin.is_underground,
                    status,
                }
            })
            .collect();
        rows.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m).then_with(|| a.id.cmp(&b.id)));
        rows.truncate(limit);
        rows
    }

    pub fn select_target(&mut self, pin_id: &str) -> Option<&NavPin> {
        if !self.pins_by_id.contains_key(pin_id) || self.is_excluded(pin_id) {
            return None;
        }
        let pin = self.pins_by_id.get(pin_id)?.clone();
        if let Some(ref rq) = self.route_queue {
            let idx = rq.iter().position(|p| p == pin_id)?;
            let left_id = rq.get(self.shown_route_index()).cloned();
            self.route_index = idx;
            if let Some(left_id) = left_id.filter(|id| id != pin_id) {
                self.leave_route_stop(left_id);
            }
            if let Some(ref active) = self.active_space {
                self.selected_by_space
                    .insert(active.clone(), pin_id.to_owned());
                self.resolved_cache_key.remove(active);
            }
            self.bump_state();
            return self.pins_by_id.get(pin_id);
        }

        if self.active_space.is_none() {
            self.active_space = Some(pin.space_key());
        }
        let active = self.active_space.clone()?;
        self.selected_by_space.insert(active.clone(), pin.id.clone());
        self.user_locked_id = Some(pin.id.clone());
        if !is_same_floor_for_space(&pin, &active) {
            self.pinned_override_id = Some(pin.id.clone());
        } else {
            self.pinned_override_id = None;
        }
        self.resolved_cache_key.remove(&active);
        self.bump_state();
        self.pins_by_id.get(pin_id)
    }

    fn cycle(&mut self, offset: isize) -> Option<String> {
        if !self.selection_ready {
            return self.current_target().map(|p| p.id.clone());
        }

        if self.route_queue.is_some() {
            let rq = self.route_queue.as_ref()?;
            let total = rq.len();
            if total == 0 {
                return None;
            }
            if offset == 0 {
                return self.current_target().map(|p| p.id.clone());
            }
            let cur_idx = self.shown_route_index().min(total - 1);
            let left_id = rq[cur_idx].clone();
            let has_undone_collectible = rq.iter().any(|pid| {
                !self.is_route_stop_done(pid)
                    && self.pins_by_id.contains_key(pid)
                    && !self.is_route_nav_only_pin(pid)
            });
            let is_pickable = |pid: &str| -> bool {
                !self.is_route_stop_done(pid)
                    && self.pins_by_id.contains_key(pid)
                    && (!has_undone_collectible || !self.is_route_nav_only_pin(pid))
            };
            let picked = if offset > 0 {
                ((cur_idx + 1)..total)
                    .chain(0..=cur_idx)
                    .find(|&idx| is_pickable(&rq[idx]))
            } else {
                (0..cur_idx)
                    .rev()
                    .chain((cur_idx..total).rev())
                    .find(|&idx| is_pickable(&rq[idx]))
            };
            if let Some(idx) = picked {
                let pid_owned = rq[idx].clone();
                self.route_index = idx;
                self.leave_route_stop(left_id);
                if let Some(ref active) = self.active_space {
                    self.selected_by_space
                        .insert(active.clone(), pid_owned.clone());
                }
                return Some(pid_owned);
            }
            return self.current_target().map(|p| p.id.clone());
        }

        let active = self.active_space.clone()?;
        let current_id = self.current_target().map(|p| p.id.clone());
        let candidates = self.cycle_candidates(&active, current_id.as_deref());
        if candidates.is_empty() {
            self.cycle_order = None;
            self.pinned_override_id = None;
            self.selected_by_space.remove(&active);
            return None;
        }

        let len = candidates.len();
        let next_idx = match current_id
            .as_deref()
            .and_then(|cid| candidates.iter().position(|id| id == cid))
        {
            Some(idx) => (idx as isize + offset).rem_euclid(len as isize) as usize,
            None if offset < 0 => len - 1,
            None => 0,
        };
        let chosen_id = candidates[next_idx].clone();
        if let Some(order) = self.cycle_order.as_mut() {
            order.last_pick = Some(chosen_id.clone());
        }
        let same_floor = self
            .pins_by_id
            .get(&chosen_id)
            .is_some_and(|pin| is_same_floor_for_space(pin, &active));
        self.selected_by_space
            .insert(active.clone(), chosen_id.clone());
        self.pinned_override_id = if same_floor {
            None
        } else {
            Some(chosen_id.clone())
        };
        Some(chosen_id)
    }

    /// The order Alt+E and web next/prev step through: the pin shown first, then the pins ahead
    /// of the camera (near to far), then the other pins around (near to far), then pins on other
    /// floors of the map. One run of presses visits every pin once before wrapping around:
    /// turning the camera, or new pins arriving, re-sorts only the pins not visited yet, so a
    /// turn never sends the player back to a pin they just stepped past. Walking more than
    /// [`CYCLE_REANCHOR_M`], or a target set some other way, starts a new run.
    fn cycle_candidates(&mut self, active: &SpaceKey, current_id: Option<&str>) -> Vec<String> {
        let pos = self.last_pos_by_space.get(active).copied();
        let heading = self
            .last_heading_by_space
            .get(active)
            .copied()
            .filter(|h| h.is_finite());

        let (ids, next_order) = {
            let floor_pins = eligible_for_space_in(
                &self.pin_order,
                &self.pins_by_id,
                &self.collected_ids,
                &self.skipped_ids,
                &self.blacklisted_ids,
                active,
                &self.focus_keys,
            );
            let floor_ids: HashSet<&str> = floor_pins.iter().map(|p| p.id.as_str()).collect();
            let other_floor: Vec<&NavPin> = self
                .pin_order
                .iter()
                .filter(|pid| {
                    !is_excluded_in(
                        &self.collected_ids,
                        &self.skipped_ids,
                        &self.blacklisted_ids,
                        pid,
                    ) && !floor_ids.contains(pid.as_str())
                })
                .filter_map(|pid| self.pins_by_id.get(pid))
                .filter(|pin| {
                    pin.map_id == active.map_id
                        && pin_matches_focus_keys(pin.label_id, &pin.category, &self.focus_keys)
                })
                .collect();

            let pool: HashSet<&str> = floor_ids
                .iter()
                .copied()
                .chain(other_floor.iter().map(|p| p.id.as_str()))
                .collect();
            if let Some(order) = &self.cycle_order
                && current_id.is_some()
                && order.space == *active
                && order.last_pick.as_deref() == current_id
                && !cycle_moved(order.anchor_pos, pos)
                && let Some(cur_idx) =
                    order.ids.iter().position(|id| Some(id.as_str()) == current_id)
            {
                let same_pins = order.ids.len() == pool.len()
                    && order.ids.iter().all(|id| pool.contains(id.as_str()));
                if same_pins && !cycle_turned(order.anchor_heading, heading) {
                    (order.ids.clone(), None)
                } else {
                    // Keep the pins already stepped through, re-sort the rest for the new heading.
                    let visited: Vec<String> = order.ids[..=cur_idx]
                        .iter()
                        .filter(|id| pool.contains(id.as_str()))
                        .cloned()
                        .collect();
                    let anchor_pos = order.anchor_pos;
                    let seen: HashSet<&str> = visited.iter().map(String::as_str).collect();
                    fn unvisited_pins<'a>(
                        pins: &[&'a NavPin],
                        seen: &HashSet<&str>,
                    ) -> Vec<&'a NavPin> {
                        pins.iter()
                            .copied()
                            .filter(|p| !seen.contains(p.id.as_str()))
                            .collect()
                    }
                    let rest = build_cycle_order(
                        &unvisited_pins(&floor_pins, &seen),
                        &unvisited_pins(&other_floor, &seen),
                        None,
                        pos,
                        heading,
                    );
                    let mut ids = visited;
                    ids.extend(rest);
                    let ord = CycleOrder {
                        space: active.clone(),
                        ids: ids.clone(),
                        anchor_pos,
                        anchor_heading: heading,
                        last_pick: current_id.map(str::to_owned),
                    };
                    (ids, Some(ord))
                }
            } else {
                let ids = build_cycle_order(&floor_pins, &other_floor, current_id, pos, heading);
                let ord = CycleOrder {
                    space: active.clone(),
                    ids: ids.clone(),
                    anchor_pos: pos,
                    anchor_heading: heading,
                    last_pick: current_id.map(str::to_owned),
                };
                (ids, Some(ord))
            }
        };
        if let Some(ord) = next_order {
            self.cycle_order = Some(ord);
        }
        ids
    }

    pub fn next_target(&mut self) -> Option<&NavPin> {
        self.step_target(1)
    }

    pub fn prev_target(&mut self) -> Option<&NavPin> {
        self.step_target(-1)
    }

    /// Cycles the selection. A single-pin lock (web Navigate, Alt+E) follows the new pick:
    /// the lock wins over the selection, so otherwise cycling could not move the target at all.
    fn step_target(&mut self, offset: isize) -> Option<&NavPin> {
        let pid = self.cycle(offset);
        self.user_locked_id = pid.clone();
        self.resolved_cache_key.clear();
        self.bump_state();
        if self.target_lock_pin.is_some()
            && self.route_queue.is_none()
            && let Some(pin) = pid.as_ref().and_then(|id| self.pins_by_id.get(id)).cloned()
        {
            self.lock_target_pin(pin);
        }
        pid.and_then(|id| self.pins_by_id.get(&id))
    }

    /// Alt+E: locks navigation onto a pin, the same lock as the web map's Navigate button (held
    /// until the pin is marked, unlocked or replaced by a route). With nothing locked it locks the
    /// pin guidance already shows; while locked it moves the lock to the next pin. In route mode,
    /// or before the first pin list is ready, it only steps like [`Self::next_target`].
    pub fn lock_or_cycle_target(&mut self) -> Option<NavPin> {
        if self.route_queue.is_some() {
            if self.target_lock_pin.is_some() || self.auto_detour_pin_id.is_some() {
                self.clear_user_locks();
                return self.current_target().cloned();
            }
            return self.next_target().cloned();
        }
        if self.has_focus_filter()
            && (self.auto_detour_pin_id.is_some()
                || self.target_lock_pin.as_ref().is_some_and(|p| {
                    !pin_matches_focus_keys(p.label_id, &p.category, &self.focus_keys)
                }))
        {
            self.clear_user_locks();
            return self.current_target().cloned();
        }
        if !self.selection_ready {
            return self.next_target().cloned();
        }
        if self.target_lock_pin.is_none() {
            let current = self.current_target().cloned()?;
            return Some(self.lock_target_pin(current));
        }
        // `step_target` moves the lock with the pick.
        self.next_target().cloned()
    }

    fn is_active_route_stop_id(&self, id: &str) -> bool {
        if self
            .route_queue
            .as_ref()
            .is_some_and(|rq| rq.iter().any(|s| s == id))
        {
            return true;
        }
        self.active_route.as_ref().is_some_and(|doc| {
            doc.sections
                .iter()
                .any(|sec| sec.stops.iter().any(|st| st.id == id))
        })
    }

    fn eligible_off_route_pins(
        &self,
        space_key: &SpaceKey,
        player_pos: (f64, f64),
        max_radius_m: f64,
        same_floor_only: bool,
    ) -> Vec<NavPin> {
        let (plat, plng) = player_pos;
        let in_route = self.is_route_mode();
        let has_focus = self.has_focus_filter();
        let mut cands: Vec<(f64, &NavPin)> = self
            .pin_order
            .iter()
            .filter_map(|pid| self.pins_by_id.get(pid))
            .filter(|pin| {
                if pin.map_id != space_key.map_id || self.is_excluded(&pin.id) {
                    return false;
                }
                if same_floor_only && !is_same_floor_for_space(pin, space_key) {
                    return false;
                }
                if in_route && (pin.stop_kind.is_some() || self.is_active_route_stop_id(&pin.id)) {
                    return false;
                }
                if !in_route
                    && has_focus
                    && pin_matches_focus_keys(pin.label_id, &pin.category, &self.focus_keys)
                {
                    return false;
                }
                let d = (pin.lat - plat).hypot(pin.lng - plng);
                d.is_finite() && d <= max_radius_m
            })
            .map(|pin| ((pin.lat - plat).hypot(pin.lng - plng), pin))
            .collect();
        cands.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
        cands.into_iter().map(|(_, p)| p.clone()).collect()
    }

    /// Manual Quick Detour hotkey (`Alt+V`): locks the nearest off-route collectible within 150 m
    /// via `target_lock_pin` (without touching `route_index`); repeated presses cycle through
    /// nearby off-route pins. Marking with `Alt+F` or unlocking with `Alt+F2`/`Alt+E` returns
    /// cleanly to the active route stop.
    pub fn detour_lock_or_cycle_nearby_pin(&mut self) -> DetourLockResult {
        let space_key = if let Some(sp) = self.active_space.clone() {
            sp
        } else if let Some((mid, fl)) = self.last_player_floor.clone() {
            SpaceKey::new(mid, fl.as_deref(), fl.is_some())
        } else {
            return DetourLockResult::NoNearbyOffRoute;
        };
        let player_pos = self
            .last_pos_by_space
            .get(&space_key)
            .copied()
            .or_else(|| {
                self.last_route_player_pos
                    .filter(|(m, _, _)| *m == space_key.map_id)
                    .map(|(_, lat, lng)| (lat, lng))
            });
        let Some(pos) = player_pos else {
            return DetourLockResult::NoNearbyOffRoute;
        };

        if let Some(locked_id) = self.target_lock_pin.as_ref().map(|p| p.id.clone())
            && let Some((ref cy_space, ref cy_ids)) = self.detour_cycle_order
            && *cy_space == space_key
            && cy_ids.contains(&locked_id)
        {
            let active_ids: Vec<String> = cy_ids
                .iter()
                .filter(|id| {
                    !self.is_excluded(id)
                        && self.pins_by_id.contains_key(*id)
                        && (!self.is_route_mode() || !self.is_active_route_stop_id(id))
                })
                .cloned()
                .collect();
            if let Some(idx) = active_ids.iter().position(|id| id == &locked_id)
                && !active_ids.is_empty()
            {
                let next_id = &active_ids[(idx + 1) % active_ids.len()];
                if let Some(pin) = self.pins_by_id.get(next_id).cloned() {
                    self.auto_detour_pin_id = None;
                    let locked = self.lock_target_pin(pin);
                    return DetourLockResult::Cycled(locked);
                }
            }
        }

        let mut cands = self.eligible_off_route_pins(&space_key, pos, MANUAL_DETOUR_RADIUS_M, true);
        if cands.is_empty() {
            cands = self.eligible_off_route_pins(&space_key, pos, MANUAL_DETOUR_RADIUS_M, false);
        }
        let Some(first) = cands.first().cloned() else {
            self.detour_cycle_order = None;
            return DetourLockResult::NoNearbyOffRoute;
        };
        self.detour_cycle_order = Some((space_key, cands.iter().map(|p| p.id.clone()).collect()));
        self.auto_detour_pin_id = None;
        let locked = self.lock_target_pin(first);
        DetourLockResult::Locked(locked)
    }

    /// A dismissed pin may be suggested again once the player has walked away from it.
    fn forget_left_dismissals(&mut self, space_key: &SpaceKey, (plat, plng): (f64, f64)) {
        let pins_by_id = &self.pins_by_id;
        let collected = &self.collected_ids;
        let skipped = &self.skipped_ids;
        let blacklisted = &self.blacklisted_ids;
        self.auto_detour_dismissed.retain(|pid| {
            !is_excluded_in(collected, skipped, blacklisted, pid)
                && pins_by_id.get(pid).is_some_and(|p| {
                    p.map_id == space_key.map_id
                        && (p.lat - plat).hypot(p.lng - plng) <= AUTO_DETOUR_DISMISS_RESET_M
                })
        });
    }

    fn update_auto_detour(&mut self, space_key: &SpaceKey, player_pos: (f64, f64)) {
        let active_mode = self.route_queue.is_some() || self.has_focus_filter();
        if !self.auto_detour_nearby || !active_mode || self.target_lock_pin.is_some() {
            if !self.auto_detour_nearby || !active_mode {
                self.auto_detour_pin_id = None;
            }
            return;
        }
        let (plat, plng) = player_pos;
        self.forget_left_dismissals(space_key, player_pos);

        let primary_stop: Option<NavPin> = if self.route_queue.is_some() {
            self.sync_route_index_forward()
        } else {
            let eligible_focus = eligible_for_space_in(
                &self.pin_order,
                &self.pins_by_id,
                &self.collected_ids,
                &self.skipped_ids,
                &self.blacklisted_ids,
                space_key,
                &self.focus_keys,
            );
            Self::nearest_of_refs(&eligible_focus, Some(player_pos), None).cloned()
        };
        let (route_far_enter, route_far_keep) = match primary_stop {
            Some(ref stop) => {
                let d = (stop.lat - plat).hypot(stop.lng - plng);
                let diff_floor = !is_same_floor_for_space(stop, space_key);
                (
                    diff_floor || d > AUTO_DETOUR_ROUTE_CLEARANCE_ENTER_M,
                    diff_floor || d > AUTO_DETOUR_ROUTE_CLEARANCE_EXIT_M,
                )
            }
            None => (true, true),
        };

        let in_route = self.route_queue.is_some();
        let has_focus = self.has_focus_filter();
        if let Some(cur_id) = self.auto_detour_pin_id.clone() {
            let keep = !self.is_excluded(&cur_id)
                && !self.auto_detour_dismissed.contains(&cur_id)
                && route_far_keep
                && self.pins_by_id.get(&cur_id).is_some_and(|p| {
                    p.map_id == space_key.map_id
                        && is_same_floor_for_space(p, space_key)
                        && (!in_route || (!self.is_active_route_stop_id(&p.id) && p.stop_kind.is_none()))
                        && (in_route
                            || !has_focus
                            || !pin_matches_focus_keys(p.label_id, &p.category, &self.focus_keys))
                        && (p.lat - plat).hypot(p.lng - plng) <= AUTO_DETOUR_EXIT_M
                });
            if keep {
                return;
            }
            self.auto_detour_pin_id = None;
        }

        if !route_far_enter {
            return;
        }
        let near = self.eligible_off_route_pins(space_key, player_pos, AUTO_DETOUR_ENTER_M, true);
        if let Some(pick) = near
            .into_iter()
            .find(|p| !self.auto_detour_dismissed.contains(&p.id))
        {
            self.auto_detour_pin_id = Some(pick.id);
        }
    }

    fn proximity_takeover(
        &mut self,
        space_key: &SpaceKey,
        target: NavPin,
        player_pos: (f64, f64),
        view_heading_deg: Option<f64>,
    ) -> NavPin {
        if self.target_lock_pin.is_some()
            || self.route_queue.is_some()
            || self.pinned_override_id.is_some()
        {
            return target;
        }
        if self.user_locked_id.as_deref() == Some(target.id.as_str()) {
            return target;
        }
        if !is_same_floor_for_space(&target, space_key) {
            return target;
        }

        let (plat, plng) = player_pos;
        let heading =
            view_heading_deg.or_else(|| self.last_heading_by_space.get(space_key).copied());
        let (target_dist, target_bearing) =
            compute_hoyolab_bearing(plat, plng, target.lat, target.lng);
        let target_eff =
            pin_effective_distance(&target, target_dist, Some(target_bearing), heading);
        let target_ahead = heading.is_some_and(|h| {
            normalize_angle_delta(target_bearing, h).abs() <= TAKEOVER_TARGET_AHEAD_DEG
        });
        let target_off_axis = heading.is_some_and(|h| {
            normalize_angle_delta(target_bearing, h).abs() > TAKEOVER_TARGET_AHEAD_DEG
        });

        enum TakeoverOutcome {
            ImmediateSwitch(String),
            UpdateCandidate(String),
            CompleteSwitch(String),
            KeepCurrent,
            ClearCandidate,
        }
        let outcome = {
            let mut closest_near_id: Option<&str> = None;
            let mut closest_near_bearing: f64 = 0.0;
            let mut closest_near_key: Option<(f64, i32, &str)> = None;
            let mut closest_near_dist = f64::INFINITY;
            let mut best_ranked_id: Option<&str> = None;
            let mut best_ranked_bearing: f64 = 0.0;
            let mut best_rank: Option<PinRankRef<'_>> = None;
            let mut best_ahead: Option<(&str, PinRankRef<'_>)> = None;

            for pin in eligible_for_space_in(
                &self.pin_order,
                &self.pins_by_id,
                &self.collected_ids,
                &self.skipped_ids,
                &self.blacklisted_ids,
                space_key,
                &self.focus_keys,
            ) {
                if pin.id == target.id || !is_same_floor_for_space(pin, space_key) {
                    continue;
                }
                let (d, b) = compute_hoyolab_bearing(plat, plng, pin.lat, pin.lng);
                let tier = pin_priority_tier(pin);
                let near_key = (d, -tier, pin.id.as_str());
                let near_better = match &closest_near_key {
                    None => true,
                    Some(prev) => {
                        near_key.0.total_cmp(&prev.0)
                            .then_with(|| near_key.1.cmp(&prev.1))
                            .then_with(|| near_key.2.cmp(prev.2))
                            .is_lt()
                    }
                };
                if near_better {
                    closest_near_key = Some(near_key);
                    closest_near_dist = d;
                    closest_near_bearing = b;
                    closest_near_id = Some(pin.id.as_str());
                }
                let eff_d = pin_effective_distance(pin, d, Some(b), heading);
                let rk = PinRankRef {
                    eff_dist: eff_d,
                    raw_dist: d,
                    neg_tier: -tier,
                    id: pin.id.as_str(),
                };
                let cand_ahead = heading.is_some_and(|h| {
                    normalize_angle_delta(b, h).abs() <= TAKEOVER_TARGET_AHEAD_DEG
                });
                if cand_ahead && best_ahead.as_ref().is_none_or(|(_, prev)| rk < *prev) {
                    best_ahead = Some((pin.id.as_str(), rk));
                }
                if best_rank.as_ref().is_none_or(|prev| rk < *prev) {
                    best_rank = Some(rk);
                    best_ranked_id = Some(pin.id.as_str());
                    best_ranked_bearing = b;
                }
            }

            if let Some(near_id) = closest_near_id
                && closest_near_dist <= PROXIMITY_TAKEOVER_M
                && target_dist > closest_near_dist + PROXIMITY_TAKEOVER_MARGIN_M
            {
                TakeoverOutcome::ImmediateSwitch(near_id.to_owned())
            } else {
                let mut candidate_id: Option<&str> = None;
                if let Some(near_id) = closest_near_id {
                    let near_behind = heading.is_some_and(|h| {
                        normalize_angle_delta(closest_near_bearing, h).abs()
                            > TAKEOVER_CAND_BEHIND_DEG
                    });
                    let raw_closer = closest_near_dist <= CLOSER_RATIO * target_dist
                        && (target_dist - closest_near_dist) >= CLOSER_MARGIN_M;
                    if raw_closer && !(target_ahead && near_behind) {
                        candidate_id = Some(near_id);
                    }
                }
                if candidate_id.is_none()
                    && let (Some(best_id), Some(rank)) = (best_ranked_id, best_rank)
                {
                    let best_eff = rank.eff_dist;
                    let best_dist = rank.raw_dist;
                    let best_behind = heading.is_some_and(|h| {
                        normalize_angle_delta(best_ranked_bearing, h).abs()
                            > TAKEOVER_CAND_BEHIND_DEG
                    });
                    let eff_closer = best_dist < target_dist
                        && best_eff <= CLOSER_RATIO * target_eff
                        && (target_eff - best_eff) >= CLOSER_MARGIN_M;
                    if eff_closer && !(target_ahead && best_behind) {
                        candidate_id = Some(best_id);
                    }
                }
                if candidate_id.is_none()
                    && target_off_axis
                    && let Some((ahead_id, ahead_rank)) = best_ahead
                {
                    let ahead_eff = ahead_rank.eff_dist;
                    let ahead_dist = ahead_rank.raw_dist;
                    if ahead_dist < target_dist
                        && ahead_eff <= OFF_AXIS_TARGET_CLOSER_RATIO * target_eff
                        && (target_eff - ahead_eff) >= OFF_AXIS_TARGET_CLOSER_MARGIN_M
                    {
                        candidate_id = Some(ahead_id);
                    }
                }

                if let Some(cid) = candidate_id {
                    if self.closer_candidate.as_deref() != Some(cid) {
                        TakeoverOutcome::UpdateCandidate(cid.to_owned())
                    } else if ((self.clock)() - self.closer_since) >= CLOSER_DWELL_S {
                        TakeoverOutcome::CompleteSwitch(cid.to_owned())
                    } else {
                        TakeoverOutcome::KeepCurrent
                    }
                } else {
                    TakeoverOutcome::ClearCandidate
                }
            }
        };

        match outcome {
            TakeoverOutcome::ImmediateSwitch(near_id) => {
                if let Some(near_pin) = self.pins_by_id.get(&near_id).cloned() {
                    self.selected_by_space
                        .insert(space_key.clone(), near_id);
                    self.closer_candidate = None;
                    self.bump_state();
                    return near_pin;
                }
                target
            }
            TakeoverOutcome::UpdateCandidate(cid) => {
                self.closer_candidate = Some(cid);
                self.closer_since = (self.clock)();
                target
            }
            TakeoverOutcome::CompleteSwitch(cid) => {
                if let Some(cand_pin) = self.pins_by_id.get(&cid).cloned() {
                    self.selected_by_space.insert(space_key.clone(), cid);
                    self.closer_candidate = None;
                    self.bump_state();
                    return cand_pin;
                }
                target
            }
            TakeoverOutcome::KeepCurrent => target,
            TakeoverOutcome::ClearCandidate => {
                self.closer_candidate = None;
                target
            }
        }
    }

    fn relock_after_jump(&mut self, space_key: &SpaceKey) {
        if self.target_lock_pin.is_some()
            || self.route_queue.is_some()
            || self.pinned_override_id.is_some()
        {
            return;
        }
        if let Some(selected) = self.selected_by_space.get(space_key)
            && self.user_locked_id.as_deref() == Some(selected.as_str())
        {
            return;
        }
        self.selected_by_space.remove(space_key);
        self.orders.remove(space_key);
        self.resolved_cache_key.remove(space_key);
        self.closer_candidate = None;
        self.auto_detour_pin_id = None;
        self.detour_cycle_order = None;
        self.bump_state();
    }

    fn advance_after_removal(
        &mut self,
        removed_id: &str,
        space_key: &SpaceKey,
        prefer_nearest: bool,
    ) -> Option<String> {
        self.resolved_cache_key.remove(space_key);
        if self.auto_detour_pin_id.as_deref() == Some(removed_id) {
            self.auto_detour_pin_id = None;
        }
        if let Some((_, ref mut cy_ids)) = self.detour_cycle_order {
            cy_ids.retain(|id| id != removed_id);
        }
        if self
            .target_lock_pin
            .as_ref()
            .is_some_and(|p| p.id == removed_id)
        {
            self.target_lock_pin = None;
            if self.user_locked_id.as_deref() == Some(removed_id) {
                self.user_locked_id = None;
            }
        }
        if let Some(ref rq) = self.route_queue {
            if self.route_index < rq.len() && rq[self.route_index] == removed_id {
                self.route_index = rq.len().min(self.route_index + 1);
            }
            return self.resolve_target(space_key, None, None).map(|p| p.id);
        }

        if self.pinned_override_id.as_deref() == Some(removed_id) {
            self.pinned_override_id = None;
        }
        if self.user_locked_id.as_deref() == Some(removed_id) {
            self.user_locked_id = None;
        }

        if prefer_nearest {
            let pos = self.last_pos_by_space.get(space_key).copied();
            let heading = self.last_heading_by_space.get(space_key).copied();
            let nearest_id = {
                let eligible = eligible_for_space_in(
                    &self.pin_order,
                    &self.pins_by_id,
                    &self.collected_ids,
                    &self.skipped_ids,
                    &self.blacklisted_ids,
                    space_key,
                    &self.focus_keys,
                );
                Self::nearest_of_refs(&eligible, pos, heading).map(|p| p.id.clone())
            };
            if let Some(nid) = nearest_id {
                self.selected_by_space.insert(space_key.clone(), nid);
                return self.resolve_target(space_key, None, None).map(|p| p.id);
            }
        }

        let order = self.orders.get(space_key).cloned().unwrap_or_default();
        let idx = order.iter().position(|id| id == removed_id);
        let eligible_ids: HashSet<&str> = eligible_for_space_in(
            &self.pin_order,
            &self.pins_by_id,
            &self.collected_ids,
            &self.skipped_ids,
            &self.blacklisted_ids,
            space_key,
            &self.focus_keys,
        )
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
        let next_id = match idx {
            Some(i) => order[i + 1..]
                .iter()
                .chain(order[..=i].iter())
                .find(|pid| eligible_ids.contains(pid.as_str()))
                .cloned(),
            None => order
                .iter()
                .find(|pid| eligible_ids.contains(pid.as_str()))
                .cloned(),
        };
        match next_id {
            None => {
                self.selected_by_space.remove(space_key);
            }
            Some(nid) => {
                self.selected_by_space.insert(space_key.clone(), nid);
            }
        }
        self.resolve_target(space_key, None, None).map(|p| p.id)
    }

    pub fn skip_current(&mut self) -> Option<&NavPin> {
        if !self.selection_ready {
            return None;
        }
        let target = self.current_target()?.clone();
        let space_key = self
            .active_space
            .clone()
            .unwrap_or_else(|| target.space_key());
        let prev_route_idx = if self.route_queue.is_some() {
            Some(self.route_index)
        } else {
            None
        };
        let prev_sec_idx = self.active_route.as_ref().map(|_| self.active_section_idx);
        let skip_id = target.id.clone();
        self.skipped_ids.insert(skip_id.clone());
        self.bump_excluded();
        self.push_history_entry(
            HistoryEntry {
                action: HistoryAction::Skip,
                pin_id: skip_id.clone(),
                space_key: space_key.clone(),
                prev_override_id: self.pinned_override_id.clone(),
                prev_route_index: prev_route_idx,
                prev_section_index: prev_sec_idx,
            },
            target,
        );
        let next_id = self.advance_after_removal(&skip_id, &space_key, false);
        self.sync_section_completion_timestamps_now();
        next_id.and_then(|id| self.pins_by_id.get(&id))
    }

    pub fn blacklist_current(&mut self) -> Option<&NavPin> {
        if !self.selection_ready {
            return None;
        }
        let target = self.current_target()?.clone();
        let space_key = self
            .active_space
            .clone()
            .unwrap_or_else(|| target.space_key());
        let prev_route_idx = if self.route_queue.is_some() {
            Some(self.route_index)
        } else {
            None
        };
        let prev_sec_idx = self.active_route.as_ref().map(|_| self.active_section_idx);
        let bl_id = target.id.clone();
        self.blacklisted_ids.insert(bl_id.clone());
        self.bump_excluded();
        self.push_history_entry(
            HistoryEntry {
                action: HistoryAction::Blacklist,
                pin_id: bl_id.clone(),
                space_key: space_key.clone(),
                prev_override_id: self.pinned_override_id.clone(),
                prev_route_index: prev_route_idx,
                prev_section_index: prev_sec_idx,
            },
            target,
        );
        let next_id = self.advance_after_removal(&bl_id, &space_key, false);
        self.sync_section_completion_timestamps_now();
        next_id.and_then(|id| self.pins_by_id.get(&id))
    }

    /// Locally passes a nav-only route stop (`waypoint` or `teleport`) via `passed_waypoint_ids`
    /// without marking `collected_ids` or sending a web mark event.
    pub fn pass_route_nav_stop(&mut self, pin_id: Option<&str>) -> Option<&NavPin> {
        if !self.selection_ready || self.route_queue.is_none() {
            return None;
        }
        let target = match pin_id {
            Some(pid) => self.pins_by_id.get(pid)?.clone(),
            None => self.current_target()?.clone(),
        };
        if !matches!(target.stop_kind.as_deref(), Some("waypoint" | "teleport")) {
            return None;
        }
        let space_key = self
            .active_space
            .clone()
            .unwrap_or_else(|| target.space_key());
        let prev_route_idx = Some(self.route_index);
        let prev_sec_idx = self.active_route.as_ref().map(|_| self.active_section_idx);
        let tid = target.id.clone();
        self.passed_waypoint_ids
            .insert((self.active_section_idx, tid.clone()));
        self.bump_state();
        self.push_history_entry(
            HistoryEntry {
                action: HistoryAction::PassedWaypoint,
                pin_id: tid.clone(),
                space_key: space_key.clone(),
                prev_override_id: self.pinned_override_id.clone(),
                prev_route_index: prev_route_idx,
                prev_section_index: prev_sec_idx,
            },
            target,
        );
        let next_id = self.advance_after_removal(&tid, &space_key, false);
        next_id.and_then(|id| self.pins_by_id.get(&id))
    }

    pub fn mark_collected(&mut self, pin_id: Option<&str>) -> Option<&NavPin> {
        if !self.selection_ready {
            return None;
        }
        let target = match pin_id {
            Some(pid) => self.pins_by_id.get(pid)?.clone(),
            None => self.current_target()?.clone(),
        };
        let space_key = self
            .active_space
            .clone()
            .unwrap_or_else(|| target.space_key());
        let prev_route_idx = if self.route_queue.is_some() {
            Some(self.route_index)
        } else {
            None
        };
        let prev_sec_idx = self.active_route.as_ref().map(|_| self.active_section_idx);
        let now = (self.clock)();
        let current_id = self.current_target().map(|p| p.id.clone());
        if pin_id.is_some()
            && let Some(ref cur_id) = current_id
            && cur_id != &target.id
        {
            if self
                .target_lock_pin
                .as_ref()
                .is_some_and(|p| p.id == target.id)
            {
                self.clear_target_lock();
            }
            let tid = target.id.clone();
            if self.insert_collected_id_bounded(&tid) {
                self.record_collected_tracking(&tid, now);
                self.bump_excluded();
            }
            self.push_history_entry(
                HistoryEntry {
                    action: HistoryAction::Collected,
                    pin_id: tid,
                    space_key,
                    prev_override_id: self.pinned_override_id.clone(),
                    prev_route_index: prev_route_idx,
                    prev_section_index: prev_sec_idx,
                },
                target,
            );
            let cur_owned = cur_id.clone();
            self.sync_section_completion_timestamps_now();
            return self.pins_by_id.get(&cur_owned);
        }
        let tid = target.id.clone();
        if self.insert_collected_id_bounded(&tid) {
            self.record_collected_tracking(&tid, now);
            self.bump_excluded();
        }
        self.push_history_entry(
            HistoryEntry {
                action: HistoryAction::Collected,
                pin_id: tid.clone(),
                space_key: space_key.clone(),
                prev_override_id: self.pinned_override_id.clone(),
                prev_route_index: prev_route_idx,
                prev_section_index: prev_sec_idx,
            },
            target,
        );
        let next_id = self.advance_after_removal(&tid, &space_key, true);
        self.sync_section_completion_timestamps_now();
        next_id.and_then(|id| self.pins_by_id.get(&id))
    }

    fn record_collected_tracking(&mut self, pin_id: &str, now: f64) {
        if self.collected_at.len() < MAX_COLLECTED_IDS || self.collected_at.contains_key(pin_id) {
            self.collected_at.insert(pin_id.to_owned(), now);
        }
        self.web_confirmed_collected.remove(pin_id);
        self.local_only_collected_ids.remove(pin_id);
    }

    fn clear_collected_tracking(&mut self, pin_id: &str) {
        self.collected_at.remove(pin_id);
        self.web_confirmed_collected.remove(pin_id);
        self.local_only_collected_ids.remove(pin_id);
    }

    /// Marks `pin_id` as locally collected only (e.g. offline, unauthenticated, or custom pin),
    /// preventing external web pin sync from unmarking it automatically.
    pub fn mark_local_only_collected(&mut self, pin_id: &str) {
        if self.collected_ids.contains(pin_id) {
            self.local_only_collected_ids.insert(pin_id.to_owned());
            self.web_confirmed_collected.remove(pin_id);
        }
    }

    fn can_externally_unmark(&self, pin_id: &str, now: f64) -> bool {
        if !self.collected_ids.contains(pin_id) || self.local_only_collected_ids.contains(pin_id) {
            return false;
        }
        if self.web_confirmed_collected.contains(pin_id) {
            return true;
        }
        match self.collected_at.get(pin_id) {
            Some(&marked_at) => (now - marked_at) >= MANUAL_UNMARK_GRACE_SECS,
            None => true,
        }
    }

    /// Removes `pin_id` from `collected_ids` after an external (web-side) unmark,
    /// restoring pin metadata from `history_pins` if needed and rewinding route progress.
    pub fn unmark_externally_collected(&mut self, pin_id: &str) -> bool {
        if !self.collected_ids.remove(pin_id) {
            return false;
        }
        self.clear_collected_tracking(pin_id);
        if !self.pins_by_id.contains_key(pin_id)
            && let Some(hist_pin) = self.history_pins.get(pin_id).cloned()
        {
            self.pins_by_id.insert(pin_id.to_owned(), hist_pin);
            self.pin_order.push(pin_id.to_owned());
            self.bump_pins();
        }
        for idx in (0..self.history.len()).rev() {
            if self.history[idx].action == HistoryAction::Collected
                && self.history[idx].pin_id == pin_id
            {
                self.history.remove(idx);
                break;
            }
        }
        if let Some(ref rq) = self.route_queue
            && rq.iter().any(|id| id == pin_id)
        {
            self.route_index = 0;
            let _ = self.sync_route_index_forward();
        }
        self.sync_section_completion_timestamps_now();
        self.bump_excluded();
        true
    }

    /// Reconciles local `collected_ids` against authoritative web marked states
    /// `(pin_id, is_marked)` (for example from `/lan_pins`). Returns `true` if any
    /// previously collected pin was externally unmarked.
    pub fn reconcile_web_pin_states<'a, I>(&mut self, states: I) -> bool
    where
        I: IntoIterator<Item = (&'a str, bool)>,
    {
        let now = (self.clock)();
        let mut to_unmark: Vec<String> = Vec::new();
        for (pin_id, is_marked) in states {
            if !self.collected_ids.contains(pin_id)
                || self.local_only_collected_ids.contains(pin_id)
            {
                continue;
            }
            if is_marked {
                self.web_confirmed_collected.insert(pin_id.to_owned());
            } else if self.can_externally_unmark(pin_id, now) {
                to_unmark.push(pin_id.to_owned());
            }
        }
        let mut any_unmarked = false;
        for pid in to_unmark {
            if self.unmark_externally_collected(&pid) {
                any_unmarked = true;
            }
        }
        any_unmarked
    }

    pub fn undo(&mut self) -> Option<&NavPin> {
        let Some(entry) = self.history.pop() else {
            return self.current_target();
        };
        if !self.pins_by_id.contains_key(&entry.pin_id)
            && let Some(hist_pin) = self.history_pins.get(&entry.pin_id).cloned()
        {
            self.pins_by_id.insert(entry.pin_id.clone(), hist_pin);
            self.pin_order.push(entry.pin_id.clone());
        }
        self.protect_pin(&entry.pin_id, DEFAULT_PROTECT_SECONDS);
        match entry.action {
            HistoryAction::Skip => {
                self.skipped_ids.remove(&entry.pin_id);
            }
            HistoryAction::Blacklist => {
                self.blacklisted_ids.remove(&entry.pin_id);
            }
            HistoryAction::Collected => {
                self.collected_ids.remove(&entry.pin_id);
                self.clear_collected_tracking(&entry.pin_id);
            }
            HistoryAction::PassedWaypoint => {
                let sec = entry.prev_section_index.unwrap_or(self.active_section_idx);
                self.passed_waypoint_ids.remove(&(sec, entry.pin_id.clone()));
            }
        }
        if self.active_route.is_some()
            && let Some(prev_sec) = entry.prev_section_index
            && prev_sec != self.active_section_idx
        {
            self.install_active_route_section(prev_sec);
            if let Some(ref doc) = self.active_route {
                let doc_map_id = doc.map_id;
                let anchor = self.last_route_player_pos.filter(|(m, _, _)| *m == doc_map_id);
                self.manual_section_anchor = anchor;
                self.manual_section_pending_anchor = anchor.is_none();
            }
        }
        self.active_space = Some(entry.space_key.clone());
        self.selected_by_space
            .insert(entry.space_key, entry.pin_id);
        self.pinned_override_id = entry.prev_override_id;

        if let (Some(rq), Some(prev_idx)) = (&self.route_queue, entry.prev_route_index)
            && !rq.is_empty()
        {
            self.route_index = prev_idx.min(rq.len() - 1);
        }
        self.sync_section_completion_timestamps_now();
        self.bump_excluded();
        self.bump_pins();
        self.current_target()
    }

    fn active_route_section_counts(&self) -> (usize, usize, usize) {
        let Some(ref doc) = self.active_route else {
            return (0, 0, 0);
        };
        if doc.sections.is_empty() {
            return (0, 0, 0);
        }
        let sec_idx = self.active_section_idx.min(doc.sections.len() - 1);
        let sec = &doc.sections[sec_idx];
        let total = sec.collectible_count();
        let done = sec
            .stops
            .iter()
            .filter(|s| s.kind == RouteStopKind::Collectible && self.is_excluded(&s.id))
            .count();
        (done, total, doc.sections.len())
    }

    pub fn rollback_collected(&mut self, pin_id: &str) -> Option<&NavPin> {
        if !self.collected_ids.contains(pin_id) {
            return None;
        }
        if !self.pins_by_id.contains_key(pin_id)
            && let Some(hist_pin) = self.history_pins.get(pin_id).cloned()
        {
            self.pins_by_id.insert(pin_id.to_owned(), hist_pin);
            self.pin_order.push(pin_id.to_owned());
            self.bump_pins();
        }
        self.collected_ids.remove(pin_id);
        self.clear_collected_tracking(pin_id);
        let mut matched_entry: Option<HistoryEntry> = None;
        for idx in (0..self.history.len()).rev() {
            if self.history[idx].action == HistoryAction::Collected
                && self.history[idx].pin_id == pin_id
            {
                matched_entry = Some(self.history.remove(idx));
                break;
            }
        }
        self.protect_pin(pin_id, ROLLBACK_PROTECT_SECONDS);
        let pin_space = self.pins_by_id.get(pin_id)?.space_key();
        let target_space = matched_entry
            .as_ref()
            .map(|e| e.space_key.clone())
            .unwrap_or_else(|| self.active_space.clone().unwrap_or(pin_space));
        self.active_space = Some(target_space.clone());
        self.selected_by_space
            .insert(target_space, pin_id.to_owned());
        if let Some(entry) = matched_entry {
            self.pinned_override_id = entry.prev_override_id;
            if let (Some(rq), Some(prev_idx)) = (&self.route_queue, entry.prev_route_index)
                && !rq.is_empty()
            {
                self.route_index = prev_idx.min(rq.len() - 1);
            }
        }
        self.sync_section_completion_timestamps_now();
        self.bump_excluded();
        self.bump_pins();
        self.pins_by_id.get(pin_id)
    }

    pub fn refresh_nearest(
        &mut self,
        player_lat: Option<f64>,
        player_lng: Option<f64>,
        player_map_id: Option<i32>,
        player_floor_id: Option<&str>,
        player_is_underground: Option<bool>,
    ) -> Option<&NavPin> {
        if let Some(mid) = player_map_id {
            self.active_space = Some(SpaceKey::new(
                mid,
                player_floor_id,
                player_is_underground.unwrap_or(false),
            ));
        }
        let active = self.active_space.clone()?;
        if let (Some(lat), Some(lng)) = (player_lat, player_lng) {
            self.last_pos_by_space.insert(active.clone(), (lat, lng));
        }
        self.pinned_override_id = None;
        if let Some(ref rq) = self.route_queue {
            let pos = self.last_pos_by_space.get(&active).copied();
            let mut best_idx: Option<usize> = None;
            let mut best_dist = f64::INFINITY;
            for (idx, pid) in rq.iter().enumerate() {
                if self.is_excluded(pid) {
                    continue;
                }
                let Some(pin) = self.pins_by_id.get(pid) else {
                    continue;
                };
                let dist = match pos {
                    Some((plat, plng)) => (pin.lng - plng).hypot(pin.lat - plat),
                    None => idx as f64,
                };
                if dist < best_dist {
                    best_dist = dist;
                    best_idx = Some(idx);
                }
            }
            if let Some(idx) = best_idx {
                self.route_index = idx;
                let pid = self.route_queue.as_ref()?[idx].clone();
                self.resolved_cache_key.remove(&active);
                self.bump_state();
                return self.pins_by_id.get(&pid);
            }
            return None;
        }

        self.orders.remove(&active);
        self.selected_by_space.remove(&active);
        self.resolved_cache_key.remove(&active);
        self.bump_state();
        let pos = self.last_pos_by_space.get(&active).copied();
        let heading = self.last_heading_by_space.get(&active).copied();
        let resolved_id = self.resolve_target(&active, pos, heading).map(|p| p.id)?;
        self.pins_by_id.get(&resolved_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_guidance(
        &mut self,
        player_lat: f64,
        player_lng: f64,
        view_heading_deg: Option<f64>,
        player_map_id: i32,
        player_floor_id: Option<&str>,
        player_is_underground: bool,
        tracking_state: &str,
        player_floor_name: &str,
    ) -> NavGuidance {
        let norm_state = if tracking_state.trim().is_empty() {
            "TRACKING".to_owned()
        } else {
            tracking_state.trim().to_ascii_uppercase()
        };
        let is_tracking = norm_state == "TRACKING";
        self.selection_ready = is_tracking;

        let norm_p_floor = norm_floor_id(player_floor_id);
        let norm_p_floor_name = player_floor_name.trim().to_owned();
        let mut space_key =
            SpaceKey::new(player_map_id, norm_p_floor.as_deref(), player_is_underground);

        if !is_tracking {
            let target = self.current_target().cloned();
            let rp = self.route_progress();
            let remaining = self.summary().remaining;
            let is_off_route_detour = self.is_route_mode()
                && target.as_ref().is_some_and(|t| {
                    t.stop_kind.is_none() && !self.is_active_route_stop_id(&t.id)
                });
            let stop_kind = target
                .as_ref()
                .and_then(|t| t.stop_kind.clone())
                .unwrap_or_default();
            let sec_label = if is_off_route_detour {
                String::new()
            } else {
                self.active_route
                    .as_ref()
                    .map(|_doc| format!("S{}", self.active_section_idx + 1))
                    .unwrap_or_default()
            };
            let target_mid = self
                .target_lock_pin
                .as_ref()
                .map(|p| p.map_id)
                .or_else(|| self.active_route.as_ref().map(|d| d.map_id))
                .filter(|&mid| mid != player_map_id);
            let is_single_pin_locked = self.target_lock_pin.is_some();
            let (route_section_done, route_section_total, route_section_count) =
                self.active_route_section_counts();
            let guidance = NavGuidance {
                state: NavState::Lost,
                target_floor_id: target.as_ref().and_then(|t| t.floor_id.clone()),
                target_floor_name: target
                    .as_ref()
                    .map(|t| t.floor_name_str().to_owned())
                    .unwrap_or_default(),
                target_is_underground: target.as_ref().is_some_and(|t| t.is_underground),
                target,
                distance_m: 0.0,
                relative_bearing_deg: 0.0,
                target_distance_m: None,
                bearing_deg: None,
                delta_deg: None,
                floor_mismatch: false,
                is_route_mode: self.is_route_mode(),
                player_floor_id: norm_p_floor,
                player_is_underground,
                route_mode: NavRouteMode::None,
                route_target_name: String::new(),
                route_target_lat: None,
                route_target_lng: None,
                show_spot_card: false,
                is_locked_on: false,
                is_behind: false,
                route_step: if is_off_route_detour { None } else { rp.map(|r| r.0) },
                route_total: if is_off_route_detour { None } else { rp.map(|r| r.1) },
                remaining_count: remaining,
                player_floor_name: norm_p_floor_name,
                route_target_map_id: target_mid,
                route_section_label: sec_label,
                route_stop_kind: stop_kind,
                is_single_pin_locked,
                route_section_done,
                route_section_total,
                route_section_count,
                focus_active: !self.is_route_mode() && self.has_focus_filter(),
                is_detour_target: false,
            };
            self.last_guidance = Some(guidance.clone());
            return guidance;
        }

        if let Some(target_lock) = self.locked_target_pin().cloned()
            && target_lock.map_id != player_map_id
        {
            let rp = self.route_progress();
            let remaining = self.summary().remaining;
            let guidance = NavGuidance {
                state: NavState::Idle,
                target_floor_id: target_lock.floor_id.clone(),
                target_floor_name: target_lock.floor_name_str().to_owned(),
                target_is_underground: target_lock.is_underground,
                route_target_name: target_lock.display_name(),
                route_target_lat: Some(target_lock.lat),
                route_target_lng: Some(target_lock.lng),
                route_target_map_id: Some(target_lock.map_id),
                target: Some(target_lock),
                distance_m: 0.0,
                relative_bearing_deg: 0.0,
                target_distance_m: None,
                bearing_deg: None,
                delta_deg: None,
                floor_mismatch: false,
                is_route_mode: self.is_route_mode(),
                player_floor_id: norm_p_floor,
                player_is_underground,
                route_mode: NavRouteMode::Waypoint,
                show_spot_card: false,
                is_locked_on: false,
                is_behind: false,
                route_step: rp.map(|r| r.0),
                route_total: rp.map(|r| r.1),
                remaining_count: remaining,
                player_floor_name: norm_p_floor_name,
                route_section_label: String::new(),
                route_stop_kind: String::new(),
                is_single_pin_locked: true,
                route_section_done: 0,
                route_section_total: 0,
                route_section_count: 0,
                focus_active: !self.is_route_mode() && self.has_focus_filter(),
                is_detour_target: false,
            };
            self.last_guidance = Some(guidance.clone());
            return guidance;
        }

        if self.target_lock_pin.is_none()
            && let Some(ref doc) = self.active_route
            && doc.map_id != player_map_id
        {
            let rp = self.route_progress();
            let remaining = self.summary().remaining;
            let map_label = if doc.map_name.trim().is_empty() {
                format!("Map {}", doc.map_id)
            } else {
                doc.map_name.clone()
            };
            let sec_label = format!("S{}", self.active_section_idx + 1);
            let (route_section_done, route_section_total, route_section_count) =
                self.active_route_section_counts();
            let guidance = NavGuidance {
                state: NavState::Idle,
                target: None,
                distance_m: 0.0,
                relative_bearing_deg: 0.0,
                target_distance_m: None,
                bearing_deg: None,
                delta_deg: None,
                floor_mismatch: false,
                is_route_mode: true,
                player_floor_id: norm_p_floor,
                player_is_underground,
                target_floor_id: None,
                target_floor_name: String::new(),
                target_is_underground: false,
                route_mode: NavRouteMode::Waypoint,
                route_target_name: map_label,
                route_target_lat: None,
                route_target_lng: None,
                show_spot_card: false,
                is_locked_on: false,
                is_behind: false,
                route_step: rp.map(|r| r.0),
                route_total: rp.map(|r| r.1),
                remaining_count: remaining,
                player_floor_name: norm_p_floor_name,
                route_target_map_id: Some(doc.map_id),
                route_section_label: sec_label,
                route_stop_kind: String::new(),
                is_single_pin_locked: false,
                route_section_done,
                route_section_total,
                route_section_count,
                focus_active: !self.is_route_mode() && self.has_focus_filter(),
                is_detour_target: false,
            };
            self.last_guidance = Some(guidance.clone());
            return guidance;
        }

        let player_pos = (player_lat, player_lng);
        self.last_player_floor = Some((player_map_id, norm_p_floor.clone()));
        if self.space_debounce_frames > 0
            && let Some(cur) = self.active_space.clone()
            && space_key != cur
            && space_key.map_id == cur.map_id
        {
            if self.pending_space.as_ref() == Some(&space_key) {
                self.pending_space_frames += 1;
            } else {
                self.pending_space = Some(space_key.clone());
                self.pending_space_frames = 1;
            }
            if self.pending_space_frames < self.space_debounce_frames {
                space_key = cur;
            }
        } else {
            self.pending_space = None;
            self.pending_space_frames = 0;
        }

        if self.active_space.as_ref() != Some(&space_key) {
            self.orders.remove(&space_key);
            self.resolved_cache_key.remove(&space_key);
            self.bump_state();
        }
        self.active_space = Some(space_key.clone());

        if let Some((prev_lat, prev_lng)) = self.last_pos_by_space.get(&space_key).copied()
            && (player_pos.0 - prev_lat).hypot(player_pos.1 - prev_lng) > TELEPORT_JUMP_M
        {
            self.relock_after_jump(&space_key);
        }
        self.last_pos_by_space.insert(space_key.clone(), player_pos);
        self.last_route_player_pos = Some((player_map_id, player_pos.0, player_pos.1));

        let mut eff_heading: Option<f64> = None;
        if let Some(cand_h) = view_heading_deg.filter(|h| h.is_finite()) {
            eff_heading = Some(cand_h);
            self.last_heading_by_space.insert(space_key.clone(), cand_h);
        }
        if eff_heading.is_none() {
            eff_heading = self.last_heading_by_space.get(&space_key).copied();
        }

        self.update_route_near_stop(&space_key, player_pos);
        self.update_auto_detour(&space_key, player_pos);

        let mut target = self.resolve_target(&space_key, Some(player_pos), eff_heading);
        if let Some(t) = target {
            target = Some(self.proximity_takeover(&space_key, t, player_pos, eff_heading));
        }

        let rp = self.route_progress();
        let remaining = self.summary().remaining;
        let sec_label = self
            .active_route
            .as_ref()
            .map(|_| format!("S{}", self.active_section_idx + 1))
            .unwrap_or_default();

        let (route_section_done, route_section_total, route_section_count) =
            self.active_route_section_counts();

        let Some(target) = target else {
            let route_sec_name = self
                .active_route
                .as_ref()
                .and_then(|d| d.sections.get(self.active_section_idx))
                .map(|s| s.name.clone())
                .unwrap_or_default();
            let guidance = NavGuidance {
                state: NavState::Idle,
                target: None,
                distance_m: 0.0,
                relative_bearing_deg: 0.0,
                target_distance_m: None,
                bearing_deg: None,
                delta_deg: None,
                floor_mismatch: false,
                is_route_mode: self.is_route_mode(),
                player_floor_id: norm_p_floor,
                player_is_underground,
                target_floor_id: None,
                target_floor_name: String::new(),
                target_is_underground: false,
                route_mode: NavRouteMode::None,
                route_target_name: route_sec_name,
                route_target_lat: None,
                route_target_lng: None,
                show_spot_card: false,
                is_locked_on: false,
                is_behind: false,
                route_step: rp.map(|r| r.0),
                route_total: rp.map(|r| r.1),
                remaining_count: remaining,
                player_floor_name: norm_p_floor_name,
                route_target_map_id: None,
                route_section_label: sec_label,
                route_stop_kind: String::new(),
                is_single_pin_locked: self.target_lock_pin.is_some(),
                route_section_done,
                route_section_total,
                route_section_count,
                focus_active: !self.is_route_mode() && self.has_focus_filter(),
                is_detour_target: false,
            };
            self.last_guidance = Some(guidance.clone());
            return guidance;
        };

        let (target_dist, direct_bearing) =
            compute_hoyolab_bearing(player_lat, player_lng, target.lat, target.lng);
        let floor_mismatch =
            is_floor_mismatch(&target, norm_p_floor.as_deref(), player_is_underground);

        let stop_kind = target.stop_kind.clone().unwrap_or_default();
        let route_mode = if stop_kind == "teleport" || stop_kind == "waypoint" {
            NavRouteMode::Waypoint
        } else {
            NavRouteMode::Direct
        };
        let route_name = target
            .route_section_name
            .clone()
            .unwrap_or_default();
        let dest_lat = target.lat;
        let dest_lng = target.lng;
        let active_dist = target_dist;
        let active_bearing = direct_bearing;

        let heading = view_heading_deg.filter(|h| h.is_finite()).unwrap_or(0.0);
        let delta_deg = normalize_angle_delta(active_bearing, heading);

        let state = if floor_mismatch {
            NavState::FloorMismatch
        } else if target_dist <= self.arrived_distance_m {
            NavState::Arrived
        } else {
            NavState::Tracking
        };

        let show_spot_card =
            target.has_spot_content() && active_dist.min(target_dist) <= self.spot_card_distance_m;
        let is_locked_on = delta_deg.abs() <= LOCK_ON_ANGLE_DEG;
        let is_behind = delta_deg.abs() > BEHIND_ANGLE_DEG;
        let is_single_pin_locked = self
            .target_lock_pin
            .as_ref()
            .is_some_and(|p| p.id == target.id);
        let is_off_route_detour = self.is_route_mode()
            && target.stop_kind.is_none()
            && !self.is_active_route_stop_id(&target.id);
        let eff_sec_label = if is_off_route_detour {
            String::new()
        } else {
            sec_label
        };
        let eff_route_step = if is_off_route_detour {
            None
        } else {
            rp.map(|r| r.0)
        };
        let eff_route_total = if is_off_route_detour {
            None
        } else {
            rp.map(|r| r.1)
        };

        let is_focus_detour = !self.is_route_mode()
            && self.has_focus_filter()
            && !pin_matches_focus_keys(target.label_id, &target.category, &self.focus_keys);
        let is_detour_target = is_off_route_detour || is_focus_detour;
        let guidance = NavGuidance {
            state,
            target_floor_id: target.floor_id.clone(),
            target_floor_name: target.floor_name_str().to_owned(),
            target_is_underground: target.is_underground,
            target: Some(target),
            distance_m: active_dist,
            relative_bearing_deg: delta_deg,
            target_distance_m: Some(target_dist),
            bearing_deg: Some(active_bearing),
            delta_deg: Some(delta_deg),
            floor_mismatch,
            is_route_mode: self.is_route_mode(),
            player_floor_id: norm_p_floor,
            player_is_underground,
            route_mode,
            route_target_name: route_name,
            route_target_lat: Some(dest_lat),
            route_target_lng: Some(dest_lng),
            show_spot_card,
            is_locked_on,
            is_behind,
            route_step: eff_route_step,
            route_total: eff_route_total,
            remaining_count: remaining,
            player_floor_name: norm_p_floor_name,
            route_target_map_id: None,
            route_section_label: eff_sec_label,
            route_stop_kind: stop_kind,
            is_single_pin_locked,
            route_section_done,
            route_section_total,
            route_section_count,
            focus_active: !self.is_route_mode() && self.has_focus_filter(),
            is_detour_target,
        };
        self.last_guidance = Some(guidance.clone());
        guidance
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct HoldStatus {
    pub active: bool,
    pub progress: f64,
    pub confirmed: bool,
    pub cancelled: bool,
}

pub struct CollectedHoldController {
    pub duration_seconds: f64,
    started_at: Option<f64>,
    target_id: Option<String>,
    origin: Instant,
}

impl Default for CollectedHoldController {
    fn default() -> Self {
        Self {
            duration_seconds: DEFAULT_HOLD_DURATION_SECONDS,
            started_at: None,
            target_id: None,
            origin: Instant::now(),
        }
    }
}

impl CollectedHoldController {
    pub fn new(duration_seconds: f64) -> CoreResult<Self> {
        if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
            return Err(CoreError::InvalidArgument(
                "Hold duration must be positive and finite".to_owned(),
            ));
        }
        Ok(Self {
            duration_seconds,
            started_at: None,
            target_id: None,
            origin: Instant::now(),
        })
    }

    pub fn is_active(&self) -> bool {
        self.started_at.is_some()
    }

    pub fn active_target_id(&self) -> Option<&str> {
        self.target_id.as_deref()
    }

    fn monotonic_now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    pub fn begin(&mut self, target_id: Option<&str>, available: bool, now: Option<f64>) -> bool {
        let Some(tid) = target_id else {
            return false;
        };
        if !available {
            return false;
        }
        self.target_id = Some(tid.to_owned());
        self.started_at = Some(now.unwrap_or_else(|| self.monotonic_now()));
        true
    }

    pub fn cancel(&mut self) {
        self.started_at = None;
        self.target_id = None;
    }

    pub fn update(
        &mut self,
        key_down: bool,
        target_id: Option<&str>,
        available: bool,
        now: Option<f64>,
    ) -> HoldStatus {
        let Some(started) = self.started_at else {
            return HoldStatus::default();
        };
        if !key_down || !available || target_id != self.target_id.as_deref() {
            self.cancel();
            return HoldStatus {
                active: false,
                progress: 0.0,
                confirmed: false,
                cancelled: true,
            };
        }
        let current_time = now.unwrap_or_else(|| self.monotonic_now());
        let elapsed = current_time - started;
        let progress = (elapsed / self.duration_seconds).clamp(0.0, 1.0);
        if progress >= 1.0 {
            self.cancel();
            return HoldStatus {
                active: false,
                progress: 1.0,
                confirmed: true,
                cancelled: false,
            };
        }
        HoldStatus {
            active: true,
            progress,
            confirmed: false,
            cancelled: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn make_pin(id: &str, name: &str, lat: f64, lng: f64) -> NavPin {
        NavPin::new(id, name, lat, lng)
    }

    #[test]
    fn crs_bearings_and_angle_deltas() {
        let cases = [
            ("North", -100.0, 0.0, 0.0),
            ("East", 0.0, 100.0, 90.0),
            ("South", 100.0, 0.0, 180.0),
            ("West", 0.0, -100.0, 270.0),
            ("NE", -100.0, 100.0, 45.0),
            ("SE", 100.0, 100.0, 135.0),
            ("SW", 100.0, -100.0, 225.0),
            ("NW", -100.0, -100.0, 315.0),
        ];
        for (label, tlat, tlng, expected) in cases {
            let (dist, bearing) = compute_hoyolab_bearing(0.0, 0.0, tlat, tlng);
            assert!(
                (bearing - expected).abs() < 1e-6,
                "{label}: expected {expected}, got {bearing}"
            );
            assert!(dist > 99.0);
        }

        assert!((normalize_angle_delta(0.0, 0.0) - 0.0).abs() < 1e-6);
        assert!((normalize_angle_delta(90.0, 0.0) - 90.0).abs() < 1e-6);
        assert!((normalize_angle_delta(270.0, 0.0) - (-90.0)).abs() < 1e-6);
        assert!((normalize_angle_delta(180.0, 0.0).abs() - 180.0).abs() < 1e-6);
        assert!((normalize_angle_delta(0.0, 270.0) - 90.0).abs() < 1e-6);
        assert!((normalize_angle_delta(355.0, 5.0) - (-10.0)).abs() < 1e-6);
        assert!((normalize_angle_delta(5.0, 355.0) - 10.0).abs() < 1e-6);

        for (label, tlat, tlng, expected) in &cases[..4] {
            let mut ctrl = NavigationController::with_pins(vec![make_pin(label, label, *tlat, *tlng)]);
            let g = ctrl.compute_guidance(0.0, 0.0, Some(*expected), 2, None, false, "TRACKING", "");
            assert_eq!(g.state, NavState::Tracking);
            assert!((g.bearing_deg.unwrap() - expected).abs() < 1e-6);
            assert!(g.delta_deg.unwrap().abs() < 1e-6);
            assert!(g.is_locked_on);
            assert!(!g.is_behind);
        }

        let mut ctrl_behind = NavigationController::with_pins(vec![make_pin("b", "B", 100.0, 0.0)]);
        let gb = ctrl_behind.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert!(gb.is_behind);
        assert!(!gb.is_locked_on);
    }

    #[test]
    fn smart_priority_tiers_and_camera_ranking() {
        let mut oculus = make_pin("oc", "Băng Thần Đồng", -33.0, 0.0);
        oculus.category = "Băng Thần Đồng".to_owned();
        oculus.label_id = Some(833);
        oculus.parent_label_id = Some(4);

        let mut shrine = make_pin("sh", "Đền Địa Linh", -30.0, 0.0);
        shrine.category = "Đền Địa Linh Snezhnaya".to_owned();
        shrine.label_id = Some(835);
        shrine.parent_label_id = Some(186);

        let mut luxurious = make_pin("lx", "Rương Hiếm", -30.0, 0.0);
        luxurious.category = "Rương Hiếm".to_owned();
        luxurious.label_id = Some(46);
        luxurious.parent_label_id = Some(13);

        let mut snezh_chest = make_pin("sc", "Rương Snezhnaya", -30.0, 0.0);
        snezh_chest.category = "Rương Snezhnaya".to_owned();
        snezh_chest.label_id = Some(838);
        snezh_chest.parent_label_id = Some(13);

        let mut common = make_pin("cc", "Rương Thường", -25.0, 0.0);
        common.category = "Rương Thường".to_owned();
        common.label_id = Some(17);
        common.parent_label_id = Some(13);

        let mut puzzle = make_pin("pz", "Câu đố nhỏ", -23.0, 0.0);
        puzzle.category = "Câu đố nhỏ".to_owned();
        puzzle.label_id = Some(77);
        puzzle.parent_label_id = Some(186);

        let mut trial = make_pin("tr", "Khiêu Chiến Hạn Giờ", -25.0, 0.0);
        trial.category = "Khiêu Chiến Hạn Giờ".to_owned();
        trial.label_id = Some(64);
        trial.parent_label_id = Some(186);

        let mut spincrystal = make_pin("sp", "Ngọc Thạch Âm Vang", -25.0, 0.0);
        spincrystal.category = "Ngọc Thạch Âm Vang".to_owned();
        spincrystal.label_id = Some(356);
        spincrystal.parent_label_id = Some(4);

        let mut enemy = make_pin("en", "Kẻ địch", -30.0, 0.0);
        enemy.category = "Fatui".to_owned();
        enemy.label_id = Some(999);
        enemy.parent_label_id = Some(50);

        assert_eq!(pin_priority_tier(&oculus), 6);
        assert_eq!(pin_priority_tier(&shrine), 5);
        assert_eq!(pin_priority_tier(&luxurious), 5);
        assert_eq!(pin_priority_tier(&snezh_chest), 4);
        assert_eq!(pin_priority_tier(&common), 3);
        assert_eq!(pin_priority_tier(&puzzle), 2);
        assert_eq!(pin_priority_tier(&trial), 2);
        assert_eq!(pin_priority_tier(&spincrystal), 1);
        assert_eq!(pin_priority_tier(&enemy), 0);

        let roundtrip = NavPin::from_value(&oculus.to_wire_json()).expect("roundtrip");
        assert_eq!(roundtrip.label_id, Some(833));
        assert_eq!(roundtrip.parent_label_id, Some(4));

        // 28m oculus beats 25m puzzle; 33m oculus loses to 25m puzzle
        let mut p_pz25 = puzzle.clone();
        p_pz25.id = "pz25".to_owned();
        p_pz25.lat = -25.0;
        let mut oc_28 = oculus.clone();
        oc_28.id = "oc28".to_owned();
        oc_28.lat = -28.0;
        assert_eq!(
            NavigationController::with_pins(vec![p_pz25.clone(), oc_28.clone()])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "oc28"
        );
        assert_eq!(
            NavigationController::with_pins(vec![p_pz25.clone(), oculus.clone()])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz25"
        );
        assert!(
            pin_effective_distance(&oc_28, 28.0, None, None)
                < pin_effective_distance(&p_pz25, 25.0, None, None)
        );

        // 20m puzzle beats 40m oculus
        let mut p_pz20 = puzzle.clone();
        p_pz20.id = "pz20".to_owned();
        p_pz20.lat = -20.0;
        let mut oc_40 = oculus.clone();
        oc_40.id = "oc40".to_owned();
        oc_40.lat = -40.0;
        assert_eq!(
            NavigationController::with_pins(vec![oc_40, p_pz20])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz20"
        );

        // 4m puzzle beats 12m oculus
        let mut p_pz4 = puzzle.clone();
        p_pz4.id = "pz4".to_owned();
        p_pz4.lat = -4.0;
        let mut oc_12 = oculus.clone();
        oc_12.id = "oc12".to_owned();
        oc_12.lat = -12.0;
        assert_eq!(
            NavigationController::with_pins(vec![oc_12, p_pz4])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz4"
        );

        // 24m common chest beats 23m puzzle; 25.5m puzzle beats 25m spincrystal
        let mut cc_24 = common.clone();
        cc_24.id = "cc24".to_owned();
        cc_24.lat = -24.0;
        assert_eq!(
            NavigationController::with_pins(vec![puzzle.clone(), cc_24])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "cc24"
        );
        let mut pz_255 = puzzle;
        pz_255.id = "pz255".to_owned();
        pz_255.lat = -25.5;
        assert_eq!(
            NavigationController::with_pins(vec![spincrystal, pz_255])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz255"
        );

        // Camera direction tie-break at equal 30m: ahead common chest beats behind oculus
        let mut ahead_cc = common;
        ahead_cc.id = "cc_ahead".to_owned();
        ahead_cc.lat = -30.0;
        let mut behind_oc = oculus;
        behind_oc.id = "oc_behind".to_owned();
        behind_oc.lat = 30.0;
        behind_oc.label_id = Some(2);
        assert_eq!(
            NavigationController::with_pins(vec![behind_oc.clone(), ahead_cc.clone()])
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "cc_ahead"
        );
        assert_eq!(
            NavigationController::with_pins(vec![behind_oc, ahead_cc])
                .compute_guidance(0.0, 0.0, Some(180.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "oc_behind"
        );
    }

    #[test]
    fn sticky_target_commands_and_undo() {
        let p1 = make_pin("p1", "Rương Thường 1", -30.0, 0.0);
        let p2 = make_pin("p2", "Rương Hiếm 2", -60.0, 0.0);
        let p3 = make_pin("p3", "Thần Đồng 3", -90.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![p1, p2, p3]);

        let g0 = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g0.target.as_ref().unwrap().id, "p1");
        assert_eq!(g0.state, NavState::Tracking);

        for walk_lat in [-35.0, -40.0, -45.0, -48.0] {
            let gm = ctrl.compute_guidance(walk_lat, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
            assert_eq!(gm.target.as_ref().unwrap().id, "p1");
        }

        // Proximity takeover at -85 (p3 is 5m away, p1 is 55m away)
        let g_take = ctrl.compute_guidance(-85.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_take.target.as_ref().unwrap().id, "p3");

        let refreshed = ctrl.refresh_nearest(None, None, None, None, None).unwrap();
        assert_eq!(refreshed.id, "p3");
        let g_ref = ctrl.compute_guidance(-85.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_ref.state, NavState::Arrived);

        assert_eq!(ctrl.next_target().unwrap().id, "p2");
        assert_eq!(ctrl.next_target().unwrap().id, "p1");
        assert_eq!(ctrl.prev_target().unwrap().id, "p2");

        let after_skip = ctrl.skip_current().unwrap().id.clone();
        assert!(ctrl.skipped_ids().contains("p2"));
        assert!(!ctrl.collected_ids().contains("p2"));
        assert_eq!(after_skip, "p1");

        let after_bl = ctrl.blacklist_current().unwrap().id.clone();
        assert!(ctrl.blacklisted_ids().contains("p1"));
        assert_eq!(after_bl, "p3");

        assert!(ctrl.mark_collected(None).is_none());
        assert!(ctrl.collected_ids().contains("p3"));
        let g_idle = ctrl.compute_guidance(-85.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_idle.state, NavState::Idle);
        assert!(g_idle.target.is_none());

        assert_eq!(ctrl.undo().unwrap().id, "p3");
        assert!(!ctrl.collected_ids().contains("p3"));
        assert_eq!(ctrl.undo().unwrap().id, "p1");
        assert!(!ctrl.blacklisted_ids().contains("p1"));
        assert_eq!(ctrl.undo().unwrap().id, "p2");
        assert!(!ctrl.skipped_ids().contains("p2"));

        let g_lost = ctrl.compute_guidance(-85.0, 0.0, Some(0.0), 2, None, false, "LOST", "");
        assert_eq!(g_lost.state, NavState::Lost);
        assert!(!g_lost.show_spot_card);
        assert_eq!(g_lost.target_distance_m, None);
    }

    #[test]
    fn feed_churn_coverage_and_undo_reinsert() {
        let mut near = make_pin("near", "Map Pin", -30.0, 0.0);
        near.category = "Rương Tinh Xảo".to_owned();
        let others: Vec<NavPin> = (0..30)
            .map(|i| {
                let angle = 2.0 * PI * (i as f64) / 30.0;
                let mut p = make_pin(
                    &format!("{}", 100 + i),
                    "Map Pin",
                    -angle.cos() * 120.0,
                    angle.sin() * 120.0,
                );
                p.category = "Rương Thường".to_owned();
                p
            })
            .collect();

        let mut ctrl = NavigationController::new();
        ctrl.set_clock(|| 0.0);
        let mut init_pins = vec![near.clone()];
        init_pins.extend(others[..24].iter().cloned());
        ctrl.set_pins(init_pins, true, Some((0.0, 0.0, 120.0)));
        assert_eq!(
            ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "near"
        );

        for step_lng in (15..=300).step_by(15) {
            let gw = ctrl.compute_guidance(0.0, step_lng as f64, Some(0.0), 2, None, false, "TRACKING", "");
            assert_eq!(gw.target.unwrap().id, "near");
        }
        ctrl.set_pins(others[..25].to_vec(), false, Some((0.0, 300.0, 200.0)));
        assert_eq!(
            ctrl.compute_guidance(0.0, 300.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "near"
        );

        // 40 subset churn feeds outside coverage
        let mut seed: u64 = 7;
        for _ in 0..40 {
            let mut pool = others.clone();
            for i in (1..pool.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let j = (seed as usize) % (i + 1);
                pool.swap(i, j);
            }
            ctrl.set_pins(pool[..25].to_vec(), false, Some((0.0, 300.0, 150.0)));
            let g3 = ctrl.compute_guidance(0.5, 300.5, Some(0.0), 2, None, false, "TRACKING", "");
            assert_eq!(g3.target.unwrap().id, "near");
        }

        // Now searched around (-30, 0) and near is missing -> dropped
        ctrl.set_pins(others[..25].to_vec(), false, Some((-30.0, 0.0, 200.0)));
        assert_ne!(
            ctrl.compute_guidance(-28.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "near"
        );

        // Legacy without coverage drops plain target
        let mut legacy = NavigationController::with_pins(vec![near]);
        legacy.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        legacy.set_pins(others[..3].to_vec(), true, None);
        assert_ne!(legacy.current_target().unwrap().id, "near");

        // Undo re-inserts & protects web-dropped pin + rollback_collected
        let p = make_pin("p", "P", -5.0, 0.0);
        let q = make_pin("q", "Q", -80.0, 0.0);
        let mut c_undo = NavigationController::new();
        c_undo.set_pins(vec![p, q.clone()], true, Some((0.0, 0.0, 200.0)));
        c_undo.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        c_undo.mark_collected(Some("p"));
        c_undo.set_pins(vec![q.clone()], false, Some((0.0, 0.0, 200.0)));
        assert!(c_undo.get_pin("p").is_some());
        assert_eq!(c_undo.peek_history(), Some(("collected", "p")));
        assert_eq!(c_undo.undo().unwrap().id, "p");
        c_undo.set_pins(vec![q], false, Some((0.0, 0.0, 200.0)));
        assert_eq!(
            c_undo
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "p"
        );

        let cc24 = make_pin("cc24", "CC", -24.0, 0.0);
        let pz = make_pin("pz", "PZ", -50.0, 0.0);
        let mut c_rb = NavigationController::new();
        c_rb.set_pins(vec![cc24, pz.clone()], true, Some((0.0, 0.0, 200.0)));
        assert_eq!(
            c_rb.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "cc24"
        );
        c_rb.mark_collected(Some("cc24"));
        assert_eq!(c_rb.current_target().unwrap().id, "pz");
        c_rb.set_pins(vec![pz], false, Some((0.0, 0.0, 200.0)));
        let restored = c_rb.rollback_collected("cc24").unwrap();
        assert_eq!(restored.id, "cc24");
        assert!(!c_rb.collected_ids().contains("cc24"));
        assert_eq!(c_rb.current_target().unwrap().id, "cc24");
    }

    #[test]
    fn takeover_dwell_teleport_and_debounce() {
        let puzzle = make_pin("pz", "Puzzle", -250.0, 0.0);
        let oculus = make_pin("oc", "Oculus", -5.0, 20.0);
        let far = make_pin("far", "Far", 900.0, 900.0);

        // Hand-pick resists takeover
        let mut hand = NavigationController::with_pins(vec![
            make_pin("pz", "Puzzle", -60.0, 0.0),
            make_pin("ch", "Chest", -5.0, 30.0),
        ]);
        hand.select_target("pz");
        hand.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(
            hand.compute_guidance(-5.0, 26.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz"
        );

        // 0.5s dwell clearly-closer re-lock
        let ticks = Arc::new(AtomicU64::new(0));
        let ticks_c = Arc::clone(&ticks);
        let mut ctrl = NavigationController::with_pins(vec![puzzle.clone(), oculus.clone()]);
        ctrl.set_clock(move || f64::from_bits(ticks_c.load(Ordering::Relaxed)));
        ctrl.select_target("pz");
        ctrl.user_locked_id = None;
        assert_eq!(
            ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz"
        );
        ticks.store(0.3_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz"
        );
        ticks.store(0.6_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "oc"
        );

        // 43m vs 50m does not flip
        let t2 = Arc::new(AtomicU64::new(0));
        let t2_c = Arc::clone(&t2);
        let mut c2 = NavigationController::with_pins(vec![
            make_pin("a", "A", -50.0, 0.0),
            make_pin("b", "B", 0.0, 43.0),
        ]);
        c2.set_clock(move || f64::from_bits(t2_c.load(Ordering::Relaxed)));
        c2.select_target("a");
        c2.user_locked_id = None;
        for k in 0..10 {
            t2.store((k as f64 * 0.5).to_bits(), Ordering::Relaxed);
            assert_eq!(
                c2.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                    .target
                    .unwrap()
                    .id,
                "a"
            );
        }

        // Behind >110 deg blocks dwell flip when target ahead <=75 deg
        let t_ahead = make_pin("ta", "Ahead", -30.0, 0.0);
        let t_behind = make_pin("tb", "Behind", 18.0, 0.0);
        let t3 = Arc::new(AtomicU64::new(0));
        let t3_c = Arc::clone(&t3);
        let mut c_behind = NavigationController::with_pins(vec![t_ahead, t_behind]);
        c_behind.set_clock(move || f64::from_bits(t3_c.load(Ordering::Relaxed)));
        c_behind.select_target("ta");
        c_behind.user_locked_id = None;
        assert_eq!(
            c_behind
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ta"
        );
        t3.store(0.8_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_behind
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ta"
        );
        // Walking underfoot (<=12m) triggers immediate takeover
        assert_eq!(
            c_behind
                .compute_guidance(10.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "tb"
        );

        // Teleport > 50m drops auto-lock, keeps hand-pick
        let mut c4 = NavigationController::with_pins(vec![puzzle, oculus, far]);
        c4.set_clock(|| 0.0);
        assert_eq!(
            c4.compute_guidance(-240.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "pz"
        );
        assert_eq!(
            c4.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "oc"
        );
        c4.select_target("far");
        assert_eq!(
            c4.compute_guidance(-240.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "far"
        );

        // Space debounce frames = 4
        let sf = make_pin("sf", "Surface", -50.0, 0.0);
        let mut ug = make_pin("ug", "Cave", -20.0, 0.0);
        ug.floor_id = Some("7".to_owned());
        ug.is_underground = true;
        let mut deb = NavigationController::with_pins(vec![sf, ug]).with_space_debounce_frames(4);
        assert_eq!(
            deb.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "sf"
        );
        for _ in 0..3 {
            assert_eq!(
                deb.compute_guidance(0.0, 0.0, Some(0.0), 2, Some("7"), true, "TRACKING", "")
                    .target
                    .unwrap()
                    .id,
                "sf"
            );
            assert_eq!(
                deb.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                    .target
                    .unwrap()
                    .id,
                "sf"
            );
        }
        let mut last = NavGuidance::default();
        for _ in 0..4 {
            last = deb.compute_guidance(0.0, 0.0, Some(0.0), 2, Some("7"), true, "TRACKING", "");
        }
        assert_eq!(last.target.unwrap().id, "ug");
    }

    #[test]
    fn tsp_route_queue_step_progress_and_undo() {
        let p1 = make_pin("r1", "Route Stop 1", -100.0, 0.0);
        let p2 = make_pin("r2", "Route Stop 2", -200.0, 0.0);
        let p3 = make_pin("r3", "Route Stop 3", -5.0, 0.0);
        let mut ctrl = NavigationController::with_pins(vec![p1.clone(), p2.clone(), p3.clone()]);
        ctrl.set_route_queue(vec![p1, p2, p3]);

        let g1 = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g1.target.unwrap().id, "r1");
        assert_eq!(g1.route_step, Some(1));
        assert_eq!(g1.route_total, Some(3));
        assert!(g1.is_route_mode);

        assert_eq!(ctrl.mark_collected(None).unwrap().id, "r2");
        let g2 = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g2.target.unwrap().id, "r2");
        assert_eq!(g2.route_step, Some(2));

        assert_eq!(ctrl.mark_collected(None).unwrap().id, "r3");
        assert_eq!(ctrl.route_progress(), Some((3, 3)));

        assert_eq!(ctrl.undo().unwrap().id, "r2");
        assert_eq!(ctrl.route_progress(), Some((2, 3)));

        ctrl.clear_route_queue();
        assert!(!ctrl.is_route_mode());
        assert_eq!(ctrl.route_progress(), None);
    }

    #[test]
    fn floor_mismatch_normalization_and_spot_card() {
        let mut ug_pin = make_pin("ug1", "Rương Ngầm", -5.0, 0.0);
        ug_pin.floor_id = Some("F_B1".to_owned());
        ug_pin.floor_name = Some("B1".to_owned());
        ug_pin.is_underground = true;
        ug_pin.image_url = "https://example.invalid/spot1.jpg".to_owned();
        ug_pin.description = "Desc".to_owned();

        let mut ctrl = NavigationController::with_pins(vec![ug_pin]);
        let g_mis = ctrl.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_mis.state, NavState::FloorMismatch);
        assert!(g_mis.floor_mismatch);
        assert_eq!(g_mis.route_mode, NavRouteMode::Direct);
        assert!((g_mis.distance_m - 5.0).abs() < 1e-6);
        assert!(g_mis.show_spot_card);

        // Untagged underground pin matches floor_id="184"
        let sf = make_pin("sf1", "Surface", -40.0, 0.0);
        let mut ug_nt = make_pin("ug_nt", "Untagged UG", -12.0, 0.0);
        ug_nt.is_underground = true;
        let mut c_ut = NavigationController::with_pins(vec![sf.clone(), ug_nt]);
        let g_ut = c_ut.compute_guidance(0.0, 0.0, Some(0.0), 2, Some("184"), true, "TRACKING", "B1");
        assert_eq!(g_ut.target.unwrap().id, "ug_nt");
        assert!(!g_ut.floor_mismatch);

        // Cross-floor cycling
        let mut b1 = make_pin("b1_1", "B1 Pin", -15.0, 0.0);
        b1.floor_id = Some("F_B1".to_owned());
        b1.is_underground = true;
        let mut c_scope = NavigationController::with_pins(vec![sf, b1]);
        assert_eq!(
            c_scope
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "sf1"
        );
        assert_eq!(c_scope.next_target().unwrap().id, "b1_1");
        let gc = c_scope.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(gc.state, NavState::FloorMismatch);
        assert_eq!(c_scope.next_target().unwrap().id, "sf1");

        // Mock FloorResolver + normalize_raw_nav_pin
        struct MockResolver;
        impl FloorResolver for MockResolver {
            fn infer_unique_underground_floor(
                &self,
                map_id: i32,
                lat: f64,
                lng: f64,
            ) -> Option<(String, String)> {
                if map_id == 2 && (-20.0..=0.0).contains(&lat) && (10.0..=30.0).contains(&lng) {
                    Some(("184".to_owned(), "B1".to_owned()))
                } else {
                    None
                }
            }
            fn resolve_floor_label(&self, _map_id: i32, floor_id: &str) -> Option<String> {
                match floor_id {
                    "184" => Some("B1".to_owned()),
                    _ => None,
                }
            }
        }
        let nu = normalize_raw_nav_pin(
            &json!({"id": "nu1", "lat": -10.0, "lng": 20.0, "is_underground": true}),
            2,
            Some(&MockResolver),
        )
        .unwrap();
        assert_eq!(nu.floor_id.as_deref(), Some("184"));
        assert_eq!(nu.floor_name.as_deref(), Some("B1"));

        let na = normalize_raw_nav_pin(
            &json!({"id": "na1", "lat": 55.0, "lng": 60.0, "is_underground": true}),
            2,
            Some(&MockResolver),
        )
        .unwrap();
        assert_eq!(na.floor_id, None);
        assert!(na.is_underground);
    }

    #[test]
    fn sea_of_bygone_eras_open_sea_pin_above_palace_not_abducted_to_cave_floor() {
        struct CapitoliumResolver;
        impl FloorResolver for CapitoliumResolver {
            fn infer_unique_underground_floor(
                &self,
                map_id: i32,
                lat: f64,
                lng: f64,
            ) -> Option<(String, String)> {
                if map_id == 34 && (100.0..=130.0).contains(&lat) && (330.0..=370.0).contains(&lng)
                {
                    Some(("159".to_owned(), "B1".to_owned()))
                } else {
                    None
                }
            }
            fn resolve_floor_label(&self, map_id: i32, floor_id: &str) -> Option<String> {
                if map_id == 34 && floor_id == "159" {
                    Some("B1".to_owned())
                } else {
                    None
                }
            }
        }

        let p68764 = normalize_raw_nav_pin(
            &json!({
                "id": "68764",
                "name": "Khiêu Chiến Hạn Giờ",
                "lat": 113.25,
                "lng": 349.75,
                "map_id": 34,
                "floor_id": null,
                "is_underground": false
            }),
            34,
            Some(&CapitoliumResolver),
        )
        .unwrap();
        let p68802 = normalize_raw_nav_pin(
            &json!({
                "id": "68802",
                "name": "Tiên Linh Chỉ Dẫn",
                "lat": 63.25,
                "lng": 376.0,
                "map_id": 34,
                "floor_id": "159",
                "is_underground": true
            }),
            34,
            Some(&CapitoliumResolver),
        )
        .unwrap();
        let p68690 = normalize_raw_nav_pin(
            &json!({
                "id": "68690",
                "name": "Rương Cao Cấp",
                "lat": 67.00,
                "lng": 303.625,
                "map_id": 34,
                "floor_id": null,
                "is_underground": false
            }),
            34,
            Some(&CapitoliumResolver),
        )
        .unwrap();

        assert!(!p68764.is_underground);
        assert_eq!(p68764.floor_id, None);
        assert!(p68802.is_underground);
        assert_eq!(p68802.floor_id.as_deref(), Some("159"));
        assert!(!p68690.is_underground);
        assert_eq!(p68690.floor_id, None);

        let mut ctrl = NavigationController::with_pins(vec![p68764, p68802, p68690]);
        let g = ctrl.compute_guidance(116.22, 350.09, Some(343.6), 34, None, false, "TRACKING", "G");
        assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("68764"));
        assert_eq!(g.state, NavState::Arrived);
        assert!(!g.floor_mismatch);

        ctrl.clear_user_locks();
        let g_after_unlock =
            ctrl.compute_guidance(116.22, 350.09, Some(343.6), 34, None, false, "TRACKING", "G");
        assert_eq!(
            g_after_unlock.target.as_ref().map(|p| p.id.as_str()),
            Some("68764")
        );
        assert_eq!(g_after_unlock.state, NavState::Arrived);
        assert!(!g_after_unlock.floor_mismatch);
    }

    #[test]
    fn is_floor_mismatch_treats_layerless_ug_pin_as_surface_same_floor() {
        let mut layerless_ug = make_pin("84128", "Layerless Cave Pin", 582.0, 224.0);
        layerless_ug.map_id = 36;
        layerless_ug.is_underground = true;
        layerless_ug.floor_id = None;

        let mut blank_fid_ug = layerless_ug.clone();
        blank_fid_ug.floor_id = Some("  ".to_owned());

        let mut layered_ug = layerless_ug.clone();
        layered_ug.floor_id = Some("221".to_owned());

        let mut surface_pin = make_pin("sf36", "Surface Pin", 580.0, 220.0);
        surface_pin.map_id = 36;

        let surface_space = SpaceKey::new(36, None, false);
        let ug_space_221 = SpaceKey::new(36, Some("221"), true);
        let ug_space_349 = SpaceKey::new(36, Some("349"), true);

        // Layerless UG pin counts as same floor for a surface player.
        assert!(!is_floor_mismatch(&layerless_ug, None, false));
        assert!(!is_floor_mismatch(&blank_fid_ug, None, false));
        assert!(is_same_floor_for_space(&layerless_ug, &surface_space));

        // Existing mismatch cases remain mismatches.
        assert!(is_floor_mismatch(&layered_ug, None, false));
        assert!(!is_same_floor_for_space(&layered_ug, &surface_space));
        assert!(is_floor_mismatch(&surface_pin, Some("221"), true));
        assert!(!is_same_floor_for_space(&surface_pin, &ug_space_221));
        assert!(is_floor_mismatch(&layered_ug, Some("349"), true));
        assert!(!is_same_floor_for_space(&layered_ug, &ug_space_349));

        // Existing matching cases remain matches.
        assert!(!is_floor_mismatch(&surface_pin, None, false));
        assert!(!is_floor_mismatch(&layered_ug, Some("221"), true));
        assert!(!is_floor_mismatch(&layerless_ug, Some("221"), true));
    }

    #[test]
    fn collected_hold_controller_guard() {
        assert!(CollectedHoldController::new(0.0).is_err());
        assert!(CollectedHoldController::new(f64::NAN).is_err());

        let mut hold = CollectedHoldController::new(1.0).unwrap();
        assert!(!hold.begin(None, true, Some(10.0)));
        assert!(!hold.begin(Some("p1"), false, Some(10.0)));

        assert!(hold.begin(Some("p1"), true, Some(10.0)));
        let s1 = hold.update(true, Some("p1"), true, Some(10.4));
        assert!(s1.active && !s1.confirmed && !s1.cancelled && (s1.progress - 0.4).abs() < 1e-6);
        let s2 = hold.update(true, Some("p1"), true, Some(11.05));
        assert!(s2.confirmed && !s2.active && s2.progress == 1.0);
        assert!(!hold.is_active());

        assert!(hold.begin(Some("p1"), true, Some(20.0)));
        let sr = hold.update(false, Some("p1"), true, Some(20.5));
        assert!(sr.cancelled && !sr.confirmed && !hold.is_active());

        assert!(hold.begin(Some("p1"), true, Some(30.0)));
        let ss = hold.update(true, Some("p2"), true, Some(30.5));
        assert!(ss.cancelled && !ss.confirmed);

        assert!(hold.begin(Some("p1"), true, Some(40.0)));
        let sl = hold.update(true, Some("p1"), false, Some(40.5));
        assert!(sl.cancelled && !sl.confirmed);
    }

    #[test]
    fn stub_serde_and_action_aliases() {
        let pin: NavPin =
            serde_json::from_str(r#"{"id":"1","map_id":2,"lat":0.0,"lng":0.0}"#).unwrap();
        assert_eq!(pin.id, "1");
        assert_eq!(pin.map_id, 2);
        let wire = pin.to_wire_json();
        assert_eq!(wire.as_object().unwrap().len(), 14);
        assert_eq!(wire["floor_name"], "");

        for s in [
            "next",
            "prev",
            "skip",
            "undo",
            "refresh",
            "clear_route",
            "blacklist",
            "mark",
            "guide",
            "layout",
        ] {
            let act = NavAction::parse_server_action(s).expect(s);
            assert_eq!(act.as_str(), s);
            let round: NavAction = serde_json::from_str(&format!("\"{s}\"")).unwrap();
            assert_eq!(round, act);
        }
        assert_eq!(NavAction::parse_command_alias("previous"), Some(NavAction::Prev));
        assert_eq!(
            NavAction::parse_command_alias("mark_collected"),
            Some(NavAction::Mark)
        );
        assert_eq!(
            NavAction::parse_command_alias("clear_route_queue"),
            Some(NavAction::ClearRoute)
        );
        assert_eq!(NavAction::parse_server_action("next_target"), None);
    }

    #[test]
    fn nav_pin_deserialize_null_is_underground() {
        let pin: NavPin = serde_json::from_value(json!({
            "id": "p1",
            "map_id": 2,
            "lat": 1.0,
            "lng": 2.0,
            "is_underground": null
        }))
        .unwrap();
        assert!(!pin.is_underground);
    }

    #[test]
    fn route_document_session_auto_passes_waypoints_snaps_sections_and_reports_wrong_map() {
        use crate::route_doc::{RouteAnchor, RouteSection, RouteStop};

        let doc = RouteDocument {
            title: "Desert Scarabs".to_owned(),
            map_id: 2,
            map_name: "Teyvat".to_owned(),
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Section 1".to_owned(),
                    color: "#ffffff".to_owned(),
                    anchor_teleport: Some(RouteAnchor {
                        point_id: Some("tp1".to_owned()),
                        lat: 100.0,
                        lng: 100.0,
                        ..Default::default()
                    }),
                    stops: vec![
                        RouteStop {
                            id: "tp1".to_owned(),
                            kind: RouteStopKind::Teleport,
                            lat: 100.0,
                            lng: 100.0,
                            name: "Teleport".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "cave1".to_owned(),
                            kind: RouteStopKind::Waypoint,
                            lat: 130.0,
                            lng: 100.0,
                            name: "Cave Entrance".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "item1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 150.0,
                            lng: 100.0,
                            name: "Scarab".to_owned(),
                            note: "On ceiling".to_owned(),
                            img_url: "https://webstatic.hoyoverse.com/s.png".to_owned(),
                            floor_id: Some("372".to_owned()),
                            floor_name: "B1".to_owned(),
                            is_underground: true,
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1), (1, 2)],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Section 2".to_owned(),
                    color: "#4ade80".to_owned(),
                    anchor_teleport: Some(RouteAnchor {
                        point_id: Some("tp2".to_owned()),
                        lat: 800.0,
                        lng: 800.0,
                        ..Default::default()
                    }),
                    stops: vec![RouteStop {
                        id: "item2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 820.0,
                        lng: 820.0,
                        name: "Scarab 2".to_owned(),
                        ..Default::default()
                    }],
                    edges: Vec::new(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        let chosen = nav.load_route_document(doc, None, &[]);
        assert_eq!(chosen, Some(0));
        assert!(nav.is_route_mode());

        // Wrong map guidance when player is on Enkanomiya (map_id=7)
        let g_wrong = nav.compute_guidance(0.0, 0.0, Some(0.0), 7, None, false, "TRACKING", "");
        assert_eq!(g_wrong.state, NavState::Idle);
        assert_eq!(g_wrong.route_target_map_id, Some(2));
        assert_eq!(g_wrong.route_target_name, "Teyvat");

        // Land near Teleport tp1 (< 55u) -> auto-passes tp1 to cave1 WITHOUT dirtying collected_ids
        let ev_tp = nav
            .advance_route_on_position(2, 102.0, 100.0)
            .expect("teleport passed");
        assert_eq!(ev_tp.passed_stop_id.as_deref(), Some("tp1"));
        assert!(nav.collected_ids.is_empty());
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("cave1"));

        // Walk through cave1 (< 22u) -> advances cleanly to Scarab item1 with route image/notes
        let ev_cave = nav
            .advance_route_on_position(2, 125.0, 100.0)
            .expect("cave passed");
        assert_eq!(ev_cave.passed_stop_id.as_deref(), Some("cave1"));
        let g_item = nav.compute_guidance(148.0, 100.0, Some(0.0), 2, Some("372"), true, "TRACKING", "B1");
        assert_eq!(g_item.target.as_ref().map(|t| t.id.as_str()), Some("item1"));
        assert_eq!(g_item.target.as_ref().map(|t| t.description.as_str()), Some("On ceiling"));
        assert_eq!(g_item.route_section_label, "S1");

        // Collect item1 -> check_and_advance_completed_section advances to Section 2!
        nav.mark_collected(Some("item1"));
        let sec_done = nav
            .check_and_advance_completed_section()
            .expect("section 1 completed");
        assert_eq!(sec_done.finished_section_index, 0);
        assert_eq!(sec_done.next_section_index, Some(1));
        assert!(!sec_done.route_completed);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("item2"));

        // Re-load from Section 1 and test out-of-order section snap when teleporting to Section 2
        assert!(nav.select_route_section(1));
        nav.rollback_collected("item1");
        assert!(nav.select_route_section(0));
        let snap_ev = nav
            .advance_route_on_position(2, 805.0, 805.0)
            .expect("out-of-order section snap");
        assert_eq!(snap_ev.snapped_from_section, Some(0));
        assert_eq!(snap_ev.section_index, 1);
    }

    #[test]
    fn single_pin_lock_survives_set_pins_and_takeover_releases_on_collect_and_handles_cross_map() {
        let mut far_pin = make_pin("lock_1", "Băng Thần Đồng Xa", -300.0, 0.0);
        far_pin.map_id = 2;
        let near_pin = make_pin("near_1", "Rương Gần", -3.0, 0.0);

        let mut nav = NavigationController::with_pins(vec![near_pin.clone()]);
        nav.skipped_ids.insert("lock_1".to_owned());
        nav.blacklisted_ids.insert("lock_1".to_owned());
        nav.collected_ids.insert("unrelated_done".to_owned());

        let locked = nav.lock_target_pin(far_pin);
        assert_eq!(locked.id, "lock_1");
        assert!(!nav.skipped_ids().contains("lock_1"));
        assert!(!nav.blacklisted_ids().contains("lock_1"));
        assert!(nav.collected_ids().contains("unrelated_done"));
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("lock_1"));
        assert_eq!(nav.current_target_peek().map(|p| p.id.as_str()), Some("lock_1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("lock_1"));

        // Survives periodic set_pins both with coverage covering the locked pin and without coverage
        nav.set_pins(vec![near_pin.clone()], true, Some((-300.0, 0.0, 500.0)));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("lock_1"));
        nav.set_pins(vec![near_pin], true, None);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("lock_1"));

        // Resists proximity_takeover (near_1 is 3m away) and relock_after_jump (> 50m jump)
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g1.state, NavState::Tracking);
        assert_eq!(g1.target.as_ref().map(|p| p.id.as_str()), Some("lock_1"));
        assert!(g1.is_single_pin_locked);

        let g_jump = nav.compute_guidance(-2.0, 80.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_jump.target.as_ref().map(|p| p.id.as_str()), Some("lock_1"));
        assert!(g_jump.is_single_pin_locked);

        // Releases on mark_collected and falls back to near_1
        let after_collect = nav.mark_collected(None).expect("next target after collect");
        assert_eq!(after_collect.id, "near_1");
        assert!(nav.locked_target_pin().is_none());
        let g_after = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert!(!g_after.is_single_pin_locked);

        // Releases on skip_current and blacklist_current
        nav.lock_target_pin(make_pin("lock_skip", "Skip Lock", -120.0, 0.0));
        assert!(nav.locked_target_pin().is_some());
        let _ = nav.skip_current();
        assert!(nav.locked_target_pin().is_none());

        nav.lock_target_pin(make_pin("lock_bl", "BL Lock", -120.0, 0.0));
        assert!(nav.locked_target_pin().is_some());
        let _ = nav.blacklist_current();
        assert!(nav.locked_target_pin().is_none());

        // Cross-map single-pin lock reports Idle + Waypoint + route_target_map_id + is_single_pin_locked
        let mut enka_pin = make_pin("enka_1", "Rương Enkanomiya", 42.0, 84.0);
        enka_pin.map_id = 7;
        nav.lock_target_pin(enka_pin);
        let g_cross = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_cross.state, NavState::Idle);
        assert_eq!(g_cross.target.as_ref().map(|p| p.id.as_str()), Some("enka_1"));
        assert_eq!(g_cross.route_mode, NavRouteMode::Waypoint);
        assert_eq!(g_cross.route_target_map_id, Some(7));
        assert_eq!(g_cross.route_target_name, "Rương Enkanomiya");
        assert!(!g_cross.is_locked_on);
        assert!(g_cross.is_single_pin_locked);

        // clear_target_lock returns true once, then false
        assert!(nav.clear_target_lock());
        assert!(!nav.clear_target_lock());
        assert!(nav.locked_target_pin().is_none());
    }

    #[test]
    fn reset_route_progress_restores_all_stops_section_zero_and_waypoint_floor_guard() {
        use crate::route_doc::{RouteSection, RouteStop};

        let mut empty_nav = NavigationController::new();
        assert!(!empty_nav.reset_route_progress());

        let doc = RouteDocument {
            title: "Subterranean Run".to_owned(),
            map_id: 2,
            map_name: "Teyvat".to_owned(),
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Sec 1".to_owned(),
                    color: "#38bdf8".to_owned(),
                    anchor_teleport: None,
                    stops: vec![
                        RouteStop {
                            id: "wp_b1".to_owned(),
                            kind: RouteStopKind::Waypoint,
                            lat: 100.0,
                            lng: 100.0,
                            floor_id: Some("372".to_owned()),
                            floor_name: "B1".to_owned(),
                            is_underground: true,
                            name: "Tunnel Turn".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "c1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 110.0,
                            lng: 100.0,
                            name: "Scarab 1".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1)],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Sec 2".to_owned(),
                    color: "#4ade80".to_owned(),
                    anchor_teleport: None,
                    stops: vec![RouteStop {
                        id: "c2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 500.0,
                        lng: 500.0,
                        name: "Scarab 2".to_owned(),
                        ..Default::default()
                    }],
                    edges: Vec::new(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        nav.lock_target_pin(make_pin("pre_lock", "Pre Lock", 10.0, 10.0));
        assert!(nav.locked_target_pin().is_some());
        assert_eq!(nav.load_route_document(doc, None, &[]), Some(0));
        assert!(nav.locked_target_pin().is_none(), "load_route_document clears single-pin lock");

        // Player on different known floor "999" must NOT auto-pass waypoint on floor "372"
        let _ = nav.compute_guidance(100.0, 100.0, Some(0.0), 2, Some("999"), true, "TRACKING", "B2");
        assert!(nav.advance_route_on_position(2, 100.0, 100.0).is_none());
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp_b1"));

        // Player on matching floor "372" auto-passes waypoint, then stops at Collectible (manual only)
        let _ = nav.compute_guidance(100.0, 100.0, Some(0.0), 2, Some("372"), true, "TRACKING", "B1");
        let ev = nav
            .advance_route_on_position(2, 100.0, 100.0)
            .expect("matching floor auto-passes waypoint");
        assert_eq!(ev.passed_stop_id.as_deref(), Some("wp_b1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("c1"));
        assert!(nav.advance_route_on_position(2, 110.0, 100.0).is_none(), "collectible stays manual");

        // Collect c1, advance to section 1, skip c2, and lock an unrelated pin
        nav.mark_collected(Some("c1"));
        let _ = nav.check_and_advance_completed_section();
        assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(1));
        let _ = nav.skip_current();
        nav.lock_target_pin(make_pin("side_lock", "Side Lock", 15.0, 15.0));

        // Reset route progress restores all stops across all sections, section 0, and clears lock
        assert!(nav.reset_route_progress());
        assert!(nav.locked_target_pin().is_none());
        assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(0));
        assert!(!nav.collected_ids().contains("c1"));
        assert!(!nav.skipped_ids().contains("c2"));
        assert!(!nav.is_route_stop_done("wp_b1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp_b1"));

        // Plain route_queue reset without RouteDocument
        let mut qnav = NavigationController::new();
        qnav.set_route_queue(vec![
            make_pin("q1", "Q1", 10.0, 0.0),
            make_pin("q2", "Q2", 20.0, 0.0),
        ]);
        let _ = qnav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        let _ = qnav.mark_collected(None);
        assert_eq!(qnav.current_target().map(|p| p.id.as_str()), Some("q2"));
        assert!(qnav.reset_route_progress());
        assert_eq!(qnav.current_target().map(|p| p.id.as_str()), Some("q1"));
        assert_eq!(qnav.route_progress(), Some((1, 2)));
    }

    #[test]
    fn set_pins_filter_changed_drops_disabled_category_pin_outside_coverage() {
        let mut nav = NavigationController::new();
        // Initial push has a Snezhnaya Chest pin far away (320m > 260m coverage).
        let snezhnaya = make_pin("snez_1", "Snezhnaya Chest", 320.0, 0.0);
        nav.set_pins(vec![snezhnaya], false, Some((0.0, 0.0, 260.0)));
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("snez_1"));

        // Normal proximity push (filter_changed = false, coverage = Some(260)) retains out-of-window selected pin.
        nav.set_pins(vec![], false, Some((0.0, 0.0, 260.0)));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("snez_1"));

        // Filter-toggle push (filter_changed = true -> reset_order = true, coverage = None) drops disabled category pin immediately.
        nav.set_pins(vec![], true, None);
        assert!(
            nav.current_target().is_none(),
            "filter_changed push must drop disabled-category pin even outside coverage radius"
        );

        // Explicit target lock still survives a filter-toggle push.
        nav.lock_target_pin(make_pin("locked_1", "Locked Chest", 400.0, 0.0));
        nav.set_pins(vec![], true, None);
        assert_eq!(
            nav.current_target().map(|p| p.id.as_str()),
            Some("locked_1")
        );
    }

    #[test]
    fn set_pins_with_nearby_coverage_preserves_active_route_stops_and_metadata() {
        use crate::route_doc::{RouteDocument, RouteSection, RouteStop, RouteStopKind};

        let doc = RouteDocument {
            title: "Nod-Krai Route".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "Pillar of Embla".to_owned(),
                color: "#fde047".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "rt_tp".to_owned(),
                        kind: RouteStopKind::Teleport,
                        lat: 100.0,
                        lng: 100.0,
                        label_id: 3,
                        name: "Embla Waypoint".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "rt_wp".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 130.0,
                        lng: 110.0,
                        floor_id: Some("372".to_owned()),
                        floor_name: "B1".to_owned(),
                        is_underground: true,
                        name: "Cave Entry".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "rt_col".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 160.0,
                        lng: 120.0,
                        label_id: 17,
                        name: "Luxurious Chest".to_owned(),
                        note: "Behind ice wall".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        assert_eq!(nav.load_route_document(doc, None, &[]), Some(0));

        // 1. Empty `/nearby_pins` with coverage_radius covering all route stops (user did NOT enable sidebar filter)
        //    MUST NEVER evict active route stops or cause `NavState::Empty` ("No uncollected pins nearby").
        nav.set_pins(vec![], false, Some((120.0, 110.0, 260.0)));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("rt_tp"));
        let g = nav.compute_guidance(120.0, 110.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g.state, NavState::Tracking);
        assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("rt_tp"));

        // 2. Filter-changed `/nearby_pins` (`reset_order = true, coverage = None`) must also keep route stops intact.
        nav.set_pins(vec![], true, None);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("rt_tp"));

        // 3. Incoming plain nearby pin overlapping an active route stop ID must preserve route metadata
        //    so teleport/waypoint auto-pass and section indicators keep working.
        let mut overlap = make_pin("rt_wp", "Cave Entry", 130.0, 110.0);
        overlap.description = String::new();
        nav.set_pins(vec![overlap], false, Some((120.0, 110.0, 260.0)));
        let wp_pin = nav.pins_by_id.get("rt_wp").expect("rt_wp retained");
        assert_eq!(wp_pin.stop_kind.as_deref(), Some("waypoint"));
        assert_eq!(wp_pin.route_section_index, Some(0));
        assert_eq!(wp_pin.route_section_total, Some(1));
        assert_eq!(wp_pin.route_section_name.as_deref(), Some("Pillar of Embla"));
        assert_eq!(wp_pin.floor_id.as_deref(), Some("372"));

        // Teleport auto-pass still advances cleanly to `rt_wp`, then `rt_col`.
        let ev_tp = nav
            .advance_route_on_position(2, 100.0, 100.0)
            .expect("teleport stop should auto-pass");
        assert_eq!(ev_tp.passed_stop_id.as_deref(), Some("rt_tp"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("rt_wp"));
    }

    #[test]
    fn clear_user_locks_releases_cycle_and_cross_floor_locks_and_restores_proximity_takeover() {
        let near = make_pin("near", "Near Chest", 0.0, 0.0);
        let far = make_pin("far", "Far Chest", -60.0, 0.0);
        let mut ug = make_pin("ug", "Cave Chest", -15.0, 0.0);
        ug.floor_id = Some("372".to_owned());
        ug.is_underground = true;

        let mut nav = NavigationController::with_pins(vec![near.clone(), far.clone(), ug]);
        let g0 = nav.compute_guidance(-5.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g0.target.as_ref().map(|p| p.id.as_str()), Some("near"));
        assert!(nav.user_locked_id().is_none());

        // Web `next` (next_target) picks the farther pin via user_locked_id (no target_lock_pin).
        let cycled = nav.next_target().expect("next target");
        assert_eq!(cycled.id, "far");
        assert_eq!(nav.user_locked_id(), Some("far"));
        assert!(nav.locked_target_pin().is_none());

        // Narrow clear_target_lock leaves cycle lock untouched (internal callers depend on this).
        assert!(!nav.clear_target_lock());
        assert_eq!(nav.user_locked_id(), Some("far"));

        // While locked, walking next to `near` does NOT trigger proximity_takeover.
        let g_locked = nav.compute_guidance(-1.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_locked.target.as_ref().map(|p| p.id.as_str()), Some("far"));

        // Cancel user locks -> clears user_locked_id and reports true once, then false.
        assert!(nav.clear_user_locks());
        assert!(!nav.clear_user_locks());
        assert!(nav.user_locked_id().is_none());

        // Moving next to `near` now triggers proximity_takeover.
        let g_after = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_after.target.as_ref().map(|p| p.id.as_str()), Some("near"));

        // Cross-floor cycle (`prev_target` wraps to `ug`) sets both user_locked_id and pinned_override_id.
        let cross = nav.prev_target().expect("cross-floor prev target");
        assert_eq!(cross.id, "ug");
        assert_eq!(nav.user_locked_id(), Some("ug"));
        assert_eq!(nav.pinned_override_id.as_deref(), Some("ug"));
        assert!(nav.clear_user_locks());
        assert!(nav.user_locked_id().is_none());
        assert!(nav.pinned_override_id.is_none());
        let g_surface = nav.compute_guidance(-2.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g_surface.target.as_ref().map(|p| p.id.as_str()), Some("near"));

        // Explicit single-pin lock is also cleared by clear_user_locks.
        nav.lock_target_pin(far);
        assert!(nav.locked_target_pin().is_some());
        assert!(nav.clear_user_locks());
        assert!(nav.locked_target_pin().is_none());
        assert!(nav.user_locked_id().is_none());
        assert!(!nav.clear_user_locks());
    }

    fn line_of_pins() -> NavigationController {
        NavigationController::with_pins(vec![
            make_pin("near", "Near Chest", 0.0, 0.0),
            make_pin("mid", "Mid Chest", -30.0, 0.0),
            make_pin("far", "Far Chest", -60.0, 0.0),
        ])
    }

    /// Alt+E: the first press locks the pin already shown (so the current pin can be locked at
    /// all), later presses move the lock along the pins.
    #[test]
    fn lock_or_cycle_target_locks_shown_pin_first_then_moves_lock() {
        let mut nav = line_of_pins();
        let g0 = nav.compute_guidance(-5.0, 0.0, None, 2, None, false, "TRACKING", "");
        assert_eq!(g0.target.as_ref().map(|p| p.id.as_str()), Some("near"));

        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("near".to_owned()));
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("near"));
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("mid".to_owned()));
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("mid"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("mid"));

        // The lock holds while walking right past another pin.
        let g = nav.compute_guidance(0.0, 0.5, None, 2, None, false, "TRACKING", "");
        assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("mid"));
    }

    /// A lock (web Navigate or Alt+E) wins over the selection, so web `next`/`prev` must move
    /// the lock too; before, cycling while locked changed nothing on screen.
    #[test]
    fn web_next_prev_move_an_existing_lock() {
        let mut nav = line_of_pins();
        let _ = nav.compute_guidance(-5.0, 0.0, None, 2, None, false, "TRACKING", "");
        nav.lock_target_pin(make_pin("near", "Near Chest", 0.0, 0.0));

        assert_eq!(nav.next_target().map(|p| p.id.clone()), Some("mid".to_owned()));
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("mid"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("mid"));
        assert_eq!(nav.prev_target().map(|p| p.id.clone()), Some("near".to_owned()));
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("near"));

        // Without a lock, web next stays a plain selection.
        assert!(nav.clear_user_locks());
        let _ = nav.next_target();
        assert!(nav.locked_target_pin().is_none());
    }

    /// Cancel lock (Alt+F2) returns to the nearest pin at once. Before, the old pick stayed the
    /// target until a later proximity takeover, which never fires when the old pick is ahead and
    /// the nearest pin behind.
    #[test]
    fn clear_user_locks_reselects_nearest_without_waiting_for_takeover() {
        let mut nav = line_of_pins();
        let _ = nav.compute_guidance(-5.0, 0.0, None, 2, None, false, "TRACKING", "");
        let _ = nav.lock_or_cycle_target();
        let _ = nav.lock_or_cycle_target();
        let _ = nav.lock_or_cycle_target();
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("far"));

        // Standing between mid and far, much closer to mid.
        let _ = nav.compute_guidance(-33.0, 0.0, None, 2, None, false, "TRACKING", "");
        assert!(nav.clear_user_locks());
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("mid"));
    }

    /// Routes keep their own order: Alt+E only steps the route and never locks a stop.
    #[test]
    fn lock_or_cycle_target_only_steps_in_route_mode() {
        let mut nav = line_of_pins();
        nav.set_route_queue(vec![
            make_pin("near", "Near Chest", 0.0, 0.0),
            make_pin("mid", "Mid Chest", -30.0, 0.0),
            make_pin("far", "Far Chest", -60.0, 0.0),
        ]);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("near"));
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("mid".to_owned()));
        assert!(nav.locked_target_pin().is_none());
        // Unlocking keeps the route position instead of jumping to the nearest pin.
        assert!(nav.clear_user_locks());
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("mid"));
    }

    /// Player at the origin; heading 0° looks north (negative lat). `back` is the nearest pin, so
    /// it is the one shown before any press.
    fn pins_around_player() -> NavigationController {
        NavigationController::with_pins(vec![
            make_pin("back", "Behind", 10.0, 0.0),
            make_pin("side", "East", 0.0, 20.0),
            make_pin("ahead_mid", "North 30", -30.0, 0.0),
            make_pin("ahead_far", "North 50", -50.0, 3.0),
            make_pin("ahead_wide", "North-West 40", -30.0, -25.0),
        ])
    }

    fn press_ids(nav: &mut NavigationController, presses: usize) -> Vec<String> {
        (0..presses)
            .map(|_| nav.lock_or_cycle_target().map(|p| p.id).unwrap_or_default())
            .collect()
    }

    /// Alt+E walks the pins ahead of the camera near to far, then the pins around, then wraps.
    #[test]
    fn alt_e_cycles_pins_ahead_first_then_pins_around() {
        let mut nav = pins_around_player();
        let g = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("back"));
        assert_eq!(
            press_ids(&mut nav, 6),
            ["back", "ahead_mid", "ahead_wide", "ahead_far", "side", "back"],
        );
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("back"));
    }

    /// Each round of presses visits every pin exactly once, wherever the camera points.
    #[test]
    fn alt_e_round_visits_every_pin_once_for_any_heading() {
        for heading in [None, Some(0.0), Some(90.0), Some(200.0), Some(359.0)] {
            let mut nav = pins_around_player();
            let _ = nav.compute_guidance(0.0, 0.0, heading, 2, None, false, "TRACKING", "");
            let round = press_ids(&mut nav, 6);
            assert_eq!(round[0], round[5], "heading={heading:?} round={round:?}");
            let mut seen = round[..5].to_vec();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), 5, "heading={heading:?} round={round:?}");
        }
    }

    /// Without a heading the order is plain distance: nothing counts as ahead.
    #[test]
    fn alt_e_without_heading_cycles_by_distance() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, None, 2, None, false, "TRACKING", "");
        assert_eq!(
            press_ids(&mut nav, 5),
            ["back", "side", "ahead_mid", "ahead_wide", "ahead_far"],
        );
    }

    /// Small camera wobble keeps the order.
    #[test]
    fn alt_e_order_holds_through_small_camera_wobble() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 2), ["back", "ahead_mid"]);
        let _ = nav.compute_guidance(0.0, 0.5, Some(-25.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 1), ["ahead_wide"]);
    }

    /// Turning the camera mid-run pulls the pins now in view forward, but only among the pins not
    /// visited yet: turning back toward a pin just stepped past does not return to it.
    #[test]
    fn alt_e_camera_turn_reorders_only_unvisited_pins() {
        // Without a turn the run would go on to ahead_wide.
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 2), ["back", "ahead_mid"]);
        // Looking east: side, the only unvisited pin there, comes next.
        let _ = nav.compute_guidance(0.0, 0.0, Some(90.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 1), ["side"]);
        // Looking back south at `back` (already visited): the run moves on by distance instead.
        let _ = nav.compute_guidance(0.0, 0.0, Some(180.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 3), ["ahead_wide", "ahead_far", "back"]);
    }

    /// However the camera swings between presses, one run visits every pin exactly once.
    #[test]
    fn alt_e_run_never_repeats_a_pin_while_the_camera_swings() {
        for headings in [
            [0.0, 180.0, 0.0, 180.0, 0.0],
            [90.0, 270.0, 45.0, 225.0, 135.0],
            [350.0, 10.0, 200.0, 330.0, 100.0],
        ] {
            let mut nav = pins_around_player();
            let mut picks = Vec::new();
            for h in headings {
                let _ = nav.compute_guidance(0.0, 0.0, Some(h), 2, None, false, "TRACKING", "");
                picks.extend(press_ids(&mut nav, 1));
            }
            let mut uniq = picks.clone();
            uniq.sort();
            uniq.dedup();
            assert_eq!(uniq.len(), 5, "headings={headings:?} picks={picks:?}");
        }
    }

    /// A heading lost for a moment (map or menu open) keeps the last one, so the order holds.
    #[test]
    fn alt_e_lost_heading_keeps_the_order() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 2), ["back", "ahead_mid"]);
        let _ = nav.compute_guidance(0.0, 0.0, None, 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 1), ["ahead_wide"]);
    }

    /// Walking on starts a new run from the locked pin, sorted for the new spot.
    #[test]
    fn alt_e_walking_on_starts_a_new_run() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 2), ["back", "ahead_mid"]);
        // 30 m north, onto ahead_mid: ahead_far is the only pin still ahead.
        let _ = nav.compute_guidance(-30.0, 0.5, Some(10.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 1), ["ahead_far"]);
    }

    /// New pins arriving mid-run join the unvisited ones; visited pins are not repeated.
    #[test]
    fn alt_e_new_pins_mid_run_join_the_unvisited_pins() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 2), ["back", "ahead_mid"]);
        let mut pins: Vec<NavPin> = ["back", "side", "ahead_mid", "ahead_far", "ahead_wide"]
            .iter()
            .filter_map(|id| nav.pins_by_id.get(*id).cloned())
            .collect();
        pins.push(make_pin("ahead_new", "North 35", -35.0, 1.0));
        nav.set_pins(pins, false, None);
        assert_eq!(nav.locked_target_pin().map(|p| p.id.as_str()), Some("ahead_mid"));
        assert_eq!(
            press_ids(&mut nav, 5),
            ["ahead_new", "ahead_wide", "ahead_far", "side", "back"],
        );
    }

    /// After Cancel lock the next run starts again from the nearest pin, in view order.
    #[test]
    fn alt_e_after_unlock_starts_again_from_the_nearest_pin() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 3), ["back", "ahead_mid", "ahead_wide"]);
        assert!(nav.clear_user_locks());
        assert_eq!(press_ids(&mut nav, 3), ["back", "ahead_mid", "ahead_wide"]);
    }

    /// A target set some other way (web Navigate) starts a new run of presses from that pin.
    #[test]
    fn alt_e_after_web_lock_starts_from_the_web_pin() {
        let mut nav = pins_around_player();
        let _ = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(press_ids(&mut nav, 3), ["back", "ahead_mid", "ahead_wide"]);
        nav.lock_target_pin(make_pin("side", "East", 0.0, 20.0));
        assert_eq!(press_ids(&mut nav, 2), ["ahead_mid", "ahead_wide"]);
    }

    #[test]
    fn sync_route_marked_ids_updates_only_route_collectibles_and_advances_target() {
        use crate::route_doc::{RouteSection, RouteSource, RouteStop};
        let doc = RouteDocument {
            title: "AppSample Test Route".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "appsample".to_owned(),
                path_id: Some("100000076".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "Section 1".to_owned(),
                color: "#fde047".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "appsample:103581".to_owned(),
                        kind: RouteStopKind::Teleport,
                        lat: 100.0,
                        lng: 100.0,
                        label_id: 3,
                        name: "Teleport".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "appsample:103998".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 115.0,
                        lng: 105.0,
                        label_id: 845,
                        name: "Monster 1".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "appsample:103999".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 125.0,
                        lng: 110.0,
                        label_id: 845,
                        name: "Monster 2".to_owned(),
                        ..Default::default()
                    },
                ],
                edges: vec![(0, 1), (1, 2)],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        nav.collected_ids.insert("unrelated_pin".to_owned());
        assert_eq!(nav.load_route_document(doc, None, &[]), Some(0));

        // Teleport auto-passes -> targets Monster 1.
        let _ = nav.advance_route_on_position(2, 100.0, 100.0);
        assert_eq!(
            nav.current_target().map(|p| p.id.as_str()),
            Some("appsample:103998")
        );

        // Mark Monster 1 via web sync -> advances target to Monster 2, preserves unrelated pin.
        assert!(nav.sync_route_marked_ids(&["appsample:103998".to_owned()]));
        assert!(nav.collected_ids.contains("unrelated_pin"));
        assert!(nav.is_route_stop_done("appsample:103998"));
        assert_eq!(
            nav.current_target().map(|p| p.id.as_str()),
            Some("appsample:103999")
        );

        // Repeated identical call is a no-op.
        assert!(!nav.sync_route_marked_ids(&["appsample:103998".to_owned()]));

        // Unmark Monster 1 -> rewinds target back to Monster 1.
        assert!(nav.sync_route_marked_ids(&[]));
        assert!(nav.collected_ids.contains("unrelated_pin"));
        assert!(!nav.is_route_stop_done("appsample:103998"));
        assert_eq!(
            nav.current_target().map(|p| p.id.as_str()),
            Some("appsample:103998")
        );
    }

    #[test]
    fn step_route_section_wraps_handles_edge_cases_and_prevents_immediate_snap_bounce() {
        use crate::route_doc::{RouteSection, RouteStop};
        let mut nav = NavigationController::new();
        assert_eq!(nav.step_route_section(1), RouteSectionStepResult::NoRoute);
        assert_eq!(nav.step_route_section(-1), RouteSectionStepResult::NoRoute);

        let single_doc = RouteDocument {
            title: "Single Section".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "Only Section".to_owned(),
                stops: vec![RouteStop {
                    id: "c1".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 0.0,
                    lng: 0.0,
                    name: "Chest 1".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(nav.load_route_document(single_doc, None, &[]), Some(0));
        assert_eq!(
            nav.step_route_section(1),
            RouteSectionStepResult::SingleSection {
                section_index: 0,
                section_name: "Only Section".to_owned(),
            }
        );

        let multi_doc = RouteDocument {
            title: "Three Sections".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Mondstadt".to_owned(),
                    stops: vec![RouteStop {
                        id: "p1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 0.0,
                        lng: 0.0,
                        name: "Chest A".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Liyue".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "p2a".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1000.0,
                            lng: 0.0,
                            name: "Chest B1".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "p2b".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1020.0,
                            lng: 0.0,
                            name: "Chest B2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                RouteSection {
                    index: 2,
                    name: "Inazuma".to_owned(),
                    stops: vec![RouteStop {
                        id: "p3".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 2000.0,
                        lng: 0.0,
                        name: "Chest C".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        nav.collected_ids.insert("p2a".to_owned());
        assert_eq!(nav.load_route_document(multi_doc, Some(0), &[]), Some(0));

        // Player is standing right on Section 1's stop (0, 0), and has an active single-pin lock.
        let _ = nav.advance_route_on_position(2, 0.0, 0.0);
        nav.lock_target_pin(make_pin("locked_9", "Far Locked", -500.0, 0.0));
        assert!(nav.locked_target_pin().is_some());

        // Forward: 0 -> 1 clears target lock and reports section progress (1/2).
        assert_eq!(
            nav.step_route_section(1),
            RouteSectionStepResult::Switched {
                section_index: 1,
                section_total: 3,
                section_name: "Liyue".to_owned(),
                done: 1,
                total: 2,
                lock_cleared: true,
            }
        );
        assert!(nav.locked_target_pin().is_none());
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("p2b"));

        // Standing still or walking slightly near (0, 0) must NOT auto-snap back to Section 1.
        assert!(nav.advance_route_on_position(2, 10.0, 0.0).is_none());
        assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(1));

        // Moving/teleporting > 120u directly onto Section 3 (2000, 0) clears the manual anchor
        // and allows normal out-of-order snapping to Section 3.
        let snap_ev = nav
            .advance_route_on_position(2, 2005.0, 0.0)
            .expect("should snap after moving >120u to section 3");
        assert_eq!(snap_ev.snapped_from_section, Some(1));
        assert_eq!(snap_ev.section_index, 2);

        // Wrap-around forward 2 -> 0, then backward 0 -> 2 -> 1.
        assert_eq!(
            nav.step_route_section(1),
            RouteSectionStepResult::Switched {
                section_index: 0,
                section_total: 3,
                section_name: "Mondstadt".to_owned(),
                done: 0,
                total: 1,
                lock_cleared: false,
            }
        );
        assert_eq!(
            nav.step_route_section(-1),
            RouteSectionStepResult::Switched {
                section_index: 2,
                section_total: 3,
                section_name: "Inazuma".to_owned(),
                done: 0,
                total: 1,
                lock_cleared: false,
            }
        );
        assert_eq!(
            nav.step_route_section(-1),
            RouteSectionStepResult::Switched {
                section_index: 1,
                section_total: 3,
                section_name: "Liyue".to_owned(),
                done: 1,
                total: 2,
                lock_cleared: false,
            }
        );
    }

    #[test]
    fn shared_teleport_cross_section_undo_and_provider_switch_preserve_route() {
        use crate::route_doc::{RouteSection, RouteStop};
        let doc = RouteDocument {
            title: "Shared TP Route".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Sec 1".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "tp_shared".to_owned(),
                            kind: RouteStopKind::Teleport,
                            lat: 0.0,
                            lng: 0.0,
                            name: "TP".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "c1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 50.0,
                            lng: 0.0,
                            name: "Item 1".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Sec 2".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "tp_shared".to_owned(),
                            kind: RouteStopKind::Teleport,
                            lat: 0.0,
                            lng: 0.0,
                            name: "TP".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "c2".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 100.0,
                            lng: 0.0,
                            name: "Item 2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        assert_eq!(nav.load_route_document(doc, None, &[]), Some(0));
        let _ = nav.advance_route_on_position(2, 5.0, 0.0);
        assert!(nav.is_route_stop_done("tp_shared"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("c1"));

        // Collecting c1 and auto-advancing to Sec 2 must NOT skip Sec 2's shared teleport.
        nav.mark_collected(Some("c1"));
        let done_ev = nav.check_and_advance_completed_section().expect("advance S1 -> S2");
        assert_eq!(done_ev.next_section_index, Some(1));
        assert!(!nav.is_route_stop_done("tp_shared"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("tp_shared"));

        // Auto-advance must also anchor against snap-bounce back to S1/S2 when another section is nearby,
        // and Undo restores Sec 1 + re-selects c1.
        nav.undo();
        assert_eq!(nav.active_route_section_index(), Some(0));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("c1"));

        // Switching map provider tab preserves active route queue rather than leaving HUD Idle.
        nav.clear_for_provider_switch();
        assert_eq!(nav.active_route_section_index(), Some(0));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("c1"));

        // Marking c1 and viewing completed section exposes section completion metadata.
        nav.mark_collected(Some("c1"));
        let g = nav.compute_guidance(50.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        assert_eq!(g.state, NavState::Idle);
        assert_eq!(g.route_section_done, 1);
        assert_eq!(g.route_section_total, 1);
        assert_eq!(g.route_section_count, 2);
    }

    #[test]
    fn manual_unmark_reconciles_nearby_pins_with_grace_and_confirmation() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(100));
        let clock_ref = now.clone();
        let mut nav = NavigationController::with_clock(move || {
            clock_ref.load(std::sync::atomic::Ordering::Relaxed) as f64
        });
        let p1 = NavPin {
            id: "pin_1".to_owned(),
            name: "Anemoculus 1".to_owned(),
            lat: 10.0,
            lng: 20.0,
            map_id: 2,
            ..Default::default()
        };
        let p2 = NavPin {
            id: "pin_2".to_owned(),
            name: "Anemoculus 2".to_owned(),
            lat: 30.0,
            lng: 40.0,
            map_id: 2,
            ..Default::default()
        };
        nav.set_pins(vec![p1.clone(), p2.clone()], true, Some((10.0, 20.0, 200.0)));
        nav.mark_collected(Some("pin_1"));
        assert!(nav.collected_ids.contains("pin_1"));

        // 1. Stale /nearby_pins 1s after mark must NOT flicker pin_1 back.
        now.store(101, std::sync::atomic::Ordering::Relaxed);
        nav.set_pins(vec![p1.clone(), p2.clone()], false, Some((10.0, 20.0, 200.0)));
        assert!(nav.collected_ids.contains("pin_1"));

        // 2. Once web confirms pin_1 is gone from unmarked /nearby_pins inside coverage,
        // manually unmarking pin_1 restores it immediately even before grace expires.
        nav.set_pins(vec![p2.clone()], false, Some((10.0, 20.0, 200.0)));
        assert!(nav.collected_ids.contains("pin_1"));
        now.store(102, std::sync::atomic::Ordering::Relaxed);
        nav.set_pins(vec![p1.clone(), p2.clone()], false, Some((10.0, 20.0, 200.0)));
        assert!(!nav.collected_ids.contains("pin_1"));
        assert!(nav.current_target().is_some());

        // 3. Re-mark pin_1 and verify grace holds across laggy/throttled extension waits (>10s),
        // then clears once MANUAL_UNMARK_GRACE_SECS (15s) expires without confirmation;
        // stale skip/blacklist stay unaffected.
        nav.mark_collected(Some("pin_1"));
        nav.skipped_ids.insert("pin_2".to_owned());
        now.store(112, std::sync::atomic::Ordering::Relaxed);
        nav.set_pins(vec![p1.clone(), p2.clone()], false, Some((10.0, 20.0, 200.0)));
        assert!(nav.collected_ids.contains("pin_1"));
        now.store(118, std::sync::atomic::Ordering::Relaxed);
        nav.set_pins(vec![p1.clone(), p2.clone()], false, Some((10.0, 20.0, 200.0)));
        assert!(!nav.collected_ids.contains("pin_1"));
        assert!(nav.skipped_ids.contains("pin_2"));

        // 4. Local-only marks stay collected even after grace expires.
        nav.mark_collected(Some("pin_1"));
        nav.mark_local_only_collected("pin_1");
        now.store(135, std::sync::atomic::Ordering::Relaxed);
        nav.set_pins(vec![p1, p2], false, Some((10.0, 20.0, 200.0)));
        assert!(nav.collected_ids.contains("pin_1"));
    }

    #[test]
    fn manual_unmark_reconciles_lan_pins_and_ignores_skipped() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(50));
        let clock_ref = now.clone();
        let mut nav = NavigationController::with_clock(move || {
            clock_ref.load(std::sync::atomic::Ordering::Relaxed) as f64
        });
        let p1 = NavPin {
            id: "lan_1".to_owned(),
            name: "Dendroculus".to_owned(),
            lat: 10.0,
            lng: 20.0,
            map_id: 2,
            ..Default::default()
        };
        nav.set_pins(vec![p1], true, None);
        nav.mark_collected(Some("lan_1"));

        // Stale unmarked status at +1s ignored.
        now.store(51, std::sync::atomic::Ordering::Relaxed);
        assert!(!nav.reconcile_web_pin_states([("lan_1", false)]));
        assert!(nav.collected_ids.contains("lan_1"));

        // Confirmed marked=true -> then manual unmark=false immediately restores at +2s.
        assert!(!nav.reconcile_web_pin_states([("lan_1", true)]));
        now.store(52, std::sync::atomic::Ordering::Relaxed);
        assert!(nav.reconcile_web_pin_states([("lan_1", false)]));
        assert!(!nav.collected_ids.contains("lan_1"));
    }

    #[test]
    fn farm_auto_pass_collectibles_respects_provider_floor_and_undo() {
        use crate::route_doc::{RouteSection, RouteSource, RouteStop};

        // 1. BetterGI repeatable farm route auto-passes matching floor collectibles <= 11m
        let farm_doc = RouteDocument {
            title: "Farm Artifacts".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "bgi:1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 100.0,
                        lng: 100.0,
                        floor_id: Some("372".to_owned()),
                        is_underground: true,
                        name: "Spot 1".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 140.0,
                        lng: 100.0,
                        name: "Spot 2".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        assert!(!nav.auto_pass_farm_collectibles(), "default in unit controller stays false");
        nav.set_auto_pass_farm_collectibles(true);
        nav.load_route_document(farm_doc, None, &[]);

        // Mismatched floor blocks auto-pass
        assert!(
            nav.advance_route_on_position_on_floor(2, 102.0, 100.0, Some("999"))
                .is_none()
        );
        // Matching floor at 8m stays manual (threshold tightened to 5m)
        assert!(
            nav.advance_route_on_position_on_floor(2, 108.0, 100.0, Some("372"))
                .is_none()
        );
        // Matching floor within 5m auto-passes & pushes Undo history
        let ev = nav
            .advance_route_on_position_on_floor(2, 104.5, 100.0, Some("372"))
            .expect("matching floor auto-passes farm collectible");
        assert_eq!(ev.passed_kind, Some(RouteStopKind::Collectible));
        assert_eq!(ev.passed_stop_id.as_deref(), Some("bgi:1"));
        assert!(nav.collected_ids().contains("bgi:1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("bgi:2"));

        // Export & restore progress roundtrip
        let (sec_idx, col, passed, total) = nav.export_route_progress().expect("export progress");
        assert_eq!((sec_idx, total), (0, 2));
        assert_eq!(col, vec!["bgi:1".to_owned()]);
        assert!(passed.is_empty());

        // Undo reverts auto-passed collectible
        nav.undo();
        assert!(!nav.collected_ids().contains("bgi:1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("bgi:1"));

        // 2. HoYoLAB / AppSample 1-time pin routes must NEVER auto-pass collectibles
        let hl_doc = RouteDocument {
            title: "HoYoLAB Chests".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "hoyolab".to_owned(),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![RouteStop {
                    id: "12345".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 100.0,
                    lng: 100.0,
                    name: "Chest 1".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        nav.load_route_document(hl_doc, None, &[]);
        assert!(
            nav.advance_route_on_position_on_floor(2, 100.0, 100.0, None)
                .is_none(),
            "HoYoLAB collectibles must remain manual even with auto_pass_farm_collectibles=true"
        );
    }

    #[test]
    fn wave3_upsert_synthetic_pin_and_caps_enforce_bounds() {
        let mut t = 0.0_f64;
        let clock_t = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let ct = Arc::clone(&clock_t);
        let mut nav = NavigationController::with_clock(move || {
            f64::from_bits(ct.load(std::sync::atomic::Ordering::Acquire))
        });

        // 1. upsert_synthetic_pin inserts in O(1), updates existing, and enforces MAX_NAV_PINS (15_000)
        for i in 0..MAX_NAV_PINS {
            assert!(nav.upsert_synthetic_pin(make_pin(&format!("s_{i}"), "S", i as f64, 0.0)));
        }
        assert!(!nav.upsert_synthetic_pin(make_pin("overflow_pin", "X", 0.0, 0.0)));
        assert!(nav.upsert_synthetic_pin(make_pin("s_0", "Updated", 1.0, 2.0)));
        assert_eq!(nav.pins_by_id.len(), MAX_NAV_PINS);

        // lock_target_pin keeps pins_by_id <= MAX_NAV_PINS
        let locked = nav.lock_target_pin(make_pin("lock_new", "Locked", 5.0, 6.0));
        assert_eq!(locked.id, "lock_new");
        assert!(nav.pins_by_id.len() <= MAX_NAV_PINS);

        // 2. history & collected_ids & protect_pin caps
        for i in 0..(MAX_NAV_HISTORY + 200) {
            nav.mark_collected(Some(&format!("s_{i}")));
        }
        assert!(nav.history.len() <= MAX_NAV_HISTORY);

        for i in 0..(MAX_PROTECTED_PINS + 100) {
            t += 0.01;
            clock_t.store(t.to_bits(), std::sync::atomic::Ordering::Release);
            nav.protect_pin(&format!("p_{i}"), 1.0);
        }
        assert!(nav.protected_until.len() <= MAX_PROTECTED_PINS);

        let over_ids: Vec<String> = (0..(MAX_COLLECTED_IDS + 200)).map(|i| format!("c_{i}")).collect();
        let nav_col = NavigationController::new().with_collected_ids(over_ids);
        assert!(nav_col.collected_ids.len() <= MAX_COLLECTED_IDS);
    }

    #[test]
    fn route_manual_detour_locks_cycles_and_returns_to_exact_route_stop() {
        let mut nav = NavigationController::new();
        let route_doc = RouteDocument {
            map_id: 2,
            map_name: "Teyvat".to_owned(),
            sections: vec![crate::route_doc::RouteSection {
                index: 0,
                name: "Sec 1".to_owned(),
                stops: vec![
                    crate::route_doc::RouteStop {
                        id: "r1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 100.0,
                        lng: 100.0,
                        name: "Route Flower 1".to_owned(),
                        ..Default::default()
                    },
                    crate::route_doc::RouteStop {
                        id: "r2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 160.0,
                        lng: 100.0,
                        name: "Route Flower 2".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        nav.load_route_document(route_doc, None, &[]);
        nav.set_pins(
            vec![
                make_pin("chest_1", "Luxurious Chest", 10.0, 6.0),
                make_pin("chest_2", "Exquisite Chest", 15.0, 20.0),
            ],
            false,
            None,
        );

        let g0 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g0.target.as_ref().unwrap().id, "r1");
        assert_eq!(g0.route_section_label, "S1");
        assert_eq!(g0.route_step, Some(1));

        // 1. Alt+V locks nearest off-route chest without disturbing route stop index or prefixing S1.
        let r1 = nav.detour_lock_or_cycle_nearby_pin();
        assert!(matches!(r1, DetourLockResult::Locked(ref p) if p.id == "chest_1"));
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g1.target.as_ref().unwrap().id, "chest_1");
        assert!(g1.is_single_pin_locked);
        assert_eq!(g1.route_section_label, "");
        assert_eq!(g1.route_step, None);
        assert_eq!(g1.route_total, None);

        // 2. Second Alt+V cycles to second nearby chest; Alt+E cleanly returns to paused r1.
        let r2 = nav.detour_lock_or_cycle_nearby_pin();
        assert!(matches!(r2, DetourLockResult::Cycled(ref p) if p.id == "chest_2"));
        let ret = nav.lock_or_cycle_target().unwrap();
        assert_eq!(ret.id, "r1");
        assert!(nav.locked_target_pin().is_none());

        // 3. Re-detour to chest_1, mark collected (Alt+F): returns straight to r1 (still step 1/2!).
        assert!(matches!(
            nav.detour_lock_or_cycle_nearby_pin(),
            DetourLockResult::Locked(ref p) if p.id == "chest_1"
        ));
        assert_eq!(nav.current_target().unwrap().id, "chest_1");
        nav.mark_collected(None);
        assert!(nav.collected_ids.contains("chest_1"));
        let g_back = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_back.target.as_ref().unwrap().id, "r1");
        assert_eq!(g_back.route_section_label, "S1");
        assert_eq!(g_back.route_step, Some(1));
    }

    #[test]
    fn route_auto_detour_hysteresis_dismissal_and_route_clearance() {
        let mut nav = NavigationController::new();
        nav.set_auto_detour_nearby(true);
        let route_doc = RouteDocument {
            map_id: 2,
            map_name: "Teyvat".to_owned(),
            sections: vec![crate::route_doc::RouteSection {
                index: 0,
                name: "Sec 1".to_owned(),
                stops: vec![crate::route_doc::RouteStop {
                    id: "r_far".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 35.0,
                    lng: 0.0,
                    name: "Route Stop".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        nav.load_route_document(route_doc, None, &[]);
        nav.set_pins(
            vec![make_pin("chest_near", "Common Chest", 0.0, 12.0)],
            false,
            None,
        );

        // Route stop is at x=35 (35m > 25m clearance) and chest is 12m (<= 15m enter): detours.
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g1.target.as_ref().unwrap().id, "chest_near");
        assert_eq!(g1.route_section_label, "");
        assert_eq!(nav.current_target().unwrap().id, "chest_near");

        // Walking out to 18m from chest (dist=18 <= 20m exit hysteresis, route=39.2m): keeps chest.
        let g_keep = nav.compute_guidance(0.0, -6.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_keep.target.as_ref().unwrap().id, "chest_near");

        // Alt+F2 dismisses chest_near cleanly without re-attaching while still nearby.
        assert!(nav.clear_user_locks());
        let g_dism = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_dism.target.as_ref().unwrap().id, "r_far");

        // Walk > 40m away from chest_near to reset dismissal, then walk back within 15m -> re-arms.
        let _ = nav.compute_guidance(-45.0, 12.0, Some(0.0), 2, None, false, "TRACKING", "G");
        let g_re = nav.compute_guidance(0.0, 2.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_re.target.as_ref().unwrap().id, "chest_near");

        // Walking close to route stop (<= 22m, e.g. lat=20, lng=12 -> dist_route=19.2m <= 22m): clears back to route.
        let g_rt = nav.compute_guidance(20.0, 12.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_rt.target.as_ref().unwrap().id, "r_far");
    }

    #[test]
    fn focus_mode_tracks_only_starred_category_and_ignores_closer_unstarred_chests() {
        let mut nav = NavigationController::new();
        let mut oculus = make_pin("oc_far", "Anemoculus", 120.0, 0.0);
        oculus.label_id = Some(5);
        let mut chest = make_pin("ch_near", "Common Chest", 20.0, 0.0);
        chest.label_id = Some(17);
        nav.set_pins(vec![chest, oculus], false, None);

        // Unfiltered free-roam picks the closer chest.
        let g0 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g0.target.as_ref().unwrap().id, "ch_near");
        assert!(!g0.focus_active);

        // Starring id:5 switches straight to the farther oculus and keeps focus across ticks.
        assert!(nav.set_focus_keys(vec!["id:5".to_owned()]));
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g1.target.as_ref().unwrap().id, "oc_far");
        assert!(g1.focus_active);
        assert!(!g1.is_detour_target);

        // Alt+E cycles only within starred category.
        assert_eq!(nav.lock_or_cycle_target().unwrap().id, "oc_far");
        assert!(nav.clear_user_locks());

        // Clearing focus restores normal free-roam nearest selection.
        assert!(nav.set_focus_keys(Vec::<String>::new()));
        let g2 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g2.target.as_ref().unwrap().id, "ch_near");
        assert!(!g2.focus_active);
    }

    #[test]
    fn focus_mode_alt_v_detour_cycles_unstarred_pins_and_returns_on_mark_or_unlock() {
        let mut nav = NavigationController::new();
        let mut oculus = make_pin("oc_main", "Geoculus", 90.0, 0.0);
        oculus.label_id = Some(6);
        let mut ch1 = make_pin("ch_1", "Common Chest", 8.0, 0.0);
        ch1.label_id = Some(17);
        let mut ch2 = make_pin("ch_2", "Exquisite Chest", 14.0, 0.0);
        ch2.label_id = Some(44);
        nav.set_pins(vec![oculus, ch1, ch2], false, None);
        assert!(nav.set_focus_keys(vec!["id:6".to_owned()]));

        let g0 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g0.target.as_ref().unwrap().id, "oc_main");

        // Alt+V locks nearest unstarred chest, second Alt+V cycles to ch_2.
        assert!(matches!(
            nav.detour_lock_or_cycle_nearby_pin(),
            DetourLockResult::Locked(ref p) if p.id == "ch_1"
        ));
        let gd = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(gd.target.as_ref().unwrap().id, "ch_1");
        assert!(gd.is_detour_target);
        assert!(matches!(
            nav.detour_lock_or_cycle_nearby_pin(),
            DetourLockResult::Cycled(ref p) if p.id == "ch_2"
        ));

        // Alt+E returns cleanly to primary focused pin.
        assert_eq!(nav.lock_or_cycle_target().unwrap().id, "oc_main");
        assert!(nav.locked_target_pin().is_none());

        // Alt+V -> Alt+F marks ch_1 and returns straight to oc_main.
        assert!(matches!(
            nav.detour_lock_or_cycle_nearby_pin(),
            DetourLockResult::Locked(ref p) if p.id == "ch_1"
        ));
        nav.mark_collected(None);
        assert!(nav.collected_ids.contains("ch_1"));
        let g_back = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g_back.target.as_ref().unwrap().id, "oc_main");
        assert!(!g_back.is_detour_target);
    }

    #[test]
    fn focus_mode_auto_detour_hysteresis_and_clearance_against_primary_focus_pin() {
        let mut nav = NavigationController::new();
        nav.set_auto_detour_nearby(true);
        let mut oc = make_pin("oc_far", "Anemoculus", 35.0, 0.0);
        oc.label_id = Some(5);
        let mut ch = make_pin("ch_near", "Common Chest", 0.0, 12.0);
        ch.label_id = Some(17);
        nav.set_pins(vec![oc, ch], false, None);
        assert!(nav.set_focus_keys(vec!["id:5".to_owned()]));

        // Primary focus pin is 35m (> 25m clearance) and chest is 12m (<= 15m enter): detours.
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g1.target.as_ref().unwrap().id, "ch_near");
        assert!(g1.is_detour_target);

        // Stay inside 20m exit hysteresis -> holds chest.
        let g2 = nav.compute_guidance(0.0, -6.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g2.target.as_ref().unwrap().id, "ch_near");

        // Move within 22m of primary focus pin -> clears back to focus pin.
        let g3 = nav.compute_guidance(20.0, 12.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g3.target.as_ref().unwrap().id, "oc_far");
        assert!(!g3.is_detour_target);
    }

    #[test]
    fn resolve_localized_pin_name_handles_numeric_cat_official_id_numbered_and_custom() {
        // 1. Numeric category string ("18") from normalize_raw_nav_pin must localize.
        let num_cat = NavPin {
            id: "18001".to_owned(),
            name: "Rương Cao Cấp".to_owned(),
            category: "18".to_owned(),
            label_id: Some(18),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&num_cat, Some("精巧な宝箱"), "ja"),
            "精巧な宝箱"
        );

        // 2. Official HoYoLAB numeric ID pin localizes even when name != category.
        let official = NavPin {
            id: "106195".to_owned(),
            name: "Rương Cao Cấp (Gần vách đá)".to_owned(),
            category: "Rương".to_owned(),
            label_id: Some(18),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&official, Some("精巧な宝箱"), "ja"),
            "精巧な宝箱"
        );

        // 3. Numbered route stop matching category preserves " #3" suffix.
        let mut numbered = NavPin::new("stop_3", "Rương Cao Cấp #3", 0.0, 0.0);
        numbered.category = "Rương Cao Cấp".to_owned();
        numbered.label_id = Some(18);
        numbered.stop_kind = Some("collectible".to_owned());
        assert_eq!(
            resolve_localized_pin_name(&numbered, Some("精巧な宝箱"), "ja"),
            "精巧な宝箱 #3"
        );

        // 4. Generic teleport / waypoint fallback when catalog returns None.
        let tp = NavPin {
            id: "tp_1".to_owned(),
            name: "Điểm dịch chuyển".to_owned(),
            stop_kind: Some("teleport".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&tp, None, "ja"),
            "ワープポイント"
        );
        let wp = NavPin {
            id: "wp_1".to_owned(),
            name: "Điểm dẫn hướng".to_owned(),
            stop_kind: Some("waypoint".to_owned()),
            ..Default::default()
        };
        assert_eq!(resolve_localized_pin_name(&wp, None, "ja"), "経路ポイント");

        // 5. Custom non-numeric pin distinct from category is preserved.
        let custom = NavPin {
            id: "sp".to_owned(),
            name: "Rương Phía Bắc".to_owned(),
            category: "Chest".to_owned(),
            label_id: Some(42),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&custom, Some("タイムトライアル"), "ja"),
            "Rương Phía Bắc"
        );
    }

    #[test]
    fn shrine_of_depths_label_8_9_normalization_and_appsample_o8() {
        assert_eq!(
            normalize_hoyolab_label_name(8, "Mondstadt").as_ref(),
            "Mondstadt Shrine of Depths"
        );
        assert_eq!(
            normalize_hoyolab_label_name(8, "Мондштадт").as_ref(),
            "Усыпальница глубин Мондштадта"
        );
        assert_eq!(
            normalize_hoyolab_label_name(9, "Liyue").as_ref(),
            "Liyue Shrine of Depths"
        );
        assert_eq!(
            normalize_hoyolab_label_name(9, "Ли Юэ").as_ref(),
            "Усыпальница глубин Ли Юэ"
        );
        // Untouched localized names and unrelated IDs/labels
        assert_eq!(
            normalize_hoyolab_label_name(8, "Hòm Địa Linh Mondstadt").as_ref(),
            "Hòm Địa Linh Mondstadt"
        );
        assert_eq!(
            normalize_hoyolab_label_name(8, "モンドの地霊壇").as_ref(),
            "モンドの地霊壇"
        );
        assert_eq!(
            normalize_hoyolab_label_name(8, "蒙德地灵龛").as_ref(),
            "蒙德地灵龛"
        );
        assert_eq!(
            normalize_hoyolab_label_name(8, "UploadStaticNoDash").as_ref(),
            "UploadStaticNoDash"
        );
        assert_eq!(
            normalize_hoyolab_label_name(1, "Mondstadt").as_ref(),
            "Mondstadt"
        );

        // AppSample o8 covers every nation, so never show Mondstadt even with HoYoLAB label 8.
        let as_shrine = NavPin {
            id: "appsample:12345".to_owned(),
            name: "Shrine of Depths".to_owned(),
            category: "Shrine of Depths".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        for (lang, expected) in [
            ("en", "Shrine of Depths"),
            ("ru", "Усыпальница глубин"),
            ("vi", "Đền Địa Linh"),
            ("ja", "地霊壇"),
            ("zh-hans", "地灵龛"),
        ] {
            for raw_cat_lbl in [
                Some("Mondstadt"),
                Some("Mondstadt Shrine of Depths"),
                Some("Мондштадт"),
                Some("Hòm Địa Linh Mondstadt"),
                None,
            ] {
                assert_eq!(
                    resolve_localized_pin_name(&as_shrine, raw_cat_lbl, lang),
                    expected,
                    "lang={lang}, raw={raw_cat_lbl:?}"
                );
            }
        }

        // AppSample custom title is preserved, numbered stop suffix is preserved.
        let as_custom = NavPin {
            id: "appsample:12345".to_owned(),
            name: "My Secret Shrine".to_owned(),
            category: "Shrine of Depths".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&as_custom, Some("Mondstadt"), "en"),
            "My Secret Shrine"
        );
        let as_numbered = NavPin {
            id: "appsample:12345".to_owned(),
            name: "Shrine of Depths #2".to_owned(),
            category: "Shrine of Depths".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&as_numbered, Some("Мондштадт"), "ru"),
            "Усыпальница глубин #2"
        );

        // Official HoYoLAB pins 8 and 9 normalize both with upstream bare name and offline None.
        let hoyo8_en = NavPin {
            id: "1008".to_owned(),
            name: "Mondstadt".to_owned(),
            category: "Mondstadt".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&hoyo8_en, Some("Mondstadt"), "en"),
            "Mondstadt Shrine of Depths"
        );
        assert_eq!(
            resolve_localized_pin_name(&hoyo8_en, None, "en"),
            "Mondstadt Shrine of Depths"
        );
        let hoyo8_ru = NavPin {
            id: "1008".to_owned(),
            name: "Мондштадт".to_owned(),
            category: "Мондштадт".to_owned(),
            label_id: Some(8),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&hoyo8_ru, Some("Мондштадт"), "ru"),
            "Усыпальница глубин Мондштадта"
        );
        assert_eq!(
            resolve_localized_pin_name(&hoyo8_ru, None, "ru"),
            "Усыпальница глубин Мондштадта"
        );
        let hoyo9_en = NavPin {
            id: "1009".to_owned(),
            name: "Liyue".to_owned(),
            category: "Liyue".to_owned(),
            label_id: Some(9),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&hoyo9_en, Some("Liyue"), "en"),
            "Liyue Shrine of Depths"
        );
        assert_eq!(
            resolve_localized_pin_name(&hoyo9_en, None, "en"),
            "Liyue Shrine of Depths"
        );
        let hoyo9_ru = NavPin {
            id: "1009".to_owned(),
            name: "Ли Юэ".to_owned(),
            category: "Ли Юэ".to_owned(),
            label_id: Some(9),
            ..Default::default()
        };
        assert_eq!(
            resolve_localized_pin_name(&hoyo9_ru, Some("Ли Юэ"), "ru"),
            "Усыпальница глубин Ли Юэ"
        );
        assert_eq!(
            resolve_localized_pin_name(&hoyo9_ru, None, "ru"),
            "Усыпальница глубин Ли Юэ"
        );
    }

    #[test]
    fn route_stop_guide_pin_id_preserved_across_set_pins_and_updated_in_place() {
        let mut nav = NavigationController::new();
        let doc = crate::route_doc::RouteDocument {
            title: "Route Guide Preservation".to_owned(),
            map_id: 2,
            sections: vec![crate::route_doc::RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    crate::route_doc::RouteStop {
                        id: "bgi:r1:0".to_owned(),
                        kind: crate::route_doc::RouteStopKind::Collectible,
                        lat: 100.0,
                        lng: 100.0,
                        guide_pin_id: Some("555111".to_owned()),
                        ..Default::default()
                    },
                    crate::route_doc::RouteStop {
                        id: "bgi:r1:1".to_owned(),
                        kind: crate::route_doc::RouteStopKind::Collectible,
                        lat: 150.0,
                        lng: 150.0,
                        floor_id: Some("10".to_owned()),
                        is_underground: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));
        assert_eq!(
            nav.get_pin("bgi:r1:0").and_then(|p| p.guide_pin_id.as_deref()),
            Some("555111")
        );

        // set_pins replacing overlapping route stop ID and adding nearby AppSample pins preserves guide_pin_id
        nav.set_pins(
            vec![
                NavPin {
                    id: "bgi:r1:0".to_owned(),
                    map_id: 2,
                    lat: 100.0,
                    lng: 100.0,
                    ..Default::default()
                },
                NavPin {
                    id: "appsample:same_floor".to_owned(),
                    map_id: 2,
                    lat: 155.0,
                    lng: 150.0,
                    floor_id: Some("10".to_owned()),
                    is_underground: true,
                    description: "Inside cave".to_owned(),
                    ..Default::default()
                },
                NavPin {
                    id: "appsample:wrong_floor".to_owned(),
                    map_id: 2,
                    lat: 151.0,
                    lng: 150.0,
                    floor_id: Some("20".to_owned()),
                    is_underground: true,
                    ..Default::default()
                },
            ],
            false,
            None,
        );
        assert_eq!(
            nav.get_pin("bgi:r1:0").and_then(|p| p.guide_pin_id.as_deref()),
            Some("555111")
        );

        let mut updates = HashMap::new();
        updates.insert("bgi:r1:0".to_owned(), "999999".to_owned()); // existing must not be overwritten
        updates.insert("bgi:r1:1".to_owned(), "666222".to_owned());
        updates.insert("bgi:bad".to_owned(), "not_numeric".to_owned());
        assert_eq!(nav.update_route_guide_pins(&updates), 1);
        assert_eq!(
            nav.get_pin("bgi:r1:0").and_then(|p| p.guide_pin_id.as_deref()),
            Some("555111")
        );
        assert_eq!(
            nav.get_pin("bgi:r1:1").and_then(|p| p.guide_pin_id.as_deref()),
            Some("666222")
        );
        assert_eq!(
            nav.active_route_doc().unwrap().0.sections[0].stops[1]
                .guide_pin_id
                .as_deref(),
            Some("666222")
        );

        let stop_pin = nav.get_pin("bgi:r1:1").cloned().unwrap();
        let cands = nav.nearby_appsample_candidates(&stop_pin, 18.0);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].0, "appsample:same_floor");
    }

    #[test]
    fn route_section_enable_disable_skips_in_step_snap_and_emits_overview_points() {
        use crate::route_doc::{RouteSection, RouteStop};
        let mut nav = NavigationController::new();
        assert!(nav.set_route_sections_enabled(&HashSet::new()).is_err());

        // Section 1 has 80 stops so overview point downsampling (<= 64) is exercised too.
        let many_stops: Vec<RouteStop> = (0..80)
            .map(|i| RouteStop {
                id: format!("s1_{i}"),
                kind: RouteStopKind::Collectible,
                lat: (i as f64) * 5.0,
                lng: (i as f64) * 3.0,
                name: format!("Stop {i}"),
                ..Default::default()
            })
            .collect();
        let doc = RouteDocument {
            title: "Filterable Route".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Part 1".to_owned(),
                    stops: many_stops,
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Part 2".to_owned(),
                    stops: vec![RouteStop {
                        id: "s2_0".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 500.0,
                        lng: 500.0,
                        name: "P2".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                RouteSection {
                    index: 2,
                    name: "Part 3".to_owned(),
                    stops: vec![RouteStop {
                        id: "s3_0".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 1000.0,
                        lng: 1000.0,
                        name: "P3".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));

        // Rejects disabling all 3 sections.
        let all_dis: HashSet<usize> = [0, 1, 2].into_iter().collect();
        assert!(nav.set_route_sections_enabled(&all_dis).is_err());

        // Disabling active section 0 and section 1 must switch active section to 2.
        let dis_01: HashSet<usize> = [0, 1].into_iter().collect();
        assert!(nav.set_route_sections_enabled(&dis_01).unwrap());
        assert_eq!(nav.active_route_doc().unwrap().1, 2);
        assert!(matches!(
            nav.step_route_section(1),
            RouteSectionStepResult::SingleSection { section_index: 2, .. }
        ));

        // Enable 0 & 2 (keep 1 disabled) and verify step_route_section skips index 1.
        let dis_1: HashSet<usize> = [1].into_iter().collect();
        assert!(nav.set_route_sections_enabled(&dis_1).unwrap());
        assert_eq!(nav.active_route_doc().unwrap().1, 2);
        match nav.step_route_section(1) {
            RouteSectionStepResult::Switched { section_index, .. } => assert_eq!(section_index, 0),
            other => panic!("expected Switched to 0, got {other:?}"),
        }
        match nav.step_route_section(1) {
            RouteSectionStepResult::Switched { section_index, .. } => assert_eq!(section_index, 2),
            other => panic!("expected Switched to 2 skipping 1, got {other:?}"),
        }

        // route_status_json reports enabled flags, enabled_section_count, bounded points, and enabled totals.
        let st = nav.route_status_json();
        assert_eq!(st["section_count"], 3);
        assert_eq!(st["enabled_section_count"], 2);
        assert_eq!(st["route_total"], 81); // 80 (sec 0) + 1 (sec 2); sec 1 excluded
        let summary = st["sections_summary"].as_array().unwrap();
        assert_eq!(summary[0]["enabled"], true);
        assert_eq!(summary[1]["enabled"], false);
        assert_eq!(summary[2]["enabled"], true);
        let pts0 = summary[0]["points"].as_array().unwrap();
        assert_eq!(pts0.len(), 64);
        assert_eq!(pts0.first().unwrap()[0], 0.0);
        assert_eq!(pts0.last().unwrap()[0], 79.0 * 5.0);
    }

    #[test]
    fn reset_route_section_progress_only_clears_target_section_and_preserves_others() {
        use crate::route_doc::{RouteSection, RouteStop};

        let mut empty_nav = NavigationController::new();
        assert_eq!(empty_nav.reset_route_section_progress(None), None);

        let doc = RouteDocument {
            title: "Two-Section Shared TP".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Liyue Sec 1".to_owned(),
                    area_id: Some(2),
                    area_name: Some("Liyue".to_owned()),
                    stops: vec![
                        RouteStop {
                            id: "1748".to_owned(),
                            kind: RouteStopKind::Teleport,
                            lat: 1263.0,
                            lng: -1473.0,
                            name: "TP 1748".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s0:c1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1265.0,
                            lng: -1520.0,
                            name: "S0 Stop 1".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1)],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Natlan Sec 2".to_owned(),
                    area_id: Some(11),
                    area_name: Some("Natlan".to_owned()),
                    stops: vec![
                        RouteStop {
                            id: "1748".to_owned(),
                            kind: RouteStopKind::Teleport,
                            lat: 1263.0,
                            lng: -1473.0,
                            name: "TP 1748".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s1:wp1".to_owned(),
                            kind: RouteStopKind::Waypoint,
                            lat: -800.0,
                            lng: -4500.0,
                            name: "S1 WP".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s1:c1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: -810.0,
                            lng: -4510.0,
                            name: "S1 Stop 1".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1), (1, 2)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));

        // Verify area_id/area_name are emitted on status and sections_summary
        let st0 = nav.route_status_json();
        assert_eq!(st0["section_area_id"], 2);
        assert_eq!(st0["section_area_name"], "Liyue");
        assert_eq!(st0["sections_summary"][0]["area_id"], 2);
        assert_eq!(st0["sections_summary"][1]["area_id"], 11);
        assert_eq!(st0["sections_summary"][1]["area_name"], "Natlan");

        // Pass TP 1748 & collect S0 stop
        let _ = nav.advance_route_on_position(2, 1263.0, -1473.0);
        nav.mark_collected(Some("bgi:s0:c1"));

        // Switch to section 1, pass TP 1748 & WP, collect S1 stop, lock side pin
        assert!(nav.select_route_section(1));
        let st1 = nav.route_status_json();
        assert_eq!(st1["section_area_id"], 11);
        assert_eq!(st1["section_area_name"], "Natlan");
        let _ = nav.advance_route_on_position(2, 1263.0, -1473.0);
        let _ = nav.advance_route_on_position(2, -800.0, -4500.0);
        nav.mark_collected(Some("bgi:s1:c1"));
        nav.lock_target_pin(make_pin("side_lock", "Side Lock", 15.0, 15.0));

        // Out-of-bounds index returns None
        assert_eq!(nav.reset_route_section_progress(Some(9)), None);

        // Reset active section 1 via None
        assert_eq!(nav.reset_route_section_progress(None), Some(1));
        assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(1));
        assert!(nav.locked_target_pin().is_none());
        assert!(!nav.collected_ids().contains("bgi:s1:c1"));
        assert!(!nav.is_route_stop_done_in_section(1, "1748"));
        assert!(!nav.is_route_stop_done_in_section(1, "bgi:s1:wp1"));
        // Section 0 remains completely intact including shared TP 1748!
        assert!(nav.collected_ids().contains("bgi:s0:c1"));
        assert!(nav.is_route_stop_done_in_section(0, "1748"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("1748"));

        // Re-collect S1 stop, then reset non-active S0 while staying on S1
        nav.mark_collected(Some("bgi:s1:c1"));
        assert_eq!(nav.reset_route_section_progress(Some(0)), Some(0));
        assert_eq!(nav.active_route_doc().map(|(_, idx)| idx), Some(1));
        assert!(!nav.collected_ids().contains("bgi:s0:c1"));
        assert!(!nav.is_route_stop_done_in_section(0, "1748"));
        assert!(nav.collected_ids().contains("bgi:s1:c1"));
    }

    /// One-section route from `(id, kind, lat, lng)` rows, loaded and ready to run.
    fn route_nav(stops: &[(&str, RouteStopKind, f64, f64)]) -> NavigationController {
        use crate::route_doc::{RouteSection, RouteStop};
        let doc = RouteDocument {
            title: "Follow Test".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                name: "S1".to_owned(),
                stops: stops
                    .iter()
                    .map(|&(id, kind, lat, lng)| RouteStop {
                        id: id.to_owned(),
                        kind,
                        lat,
                        lng,
                        name: id.to_owned(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut nav = NavigationController::new();
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));
        nav
    }

    /// Walks in 2 m steps the way the tracking loop does and returns the target shown at the end.
    fn walk(nav: &mut NavigationController, from: (f64, f64), to: (f64, f64)) -> String {
        let steps = ((to.0 - from.0).hypot(to.1 - from.1) / 2.0).ceil().max(1.0) as usize;
        let mut shown = String::new();
        for i in 0..=steps {
            let f = i as f64 / steps as f64;
            let (lat, lng) = (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
            let _ = nav.advance_route_on_position(2, lat, lng);
            let g = nav.compute_guidance(lat, lng, Some(0.0), 2, None, false, "TRACKING", "");
            shown = g.target.map(|t| t.id).unwrap_or_default();
        }
        shown
    }

    #[test]
    fn route_cut_corner_passes_the_waypoint_left_behind() {
        use RouteStopKind::{Collectible, Waypoint};
        let mut nav = route_nav(&[
            ("wp1", Waypoint, 0.0, 100.0),
            ("wp2", Waypoint, 100.0, 100.0),
            ("c1", Collectible, 200.0, 100.0),
        ]);
        // Goes by wp1 at ~35 m and heads for wp2 without touching wp1's 22 m circle.
        assert_eq!(walk(&mut nav, (0.0, 0.0), (20.0, 60.0)), "wp1");
        assert_eq!(walk(&mut nav, (20.0, 60.0), (70.0, 70.0)), "wp2");
        // Misses wp2 by far as well: walking up to the collectible catches the route up.
        assert_eq!(walk(&mut nav, (70.0, 70.0), (110.0, 20.0)), "wp2");
        assert_eq!(walk(&mut nav, (110.0, 20.0), (198.0, 98.0)), "c1");
        assert!(!nav.collected_ids().contains("c1"), "catching up never marks a collectible");
    }

    #[test]
    fn route_loop_waypoint_is_kept_while_the_next_stop_only_lies_nearby() {
        use RouteStopKind::{Collectible, Waypoint};
        // c1 sits 10 m from the start (up a cliff); the way there loops through wp1.
        let mut nav = route_nav(&[("wp1", Waypoint, 0.0, 80.0), ("c1", Collectible, 10.0, 0.0)]);
        assert_eq!(walk(&mut nav, (0.0, 0.0), (0.0, 0.0)), "wp1");
        assert_eq!(walk(&mut nav, (0.0, 0.0), (0.0, 50.0)), "wp1");
        assert_eq!(walk(&mut nav, (0.0, 50.0), (0.0, 70.0)), "c1", "wp1 reached");
    }

    #[test]
    fn route_teleport_landing_does_not_count_as_walking_up_to_a_stop() {
        use RouteStopKind::{Collectible, Teleport, Waypoint};
        let mut nav = route_nav(&[
            ("tp", Teleport, 0.0, 0.0),
            ("wp1", Waypoint, 0.0, 60.0),
            ("c1", Collectible, 10.0, 0.0),
        ]);
        assert_eq!(walk(&mut nav, (900.0, 900.0), (900.0, 910.0)), "tp");
        assert_eq!(walk(&mut nav, (0.0, 0.0), (0.0, 0.0)), "wp1");
    }

    #[test]
    fn route_never_skips_an_uncollected_collectible() {
        use RouteStopKind::{Collectible, Waypoint};
        let mut nav = route_nav(&[
            ("c1", Collectible, 0.0, 0.0),
            ("wp1", Waypoint, 50.0, 0.0),
            ("wp2", Waypoint, 100.0, 0.0),
            ("c2", Collectible, 150.0, 0.0),
        ]);
        assert_eq!(walk(&mut nav, (-60.0, 0.0), (120.0, 0.0)), "c1");
    }

    #[test]
    fn route_marks_the_stop_under_the_player_then_returns_to_the_one_left_out() {
        use RouteStopKind::Collectible;
        let mut nav = route_nav(&[
            ("c1", Collectible, 0.0, 0.0),
            ("c2", Collectible, 0.0, 60.0),
            ("c3", Collectible, 0.0, 120.0),
        ]);
        assert_eq!(walk(&mut nav, (0.0, -80.0), (0.0, -60.0)), "c1");
        // The player goes round c1 straight to c2.
        assert_eq!(walk(&mut nav, (40.0, 0.0), (2.0, 58.0)), "c2");
        assert_eq!(nav.route_progress(), Some((2, 3)));
        nav.mark_collected(None);
        assert!(nav.collected_ids().contains("c2") && !nav.collected_ids().contains("c1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("c1"));
        assert_eq!(nav.undo().map(|p| p.id.clone()).as_deref(), Some("c2"));

        // Only walking past c2 does not change the order once the player leaves it.
        assert_eq!(walk(&mut nav, (2.0, 58.0), (30.0, 40.0)), "c1");
    }

    #[test]
    fn route_alt_e_leaves_the_stop_under_the_player() {
        use RouteStopKind::Collectible;
        let mut nav = route_nav(&[
            ("c1", Collectible, 0.0, 0.0),
            ("c2", Collectible, 0.0, 60.0),
            ("c3", Collectible, 0.0, 120.0),
        ]);
        assert_eq!(walk(&mut nav, (0.0, -30.0), (0.0, 0.0)), "c1");
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id).as_deref(), Some("c2"));
        assert_eq!(walk(&mut nav, (0.0, 0.0), (0.0, 4.0)), "c2", "must not snap back to c1");
        // Standing at c2 out of order, Alt+E moves on from the stop shown.
        assert!(nav.select_target("c1").is_some());
        assert_eq!(walk(&mut nav, (45.0, 0.0), (0.0, 60.0)), "c2");
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id).as_deref(), Some("c3"));
    }

    #[test]
    fn route_alt_e_cycles_only_collectibles_and_wraps_around_and_sync_wraps_on_mark() {
        use crate::route_doc::{RouteSection, RouteStop};
        let doc = RouteDocument {
            title: "Cycle Wrap Test".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "119".to_owned(),
                        kind: RouteStopKind::Teleport,
                        lat: 0.0,
                        lng: 0.0,
                        name: "TP".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "wp1".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 10.0,
                        lng: 0.0,
                        name: "WP 1".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "wp2".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 20.0,
                        lng: 0.0,
                        name: "WP 2".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "col1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 30.0,
                        lng: 0.0,
                        name: "Col 1".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "wp3".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 40.0,
                        lng: 0.0,
                        name: "WP 3".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "col2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 50.0,
                        lng: 0.0,
                        name: "Col 2".to_owned(),
                        ..Default::default()
                    },
                ],
                edges: vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        nav.load_route_document(doc, Some(0), &[]);

        // Progress counts only collectibles (1/2 on tp/wp1/wp2/col1; 2/2 on wp3/col2).
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("119"));
        assert_eq!(nav.route_progress(), Some((1, 2)));
        assert_eq!(nav.pass_route_nav_stop(None).map(|p| p.id.as_str()), Some("wp1"));
        assert_eq!(nav.route_progress(), Some((1, 2)));

        // Alt+E skips waypoints/teleports, cycles col1 -> col2 -> col1 (wraps around).
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("col1".to_owned()));
        assert_eq!(nav.route_progress(), Some((1, 2)));
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("col2".to_owned()));
        assert_eq!(nav.route_progress(), Some((2, 2)));
        assert_eq!(nav.lock_or_cycle_target().map(|p| p.id), Some("col1".to_owned()));
        assert_eq!(nav.route_progress(), Some((1, 2)));

        // Backward wrap: prev_target from col1 jumps back to col2.
        assert_eq!(nav.prev_target().map(|p| p.id.as_str()), Some("col2"));

        // Marking col2 (at the end of queue) wraps sync_route_index_forward to earlier undone stops.
        let next_after_end = nav.mark_collected(Some("col2")).map(|p| p.id.clone());
        assert_eq!(next_after_end.as_deref(), Some("wp1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp1"));
    }

    #[test]
    fn pass_route_nav_stop_skips_waypoint_without_marking_collected_and_supports_undo() {
        use crate::route_doc::{RouteSection, RouteStop};
        let doc = RouteDocument {
            title: "Pass Waypoint Test".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "wp1".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 10.0,
                        lng: 0.0,
                        name: "WP 1".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "col1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 20.0,
                        lng: 0.0,
                        name: "Col 1".to_owned(),
                        ..Default::default()
                    },
                ],
                edges: vec![(0, 1)],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        nav.load_route_document(doc, Some(0), &[]);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp1"));

        let next = nav.pass_route_nav_stop(None).map(|p| p.id.clone());
        assert_eq!(next.as_deref(), Some("col1"));
        assert!(!nav.collected_ids().contains("wp1"));
        assert!(!nav.skipped_ids.contains("wp1"));
        assert!(!nav.blacklisted_ids.contains("wp1"));
        assert!(nav.is_route_stop_done_in_section(0, "wp1"));

        // Refuses collectibles.
        assert!(nav.pass_route_nav_stop(Some("col1")).is_none());

        // Undo restores wp1 as unpassed and moves target back to wp1.
        assert_eq!(nav.peek_history(), Some(("passed_waypoint", "wp1")));
        let restored = nav.undo().map(|p| p.id.clone());
        assert_eq!(restored.as_deref(), Some("wp1"));
        assert!(!nav.is_route_stop_done_in_section(0, "wp1"));
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("wp1"));
    }

    #[test]
    fn upcoming_collectible_for_nav_only_stop_previews_next_undone_and_preserves_authored_note() {
        use crate::route_doc::{RouteSection, RouteStop};
        let doc = RouteDocument {
            title: "Preview Guide Test".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "119".to_owned(),
                        kind: RouteStopKind::Teleport,
                        lat: 0.0,
                        lng: 0.0,
                        name: "TP".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "wp_plain".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 10.0,
                        lng: 0.0,
                        name: "WP Plain".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "wp_noted".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 15.0,
                        lng: 0.0,
                        name: "WP Noted".to_owned(),
                        note: "Glide from the cliff".to_owned(),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "col1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 20.0,
                        lng: 0.0,
                        name: "Artifact #1".to_owned(),
                        guide_pin_id: Some("5264".to_owned()),
                        ..Default::default()
                    },
                    RouteStop {
                        id: "col2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 30.0,
                        lng: 0.0,
                        name: "Artifact #2".to_owned(),
                        guide_pin_id: Some("5282".to_owned()),
                        ..Default::default()
                    },
                ],
                edges: vec![(0, 1), (1, 2), (2, 3), (3, 4)],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        nav.load_route_document(doc, Some(0), &[]);

        assert_eq!(
            nav.upcoming_collectible_for_nav_only_stop("119")
                .map(|p| p.id),
            Some("col1".to_owned())
        );
        assert_eq!(
            nav.upcoming_collectible_for_nav_only_stop("wp_plain")
                .map(|p| p.id),
            Some("col1".to_owned())
        );
        // Authored note on waypoint disables upcoming preview override.
        assert!(nav.upcoming_collectible_for_nav_only_stop("wp_noted").is_none());
        // Collectibles do not preview another stop.
        assert!(nav.upcoming_collectible_for_nav_only_stop("col1").is_none());

        // After col1 is collected, wp_plain previews col2 even if wp_plain's NavPin already held col1's preview.
        if let Some(pin) = nav.get_pin_mut("wp_plain") {
            pin.image_url = "https://example.invalid/old_col1.png".to_owned();
            pin.description = "Old preview".to_owned();
        }
        nav.mark_collected(Some("col1"));
        assert_eq!(
            nav.upcoming_collectible_for_nav_only_stop("wp_plain")
                .map(|p| p.id),
            Some("col2".to_owned())
        );
    }

    #[test]
    fn proximity_takeover_switches_for_closer_ahead_side_and_close_cluster_without_flicker() {
        // 1. Real Natlan diag_20261217_203523 geometry: player walked past chest 72783 (now ~175 deg
        // behind at 34.56m) toward challenge 72475 (~21 deg ahead at 34.41m) with higher-tier 72162 behind.
        let pin_old = make_pin("72783", "Rương Thường", 4111.375, -9572.125);
        let pin_ahead = make_pin("72475", "Khiêu Chiến Hạn Giờ", 4174.5, -9595.375);
        let pin_tier4_behind = make_pin("72162", "Rương Cao Cấp", 4112.0, -9578.0);
        assert_eq!(pin_priority_tier(&pin_old), 3);
        assert_eq!(pin_priority_tier(&pin_ahead), 2);
        assert_eq!(pin_priority_tier(&pin_tier4_behind), 4);

        let ticks = Arc::new(AtomicU64::new(0));
        let ticks_c = Arc::clone(&ticks);
        let mut ctrl =
            NavigationController::with_pins(vec![pin_old, pin_ahead, pin_tier4_behind]);
        ctrl.set_clock(move || f64::from_bits(ticks_c.load(Ordering::Relaxed)));
        ctrl.select_target("72783");
        ctrl.user_locked_id = None;

        assert_eq!(
            ctrl.compute_guidance(4140.38, -9590.92, Some(208.4), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "72783"
        );
        ticks.store(0.3_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            ctrl.compute_guidance(4140.38, -9590.92, Some(208.4), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "72783"
        );
        ticks.store(0.6_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            ctrl.compute_guidance(4140.38, -9590.92, Some(208.4), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "72475"
        );

        // 2. Both pins ahead (target_ahead == true): A at 25m (~10 deg) vs B at 16m (0 deg).
        let t_both = Arc::new(AtomicU64::new(0));
        let t_both_c = Arc::clone(&t_both);
        let mut c_both = NavigationController::with_pins(vec![
            make_pin("ba", "Ahead Old", -24.6, 4.3),
            make_pin("bb", "Ahead Close", -16.0, 0.0),
        ]);
        c_both.set_clock(move || f64::from_bits(t_both_c.load(Ordering::Relaxed)));
        c_both.select_target("ba");
        c_both.user_locked_id = None;
        assert_eq!(
            c_both
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ba"
        );
        t_both.store(0.3_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_both
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ba"
        );
        t_both.store(0.6_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_both
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "bb"
        );

        // 3. Sideways old target (90 deg right, not >110 deg behind) vs closer pin straight ahead (16m).
        let t_side = Arc::new(AtomicU64::new(0));
        let t_side_c = Arc::clone(&t_side);
        let mut c_side = NavigationController::with_pins(vec![
            make_pin("sa", "Side Old", 0.0, 20.0),
            make_pin("sb", "Ahead Close", -16.0, 0.0),
        ]);
        c_side.set_clock(move || f64::from_bits(t_side_c.load(Ordering::Relaxed)));
        c_side.select_target("sa");
        c_side.user_locked_id = None;
        assert_eq!(
            c_side
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "sa"
        );
        t_side.store(0.6_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_side
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "sb"
        );

        // 4. Close cluster underfoot: A at 16m vs B at 11m (>= 5m CLOSER_MARGIN_M) switches cleanly
        //    after CLOSER_DWELL_S (0.5s), while preserving instant-snap margin = 8.0m;
        //    A at 14m vs B at 11m (3m margin) stays stable even after 1.0s.
        let t_cluster = Arc::new(AtomicU64::new(0));
        let t_cluster_c = Arc::clone(&t_cluster);
        let mut c_cluster_dwell = NavigationController::with_pins(vec![
            make_pin("ca16", "Chest 16", -12.3, 10.3),
            make_pin("cb11", "Chest 11", -11.0, 0.0),
        ]);
        c_cluster_dwell.set_clock(move || f64::from_bits(t_cluster_c.load(Ordering::Relaxed)));
        c_cluster_dwell.select_target("ca16");
        c_cluster_dwell.user_locked_id = None;
        assert_eq!(
            c_cluster_dwell
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ca16"
        );
        t_cluster.store(0.3_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_cluster_dwell
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ca16"
        );
        t_cluster.store(0.6_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_cluster_dwell
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "cb11"
        );

        let t_no_flk = Arc::new(AtomicU64::new(0));
        let t_no_flk_c = Arc::clone(&t_no_flk);
        let mut c_cluster_hold = NavigationController::with_pins(vec![
            make_pin("ca14", "Chest 14", -14.0, 0.0),
            make_pin("cb11", "Chest 11", -11.0, 0.0),
        ]);
        c_cluster_hold.set_clock(move || f64::from_bits(t_no_flk_c.load(Ordering::Relaxed)));
        c_cluster_hold.select_target("ca14");
        c_cluster_hold.user_locked_id = None;
        c_cluster_hold.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        t_no_flk.store(1.0_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_cluster_hold
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "ca14"
        );

        // 5. A farther pin ahead (15m) must NOT steal a closer target behind (10m), and
        //    hand-picked lock (`user_locked_id` intact) resists off-axis/behind takeover.
        let t_far = Arc::new(AtomicU64::new(0));
        let t_far_c = Arc::clone(&t_far);
        let mut c_far = NavigationController::with_pins(vec![
            make_pin("b10", "Chest Behind", 10.0, 0.0),
            make_pin("a15", "Chest Ahead", -15.0, 0.0),
        ]);
        c_far.set_clock(move || f64::from_bits(t_far_c.load(Ordering::Relaxed)));
        c_far.select_target("b10");
        c_far.user_locked_id = None;
        c_far.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "");
        t_far.store(1.0_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_far
                .compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "b10"
        );

        let t_hand = Arc::new(AtomicU64::new(0));
        let t_hand_c = Arc::clone(&t_hand);
        let mut c_hand = NavigationController::with_pins(vec![
            make_pin("72783", "Rương Thường", 4111.375, -9572.125),
            make_pin("72475", "Khiêu Chiến Hạn Giờ", 4174.5, -9595.375),
        ]);
        c_hand.set_clock(move || f64::from_bits(t_hand_c.load(Ordering::Relaxed)));
        c_hand.select_target("72783");
        c_hand.compute_guidance(4140.38, -9590.92, Some(208.4), 2, None, false, "TRACKING", "");
        t_hand.store(1.0_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(
            c_hand
                .compute_guidance(4140.38, -9590.92, Some(208.4), 2, None, false, "TRACKING", "")
                .target
                .unwrap()
                .id,
            "72783"
        );
    }

    #[test]
    fn respawned_sections_restart_and_a_half_run_route_keeps_its_place() {
        use crate::route_doc::{RouteSection, RouteStop};
        const H: u64 = 3_600_000;
        const NOW: u64 = 1_000 * H;
        let doc = |provider: &str, id_prefix: &str| RouteDocument {
            title: "Artifact Line".to_owned(), // respawns after 12 h
            map_id: 2,
            source: crate::route_doc::RouteSource {
                provider: provider.to_owned(),
                ..Default::default()
            },
            sections: (0..3)
                .map(|s| RouteSection {
                    index: s,
                    name: format!("S{s}"),
                    stops: (0..2)
                        .map(|k| RouteStop {
                            id: format!("{id_prefix}{s}{k}"),
                            lat: 100.0 * s as f64,
                            lng: 30.0 * k as f64,
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let load = |provider: &str, prefix: &str, done: &[&str], active, at: &[(usize, u64)]| {
            let mut nav = NavigationController::new();
            let ids: Vec<String> = done.iter().map(|d| format!("{prefix}{d}")).collect();
            nav.load_route_document(doc(provider, prefix), Some(active), &ids);
            nav.restore_section_completed_at(&at.iter().copied().collect());
            nav
        };
        let left = |nav: &NavigationController| {
            let mut ids: Vec<String> = nav.collected_ids().iter().cloned().collect();
            ids.sort();
            ids
        };

        // Half run: only the section finished 13 h ago is back; the place is kept.
        let at = [(0, NOW - 13 * H), (1, NOW - 2 * H)];
        let done = ["00", "01", "10", "11", "20"];
        let mut nav = load("bettergi", "bgi:", &done, 2, &at);
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 2 * H), 1);
        assert_eq!(left(&nav), ["bgi:10", "bgi:11", "bgi:20"]);
        assert_eq!(nav.active_route_section_index(), Some(2));
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 2 * H), 0, "nothing left to restart");

        // Untouched since yesterday: the unfinished section is back as well.
        let mut nav = load("bettergi", "bgi:", &["20"], 2, &[]);
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 11 * H), 0);
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 12 * H), 1);
        assert!(left(&nav).is_empty());
        assert_eq!(nav.active_route_section_index(), Some(2));

        // Finished yesterday: starts over from the first section.
        let all = ["00", "01", "10", "11", "20", "21"];
        let at = [(0, NOW - 14 * H), (1, NOW - 13 * H), (2, NOW - 12 * H)];
        let mut nav = load("bettergi", "bgi:", &all, 2, &at);
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 12 * H), 3);
        assert_eq!(nav.current_target().map(|p| p.id.as_str()), Some("bgi:00"));

        // One-time pins never come back.
        let mut nav = load("hoyolab", "5", &all, 2, &at);
        assert_eq!(nav.restart_respawned_sections(NOW, NOW - 900 * H), 0);
        assert_eq!(left(&nav).len(), 6);
    }

    #[test]
    fn section_completion_timestamps_stamp_preserve_across_reset_revert_on_undo_and_roundtrip() {
        use crate::route_doc::{PersistedRouteEntry, RouteSection, RouteStop};

        let doc = RouteDocument {
            title: "Respawn Route".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "Sec 0".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "s0_c1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 10.0,
                            lng: 10.0,
                            name: "C1".to_owned(),
                            ..Default::default()
                        },
                        RouteStop {
                            id: "s0_c2".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 20.0,
                            lng: 20.0,
                            name: "C2".to_owned(),
                            ..Default::default()
                        },
                    ],
                    edges: vec![(0, 1)],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "Sec 1".to_owned(),
                    stops: vec![RouteStop {
                        id: "s1_c1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 30.0,
                        lng: 30.0,
                        name: "C3".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut nav = NavigationController::new();
        assert_eq!(nav.load_route_document(doc, Some(0), &[]), Some(0));

        // Before completion: last_completed_at_ms is null.
        assert_eq!(
            nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"],
            Value::Null
        );

        // Partial progress leaves section timestamp unset.
        nav.mark_collected(Some("s0_c1"));
        assert!(nav.export_section_completed_at().is_empty());

        // Completing the final collectible in Section 0 stamps last_completed_at_ms.
        nav.mark_collected(Some("s0_c2"));
        let ts_initial = nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"]
            .as_u64()
            .expect("section 0 should be stamped on completion");
        assert!(ts_initial > 0);
        assert_eq!(nav.export_section_completed_at().get(&0), Some(&ts_initial));
        assert_eq!(
            nav.route_status_json()["sections_summary"][1]["last_completed_at_ms"],
            Value::Null
        );

        // Immediate undo reverts a brand-new stamp back to null.
        nav.undo();
        assert!(!nav.collected_ids().contains("s0_c2"));
        assert_eq!(
            nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"],
            Value::Null
        );

        // Re-completing stamps again; resetting section and full route preserves the timestamp.
        nav.mark_collected(Some("s0_c2"));
        assert_eq!(nav.reset_route_section_progress(Some(0)), Some(0));
        assert!(!nav.collected_ids().contains("s0_c1"));
        assert!(!nav.collected_ids().contains("s0_c2"));
        assert!(nav.export_section_completed_at().contains_key(&0));
        assert!(nav.reset_route_progress());
        assert!(nav.export_section_completed_at().contains_key(&0));

        // Restore an older historical timestamp, re-complete Section 0, and undo -> reverts to old ts.
        let old_ts = 1_700_000_000_000u64;
        nav.restore_section_completed_at(&BTreeMap::from([(0usize, old_ts)]));
        assert_eq!(
            nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"],
            json!(old_ts)
        );

        nav.mark_collected(Some("s0_c1"));
        nav.mark_collected(Some("s0_c2"));
        let new_ts = nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"]
            .as_u64()
            .expect("re-completing updates timestamp");
        assert!(new_ts > old_ts, "expected new_ts={new_ts} > old_ts={old_ts}");

        nav.undo();
        assert_eq!(
            nav.route_status_json()["sections_summary"][0]["last_completed_at_ms"],
            json!(old_ts),
            "undoing re-completion must restore prior preserved timestamp"
        );

        // PersistedRouteEntry roundtrip and legacy JSON fallback.
        let entry = PersistedRouteEntry {
            active_section_idx: 0,
            collected_ids: vec!["s0_c1".to_owned()],
            passed_waypoints: Vec::new(),
            updated_at_ms: 1_700_000_000_500,
            last_reset_ms: 1_700_000_000_100,
            total_collectibles: 3,
            section_completed_at_ms: BTreeMap::from([(0, old_ts), (1, old_ts + 5_000)]),
        };
        let encoded = serde_json::to_string(&entry).unwrap();
        let decoded: PersistedRouteEntry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry);

        let legacy: PersistedRouteEntry = serde_json::from_str(
            r#"{"active_section_idx":0,"collected_ids":[],"passed_waypoints":[],"updated_at_ms":1,"last_reset_ms":0,"total_collectibles":3}"#,
        )
        .unwrap();
        assert!(legacy.section_completed_at_ms.is_empty());
    }

    #[test]
    fn wave1_cache_invalidation_priority_tier_takeover_and_exclusions() {
        // 1. TIER6_OCULUS_LABEL_IDS fast-path + text fallback.
        let mut tier6_label = make_pin("o1", "Misc Pin", 10.0, 0.0);
        tier6_label.label_id = Some(TIER6_OCULUS_LABEL_IDS[0]);
        tier6_label.category = "Generic".to_owned();
        assert_eq!(pin_priority_tier(&tier6_label), 6);

        let tier6_unicode = make_pin("o2", "Anemoculus North", 10.0, 0.0);
        assert_eq!(pin_priority_tier(&tier6_unicode), 6);

        // 2. resolve_target cache hit + direct `collected_ids.insert` invalidation + summary().
        let p1 = make_pin("p1", "Near Pin", 10.0, 0.0);
        let p2 = make_pin("p2", "Next Pin", 50.0, 0.0);
        let mut nav = NavigationController::with_pins(vec![p1, p2]);
        let sk = SpaceKey::new(2, None, false);

        assert_eq!(
            nav.resolve_target(&sk, Some((0.0, 0.0)), None)
                .map(|p| p.id),
            Some("p1".to_owned())
        );
        assert!(nav.resolved_cache_key.contains_key(&sk));
        // Cache hit on unchanged state + same quantized player cell.
        assert_eq!(
            nav.resolve_target(&sk, Some((0.0, 0.0)), None)
                .map(|p| p.id),
            Some("p1".to_owned())
        );

        // Direct mutation of `collected_ids` without bumping `excluded_generation` must still
        // invalidate `resolved_cache_key` via the `.len()` guard.
        nav.collected_ids.insert("p1".to_owned());
        assert_eq!(
            nav.resolve_target(&sk, Some((0.0, 0.0)), None)
                .map(|p| p.id),
            Some("p2".to_owned())
        );

        let sum = nav.summary();
        assert_eq!(sum.total, 2);
        assert_eq!(sum.collected, 1);
        assert_eq!(sum.remaining, 1);
        assert_eq!(sum.session_skipped, 0);
        assert_eq!(sum.blacklisted, 0);

        // 3. clear_exclusions_for_ids restores selective exclusions.
        nav.skipped_ids.insert("p2".to_owned());
        nav.excluded_generation = nav.excluded_generation.wrapping_add(1);
        assert!(nav.is_excluded("p2"));
        assert!(nav.resolve_target(&sk, Some((0.0, 0.0)), None).is_none());

        nav.clear_exclusions_for_ids(&["p2".to_owned()]);
        assert!(!nav.is_excluded("p2"));
        assert_eq!(
            nav.resolve_target(&sk, Some((0.0, 0.0)), None)
                .map(|p| p.id),
            Some("p2".to_owned())
        );

        // 4. proximity_takeover switches cleanly to very close ahead pin.
        let far = make_pin("far", "Far Target", 0.0, 120.0);
        let near = make_pin("near", "Very Close", 0.0, 8.0);
        let mut takeover_nav = NavigationController::with_pins(vec![far.clone(), near]);
        let chosen = takeover_nav.proximity_takeover(&sk, far, (0.0, 0.0), Some(90.0));
        assert_eq!(chosen.id, "near");
    }

    #[test]
    fn clear_route_document_removes_stopped_route_stops_from_pins_by_id() {
        use crate::route_doc::{RouteDocument, RouteSection, RouteStop, RouteStopKind};

        let make_stop = |id: &str, lat: f64, lng: f64, kind: RouteStopKind| RouteStop {
            id: id.to_owned(),
            kind,
            lat,
            lng,
            name: id.to_owned(),
            ..Default::default()
        };
        let doc = RouteDocument {
            title: "Crystal Route".to_owned(),
            map_id: 2,
            sections: vec![
                RouteSection {
                    index: 0,
                    name: "S1".to_owned(),
                    color: "#38bdf8".to_owned(),
                    stops: vec![
                        make_stop("rt_s1_wp", 10.0, 0.0, RouteStopKind::Waypoint),
                        make_stop("rt_s1_c1", 20.0, 0.0, RouteStopKind::Collectible),
                    ],
                    ..Default::default()
                },
                RouteSection {
                    index: 1,
                    name: "S2".to_owned(),
                    color: "#4ade80".to_owned(),
                    stops: vec![make_stop("rt_s2_c1", 30.0, 0.0, RouteStopKind::Collectible)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        // Case 1: route loaded with no filter pins -> after clear_route_document, Mini-HUD goes Idle
        // and no stopped route stops remain in pins_by_id (even across sections visited earlier).
        let mut nav = NavigationController::new();
        nav.load_route_document(doc.clone(), Some(0), &[]);
        assert!(nav.select_route_section(1));
        assert!(nav.pins_by_id.contains_key("rt_s1_c1"));
        assert!(nav.pins_by_id.contains_key("rt_s2_c1"));

        nav.clear_route_document();
        assert!(!nav.pins_by_id.contains_key("rt_s1_wp"));
        assert!(!nav.pins_by_id.contains_key("rt_s1_c1"));
        assert!(!nav.pins_by_id.contains_key("rt_s2_c1"));
        let g = nav.compute_guidance(18.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert!(
            g.target.is_none(),
            "Mini-HUD must not lead to stopped route stops, got {:?}",
            g.target.map(|p| p.id)
        );
        assert_eq!(g.state, NavState::Idle);

        // Case 2: unrelated filter pin stays while stopped route stops are purged.
        let mut nav2 = NavigationController::with_pins(vec![make_pin("filter_chest", "Chest", 80.0, 0.0)]);
        nav2.load_route_document(doc, Some(0), &[]);
        nav2.clear_route_document();
        assert!(!nav2.pins_by_id.contains_key("rt_s1_c1"));
        assert!(nav2.pins_by_id.contains_key("filter_chest"));
        let g2 = nav2.compute_guidance(18.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g2.target.as_ref().map(|p| p.id.as_str()), Some("filter_chest"));
    }

    #[test]
    fn follow_up_pin_refresh_after_alt_e_keeps_player_lock_and_order() {
        let p1 = make_pin("p1", "Oculus 1", 10.0, 0.0);
        let p2 = make_pin("p2", "Oculus 2", 30.0, 0.0);
        let p3 = make_pin("p3", "Oculus 3", 5.0, 0.0);

        let mut nav = NavigationController::new();
        // Initial filter-click push at 220 ms (filter_changed = true).
        nav.set_pins(vec![p1.clone(), p2.clone()], true, None);
        let g0 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(g0.target.as_ref().map(|p| p.id.as_str()), Some("p1"));

        // Player returns to game and presses Alt+E twice: locks p1, then cycles to p2.
        let _ = nav.lock_or_cycle_target();
        let locked = nav.lock_or_cycle_target().expect("Alt+E cycles to p2");
        assert_eq!(locked.id, "p2");
        assert_eq!(nav.user_locked_id(), Some("p2"));

        // Follow-up push at 750 ms brings a late-drawn closer pin p3 with filter_changed=false.
        // It must add p3 WITHOUT resetting the player's Alt+E lock on p2.
        nav.set_pins(
            vec![p1, p2, p3],
            false,
            Some((0.0, 0.0, 260.0)),
        );
        assert!(nav.pins_by_id.contains_key("p3"));
        assert_eq!(nav.user_locked_id(), Some("p2"));
        let g1 = nav.compute_guidance(0.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert_eq!(
            g1.target.as_ref().map(|p| p.id.as_str()),
            Some("p2"),
            "follow-up refresh must not override player's Alt+E choice"
        );
    }

    #[test]
    fn clear_route_document_keeps_normal_web_filter_pins_sharing_stop_id() {
        use crate::route_doc::{RouteDocument, RouteSection, RouteStop, RouteStopKind};

        let make_stop = |id: &str, name: &str, lat: f64, lng: f64, kind: RouteStopKind| RouteStop {
            id: id.to_owned(),
            kind,
            lat,
            lng,
            name: name.to_owned(),
            ..Default::default()
        };

        // Player's web filter shows HoYoLAB pin "1001" (Anemoculus) and "1002" (Chest).
        let mut web_1001 = make_pin("1001", "Anemoculus", 20.0, 0.0);
        web_1001.category = "Anemoculus".to_owned();
        let mut web_1002 = make_pin("1002", "Exquisite Chest", 90.0, 0.0);
        web_1002.category = "Exquisite Chest".to_owned();

        let doc = RouteDocument {
            title: "Shared Pin Route".to_owned(),
            map_id: 2,
            sections: vec![RouteSection {
                index: 0,
                name: "Sec 1".to_owned(),
                color: "#38bdf8".to_owned(),
                stops: vec![
                    make_stop("bgi_tp_1", "Teleport", 10.0, 0.0, RouteStopKind::Teleport),
                    make_stop("1001", "Route Stop #1", 20.0, 0.0, RouteStopKind::Collectible),
                    make_stop("9999", "Route-only HoYoLAB pin", 15.0, 0.0, RouteStopKind::Collectible),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };

        // Case 1: web filter sent "1001" before the route loaded; player stands still and presses Alt+F7.
        let mut nav = NavigationController::new();
        nav.set_pins(vec![web_1001.clone(), web_1002.clone()], true, None);
        nav.load_route_document(doc.clone(), Some(0), &[]);
        nav.clear_route_document();

        assert!(!nav.pins_by_id.contains_key("bgi_tp_1"), "synthetic teleport stop must be removed");
        assert!(!nav.pins_by_id.contains_key("9999"), "route-only HoYoLAB stop not in web filter must be removed");
        assert!(
            nav.pins_by_id.contains_key("1001"),
            "normal HoYoLAB pin still shown by web filter must stay after stopping route"
        );
        assert!(nav.pins_by_id.contains_key("1002"));
        let kept = nav.pins_by_id.get("1001").unwrap();
        assert_eq!(kept.stop_kind, None, "kept web pin must have route stop_kind stripped");
        assert_eq!(kept.route_section_index, None);
        assert_eq!(kept.name, "Anemoculus", "kept web pin must restore its normal web metadata");
        let g = nav.compute_guidance(18.0, 0.0, Some(0.0), 2, None, false, "TRACKING", "G");
        assert!(!g.is_route_mode);
        assert_eq!(g.target.as_ref().map(|p| p.id.as_str()), Some("1001"));

        // Case 2: while the route is active, player turns OFF the filter for "1001" (only "1002" remains).
        // Stopping the route must now drop "1001" too because the web filter no longer shows it.
        let mut nav2 = NavigationController::new();
        nav2.set_pins(vec![web_1001, web_1002.clone()], true, None);
        nav2.load_route_document(doc, Some(0), &[]);
        nav2.set_pins(vec![web_1002], true, None);
        nav2.clear_route_document();
        assert!(!nav2.pins_by_id.contains_key("1001"), "pin removed from web filter must not survive route stop");
        assert!(nav2.pins_by_id.contains_key("1002"));
    }
}
