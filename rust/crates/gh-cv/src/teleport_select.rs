//! Reads which waypoint the player just selected on the open M-Map.
//!
//! Selecting a teleport point opens a panel on the right and draws a white ring around the point.
//! Nothing here runs until the panel is seen, and the panel test only samples a few hundred pixels
//! of the frame the tracking loop captured anyway.

use crate::locator::{
    MapLocator, ViewHint, ViewOptions, ViewRegistration, WORLD_ANCHOR_MAP_IDS, WORLD_ANCHOR_Y_OFFSET,
};
use crate::zoom_slider::ZoomSliderResult;
use gh_core::multimap::WaypointEntry;
use gh_core::ui_layout::{Anchor9, GAMEPAD_HUD_SCALE, ReferenceRect, ui_scale_1440};
use ndarray::ArrayView3;
use std::sync::OnceLock;

const REF_W: f64 = 2560.0;
const REF_H: f64 = 1440.0;
/// Left edge of the panel, reference px.
const PANEL_X: f64 = 1912.0;
/// Panel colours (BGR), measured on 57 recorded teleports: 98 % of panel frames stay within the
/// tolerances once the fade-in ends.
const HEADER_BGR: [i16; 3] = [85, 70, 61];
const HEADER_TOL: i16 = 12;
const BODY_BGR: [i16; 3] = [202, 214, 218];
const BODY_TOL: i16 = 18;

/// Where the panel is drawn. Every rectangle below is given for the keyboard layout.
#[derive(Clone, Copy)]
struct PanelLayout {
    x: f64,
    y: f64,
    scale: f64,
}

const KEYBOARD: PanelLayout = PanelLayout {
    x: PANEL_X,
    y: 0.0,
    scale: 1.0,
};
/// With a controller the game shrinks the panel (and the ring) like the rest of its HUD and moves it
/// in from the corner. Measured on 1080p recordings of game version 7.x, all within 2 reference px.
const CONTROLLER: PanelLayout = PanelLayout {
    x: 1924.0,
    y: 43.5,
    scale: GAMEPAD_HUD_SCALE,
};

impl PanelLayout {
    fn place(self, r: ReferenceRect) -> ReferenceRect {
        ReferenceRect {
            x: self.x + (r.x - PANEL_X) * self.scale,
            y: self.y + r.y * self.scale,
            width: r.width * self.scale,
            height: r.height * self.scale,
            anchor: r.anchor,
        }
    }
}

/// "Region - Place" under the panel title.
const DESTINATION_LINE: ReferenceRect = ReferenceRect {
    x: 1980.0,
    y: 128.0,
    width: 560.0,
    height: 72.0,
    anchor: Anchor9::TopRight,
};

/// Ring geometry at half reference resolution: a thin circle with four diagonal nubs.
const RING_R: f64 = 21.0;
const RING_HALF: i32 = 28;
/// Search radius around the place the icon should be at, half reference px. A statue's icon stands
/// about 9 reference px higher than a waypoint's, and the view may be a few px off.
const RING_SEARCH: i32 = 10;
/// Points this close to the ring's centre can share it, reference px.
const STACKED_R: f64 = 18.0;
/// On recorded frames plain ground scores up to 0.23, a ring 0.5-0.9, or 0.32 on pale ground.
const RING_MIN_SCORE: f32 = 0.30;
/// The runner-up waypoint must score at least this much lower.
const RING_MIN_MARGIN: f32 = 0.12;
/// Without a clear ring, the point is either under the panel or on ground as pale as the ring. More
/// candidates than this say nothing useful.
const MAX_UNCONFIRMED: usize = 6;
const RING_HINT_SCORE: f32 = 0.17;
/// Bigram similarity for the destination text to name a cave floor (OCR garbles diacritics).
const FLOOR_NAME_MIN_SIMILARITY: f64 = 0.7;

#[derive(Debug, Clone, PartialEq)]
pub struct TeleportCandidate {
    pub waypoint_id: i64,
    pub map_id: i32,
    pub x: f64,
    pub y: f64,
    pub floor_id: Option<i32>,
}

impl TeleportCandidate {
    fn from_waypoint(map_id: i32, wp: &WaypointEntry) -> Self {
        Self {
            waypoint_id: wp.id,
            map_id,
            x: wp.x_pos,
            y: wp.y_pos,
            floor_id: wp.point_group.as_ref().and_then(|g| g.floor_id),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TeleportSelection {
    pub candidates: Vec<TeleportCandidate>,
    /// The game itself singled out the one candidate, by its ring or by an unambiguous cave name.
    pub certain: bool,
    /// Frame pixels of the ring, to notice cheaply when another point gets selected.
    pub ring_px: Option<(f64, f64)>,
    /// What the reading rests on, for the app log.
    pub how: String,
}

fn sample_fraction(
    bgr: ArrayView3<'_, u8>,
    rect: ReferenceRect,
    (nx, ny): (usize, usize),
    want: [i16; 3],
    tol: i16,
) -> f64 {
    let (h, w, _) = bgr.dim();
    let (x0, y0, x1, y1) = rect.resolve_in_frame(w, h, REF_W, REF_H);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let mut hit = 0usize;
    for j in 0..ny {
        let y = y0 + (y1 - y0) * (2 * j + 1) / (2 * ny);
        for i in 0..nx {
            let x = x0 + (x1 - x0) * (2 * i + 1) / (2 * nx);
            hit += usize::from((0..3).all(|k| (i16::from(bgr[[y, x, k]]) - want[k]).abs() <= tol));
        }
    }
    hit as f64 / (nx * ny) as f64
}

/// `true` while the fully faded-in "Teleport Waypoint" panel is on screen.
pub fn is_teleport_panel_open(bgr: ArrayView3<'_, u8>) -> bool {
    panel_layout(bgr).is_some()
}

/// The layout of the panel on screen, if there is one.
fn panel_layout(bgr: ArrayView3<'_, u8>) -> Option<PanelLayout> {
    let (h, w, c) = bgr.dim();
    if c < 3 || w < 640 || h < 360 {
        return None;
    }
    let rect = |x, y, width, height| ReferenceRect {
        x,
        y,
        width,
        height,
        anchor: Anchor9::TopRight,
    };
    // Above the title text, which may take two lines, then the plain lower half of the panel.
    let (header, body) = (
        rect(PANEL_X + 20.0, 2.0, 600.0, 4.0),
        rect(PANEL_X + 20.0, 760.0, 610.0, 480.0),
    );
    [KEYBOARD, CONTROLLER].into_iter().find(|l| {
        sample_fraction(bgr, l.place(header), (16, 2), HEADER_BGR, HEADER_TOL) >= 0.8
            && sample_fraction(bgr, l.place(body), (16, 10), BODY_BGR, BODY_TOL) >= 0.85
    })
}

/// Pixels `(x0, y0, x1, y1)` of the line that names the destination.
pub(crate) fn destination_line_px(bgr: ArrayView3<'_, u8>) -> (usize, usize, usize, usize) {
    let (h, w, _) = bgr.dim();
    panel_layout(bgr)
        .unwrap_or(KEYBOARD)
        .place(DESTINATION_LINE)
        .resolve_in_frame(w, h, REF_W, REF_H)
}

/// Screen px per reference px of the ring.
fn ring_ui(bgr: ArrayView3<'_, u8>) -> f64 {
    let (h, w, _) = bgr.dim();
    ui_scale_1440(w, h) * panel_layout(bgr).unwrap_or(KEYBOARD).scale
}

/// Coarse brightness grid of the destination line, to notice when the panel shows another place.
pub fn destination_signature(bgr: ArrayView3<'_, u8>) -> Vec<u8> {
    let (x0, y0, x1, y1) = destination_line_px(bgr);
    let (nx, ny) = (120, 8);
    (0..nx * ny)
        .map(|i| {
            let x = x0 + (x1 - x0) * (i % nx) / nx;
            let y = y0 + (y1 - y0) * (i / nx) / ny;
            bgr[[y, x, 1]]
        })
        .collect()
}

/// Zero-mean ring template: `(dx, dy, weight)` with unit norm, over a band around the circle.
fn ring_template() -> &'static [(i32, i32, f32)] {
    static TPL: OnceLock<Vec<(i32, i32, f32)>> = OnceLock::new();
    TPL.get_or_init(|| {
        let mut v = Vec::new();
        for dy in -RING_HALF..=RING_HALF {
            for dx in -RING_HALF..=RING_HALF {
                let r = f64::from(dx).hypot(f64::from(dy));
                if !(15.0..28.0).contains(&r) {
                    continue;
                }
                let diag = (f64::from(dy).abs().atan2(f64::from(dx).abs())
                    - std::f64::consts::FRAC_PI_4)
                    .abs();
                let on = (r - RING_R).abs() <= 1.6 || (diag < 0.12 && (RING_R..25.0).contains(&r));
                v.push((dx, dy, f32::from(u8::from(on))));
            }
        }
        let mean = v.iter().map(|t| t.2).sum::<f32>() / v.len() as f32;
        let norm = v.iter().map(|t| (t.2 - mean).powi(2)).sum::<f32>().sqrt();
        for t in &mut v {
            t.2 = (t.2 - mean) / norm;
        }
        v
    })
}

/// Best correlation (-1..1) of the selection ring within `RING_SEARCH` of `(cx, cy)`, and where.
fn ring_score(bgr: ArrayView3<'_, u8>, cx: f64, cy: f64, ui: f64) -> (f32, f64, f64) {
    let (h, w, _) = bgr.dim();
    let half = (RING_HALF + RING_SEARCH) as usize;
    let side = 2 * half + 1;
    // Whiteness (min channel) around the point, resampled to half reference resolution.
    let step = 2.0 * ui;
    let mut patch = vec![0.0_f32; side * side];
    for j in 0..side {
        let y = cy + (j as f64 - half as f64) * step;
        for i in 0..side {
            let x = cx + (i as f64 - half as f64) * step;
            // Average two diagonal texels: the ring is only ~3 px wide.
            let mut sum = 0.0;
            for (ox, oy) in [(0.0, 0.0), (0.5 * step, 0.5 * step)] {
                let (px, py) = ((x + ox).round(), (y + oy).round());
                if px >= 0.0 && py >= 0.0 && (px as usize) < w && (py as usize) < h {
                    let (px, py) = (px as usize, py as usize);
                    sum += f32::from(bgr[[py, px, 0]].min(bgr[[py, px, 1]]).min(bgr[[py, px, 2]]));
                }
            }
            patch[j * side + i] = 0.5 * sum;
        }
    }
    let tpl = ring_template();
    let n = tpl.len() as f32;
    let eval = |sx: i32, sy: i32| -> f32 {
        let (mut s, mut s2, mut dot) = (0.0_f32, 0.0_f32, 0.0_f32);
        for &(dx, dy, t) in tpl {
            let j = (half as i32 + sy + dy) as usize;
            let i = (half as i32 + sx + dx) as usize;
            let v = patch[j * side + i];
            s += v;
            s2 += v * v;
            dot += v * t;
        }
        let var = s2 - s * s / n;
        // Flat ground has no ring; the floor also keeps noise from scoring high.
        if var < 9.0 * n { 0.0 } else { dot / var.sqrt() }
    };
    let mut best = (f32::MIN, 0, 0);
    let mut consider = |sx: i32, sy: i32| {
        let v = eval(sx, sy);
        if v > best.0 {
            best = (v, sx, sy);
        }
    };
    for sy in (-RING_SEARCH..=RING_SEARCH).step_by(2) {
        for sx in (-RING_SEARCH..=RING_SEARCH).step_by(2) {
            consider(sx, sy);
        }
    }
    let (_, bx, by) = best;
    for sy in (by - 1).max(-RING_SEARCH)..=(by + 1).min(RING_SEARCH) {
        for sx in (bx - 1).max(-RING_SEARCH)..=(bx + 1).min(RING_SEARCH) {
            let v = eval(sx, sy);
            if v > best.0 {
                best = (v, sx, sy);
            }
        }
    }
    (best.0, cx + f64::from(best.1) * step, cy + f64::from(best.2) * step)
}

/// `true` while the ring found earlier is still at `px`, i.e. the selection has not changed.
pub fn is_ring_still_at(bgr: ArrayView3<'_, u8>, px: (f64, f64)) -> bool {
    bgr.dim().2 >= 3 && ring_score(bgr, px.0, px.1, ring_ui(bgr)).0 >= RING_MIN_SCORE
}

/// Finds the selected teleport point on a frame where [`is_teleport_panel_open`] holds.
pub fn read_teleport_selection(
    locator: &MapLocator,
    bgr: ArrayView3<'_, u8>,
    slider: Option<&ZoomSliderResult>,
) -> Option<TeleportSelection> {
    let (h, w, c) = bgr.dim();
    if c < 3 || h == 0 || w == 0 {
        return None;
    }
    let text = locator.read_teleport_panel_text(bgr).unwrap_or_default();
    let is_cave = has_layer_badge(bgr);
    let (named, exact) = if is_cave {
        points_of_named_cave(locator, &text)
    } else {
        (Vec::new(), false)
    };
    if named.len() == 1 && exact {
        return Some(TeleportSelection {
            candidates: named,
            certain: true,
            ring_px: None,
            how: format!("name \"{text}\""),
        });
    }
    let hints: Vec<ViewHint> = match named.first() {
        Some(c) => vec![ViewHint::Map(c.map_id)],
        None => locator
            .maps_for_destination(&text)
            .into_iter()
            .map(ViewHint::Map)
            .collect(),
    };
    let opts = ViewOptions {
        allow_terrain_only: false,
        translation_votes: true,
    };
    let from_view = locator
        .locate_view_first_confident(bgr, slider, &hints, opts)
        .filter(ViewRegistration::is_confident)
        .and_then(|v| {
            let found = select_from_view(locator, bgr, &v, is_cave, &named);
            if found.as_ref().is_some_and(|s| s.ring_px.is_some()) || !named.is_empty() {
                return found;
            }
            // Some points the game shows with (or without) a layer are listed the other way round.
            select_from_view(locator, bgr, &v, !is_cave, &named)
                .filter(|s| s.ring_px.is_some())
                .map(|s| TeleportSelection { certain: false, ..s })
                .or(found)
        })
        .map(|sel| TeleportSelection {
            how: format!("{}, text \"{text}\"", sel.how),
            ..sel
        });
    from_view.or_else(|| {
        (1..=MAX_UNCONFIRMED).contains(&named.len()).then_some(TeleportSelection {
            candidates: named,
            certain: false,
            ring_px: None,
            how: format!("similar name \"{text}\""),
        })
    })
}

fn select_from_view(
    locator: &MapLocator,
    bgr: ArrayView3<'_, u8>,
    view: &ViewRegistration,
    is_cave: bool,
    named: &[TeleportCandidate],
) -> Option<TeleportSelection> {
    let (h, w, _) = bgr.dim();
    let ui = ring_ui(bgr);
    let (map_id, scale, tx, ty) = (view.map_id, view.scale, view.tx, view.ty);
    let panel_x =
        w as f64 - (REF_W - panel_layout(bgr).unwrap_or(KEYBOARD).x) * ui_scale_1440(w, h);
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    // The game draws icons above the spot they stand for, the more so the further the map is zoomed
    // in: with a close zoom the ring is far outside the search radius of the spot itself.
    let raise_w = if WORLD_ANCHOR_MAP_IDS.contains(&map_id) { WORLD_ANCHOR_Y_OFFSET } else { 0.0 };
    // (score, ring x, ring y, projected x, projected y, point)
    let mut scored: Vec<(f32, f64, f64, f64, f64, TeleportCandidate)> = Vec::new();
    let mut hidden = Vec::new();
    for wp in locator.waypoints_for_map(map_id) {
        let (px, py) = ((wp.x_pos - tx) / scale, (wp.y_pos + raise_w - ty) / scale);
        let cand = TeleportCandidate::from_waypoint(map_id, wp);
        if !(px >= 0.0 && py >= 0.0 && px < w as f64 && py < h as f64)
            || cand.floor_id.is_some() != is_cave
            || !(named.is_empty() || named.contains(&cand))
        {
            continue;
        }
        if px >= panel_x - 2.0 * RING_R * ui {
            hidden.push(cand);
        } else {
            let (score, rx, ry) = ring_score(bgr, px, py, ui);
            scored.push((score, rx, ry, px, py, cand));
        }
    }
    if let Some(&(score, rx, ry, ..)) = scored.iter().max_by(|a, b| a.0.total_cmp(&b.0))
        && score >= RING_MIN_SCORE
    {
        let ring_r = 2.0 * RING_R * ui;
        let runner_up = scored
            .iter()
            .filter(|s| (s.1 - rx).hypot(s.2 - ry) > ring_r)
            .map(|s| s.0)
            .fold(f32::MIN, f32::max);
        if score - runner_up >= RING_MIN_MARGIN {
            // Stacked points (surface above cave) can share one ring: keep them all, nearest first.
            let mut inside: Vec<(f64, TeleportCandidate)> = scored
                .into_iter()
                .map(|s| ((s.3 - rx).hypot(s.4 - ry), s.5))
                .collect();
            inside.sort_by(|a, b| a.0.total_cmp(&b.0));
            let near = inside[0].0.max(STACKED_R * ui);
            inside.retain(|(d, _)| *d <= near);
            return Some(TeleportSelection {
                certain: inside.len() == 1,
                candidates: inside.into_iter().map(|(_, c)| c).collect(),
                ring_px: Some((rx, ry)),
                how: format!(
                    "ring {score:.2} (next {runner_up:.2}) at ({rx:.0}, {ry:.0}), map {map_id} scale {scale:.3}"
                ),
            });
        }
    }
    let mut candidates = hidden;
    if candidates.len() > MAX_UNCONFIRMED {
        return None;
    }
    // A faint ring on pale ground: worth checking against the minimap, not worth trusting.
    scored.retain(|s| s.0 >= RING_HINT_SCORE);
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let faint = scored.into_iter().take(2).map(|s| s.5);
    candidates.splice(0..0, faint);
    candidates.truncate(MAX_UNCONFIRMED);
    (!candidates.is_empty()).then_some(TeleportSelection {
        candidates,
        certain: false,
        ring_px: None,
        how: format!("no clear ring, map {map_id} scale {scale:.3}"),
    })
}

/// Blue layers badge beside the panel title: the destination lies underground.
fn has_layer_badge(bgr: ArrayView3<'_, u8>) -> bool {
    let (h, w, _) = bgr.dim();
    let (x0, y0, x1, y1) = panel_layout(bgr)
        .unwrap_or(KEYBOARD)
        .place(ReferenceRect {
            x: 1951.0,
            y: 47.0,
            width: 40.0,
            height: 40.0,
            anchor: Anchor9::TopRight,
        })
        .resolve_in_frame(w, h, REF_W, REF_H);
    let blue = (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (y, x)))
        .filter(|&(y, x)| {
            bgr[[y, x, 0]] > 180 && (100..190).contains(&bgr[[y, x, 1]]) && bgr[[y, x, 2]] < 90
        })
        .count();
    // About 26 % of this box, against 1 % for surface points.
    blue * 100 >= (y1 - y0) * (x1 - x0) * 12
}

/// The panel often names the cave floor itself, which settles map and floor without reading the
/// map behind it. Returns the teleport points on that floor, and whether no other floor fits the
/// name better. Only floors with a teleport point count: the panel shortens "Hall - Front" to
/// "Hall", which then looks more like "Hall - Back", where nobody can teleport.
fn points_of_named_cave(locator: &MapLocator, text: &str) -> (Vec<TeleportCandidate>, bool) {
    // "Region - Place"
    let place = text
        .split_once(['-', '\u{2013}', '\u{2014}'])
        .map_or(text, |(_, place)| place);
    let want = bigrams(place);
    let points_on = |map_id: i32, floor_id: i32| {
        locator
            .waypoints_for_map(map_id)
            .iter()
            .map(move |wp| TeleportCandidate::from_waypoint(map_id, wp))
            .filter(move |c| c.floor_id == Some(floor_id))
    };
    let (mut best, mut best_any) = (0.0, 0.0_f64);
    let mut floors: Vec<(i32, i32)> = Vec::new();
    for (map_id, floor_id, name, name_en) in locator.floor_names() {
        let sim = std::iter::once(name)
            .chain(name_en)
            .map(|n| similarity(&want, &bigrams(n)))
            .fold(0.0, f64::max);
        best_any = best_any.max(sim);
        if sim < FLOOR_NAME_MIN_SIMILARITY || points_on(map_id, floor_id).next().is_none() {
            continue;
        }
        if sim > best + 1e-9 {
            best = sim;
            floors.clear();
        }
        if (sim - best).abs() <= 1e-9 {
            floors.push((map_id, floor_id));
        }
    }
    let points = floors
        .iter()
        .flat_map(|&(map_id, floor_id)| points_on(map_id, floor_id))
        .collect();
    (points, best + 1e-9 >= best_any)
}

/// Letter pairs of `s` without case, diacritics and punctuation, sorted.
fn bigrams(s: &str) -> Vec<(char, char)> {
    let c: Vec<char> = MapLocator::normalize_region_text(s)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    let mut v: Vec<(char, char)> = c.windows(2).map(|w| (w[0], w[1])).collect();
    v.sort_unstable();
    v
}

/// Dice coefficient of two sorted bigram lists; 0 for names too short to tell apart.
fn similarity(a: &[(char, char)], b: &[(char, char)]) -> f64 {
    if a.len() < 4 || b.len() < 4 {
        return 0.0;
    }
    let (mut i, mut j, mut common) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
        }
    }
    2.0 * common as f64 / (a.len() + b.len()) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locator::LocatorPaths;
    use ndarray::Array3;

    const DB: &str = r#"{
        "version": "4.0.0",
        "maps": {
            "2": {
                "id": 2, "name": "Teyvat",
                "point_groups": [{
                    "id": 9, "map_id": 2, "name": "g",
                    "floors": [
                        {"id": 356, "floor_name": "Hang Động Cây Tinh Thể", "floor_name_en": "Crystal Tree Grotto", "index": 0},
                        {"id": 357, "floor_name": "Khu Mỏ Bỏ Hoang", "floor_name_en": "Abandoned Mine", "index": 1}
                    ]
                }],
                "waypoints": [
                    {"id": 1, "label_id": 3, "is_primary": true, "x_pos": 500.0, "y_pos": 400.0, "map_id": 2},
                    {"id": 2, "label_id": 3, "is_primary": true, "x_pos": 900.0, "y_pos": 700.0, "map_id": 2},
                    {"id": 3, "label_id": 3, "is_primary": true, "x_pos": 2200.0, "y_pos": 700.0, "map_id": 2},
                    {"id": 4, "label_id": 3, "is_primary": true, "x_pos": 900.0, "y_pos": 700.0, "map_id": 2, "point_group": {"group_id": 9, "floor_id": 356}},
                    {"id": 5, "label_id": 3, "is_primary": true, "x_pos": 100.0, "y_pos": 100.0, "map_id": 2, "point_group": {"group_id": 9, "floor_id": 357}},
                    {"id": 6, "label_id": 3, "is_primary": true, "x_pos": 180.0, "y_pos": 100.0, "map_id": 2, "point_group": {"group_id": 9, "floor_id": 357}}
                ]
            }
        }
    }"#;

    fn locator(tag: &str) -> MapLocator {
        locator_with(tag, DB)
    }

    fn locator_with(tag: &str, json: &str) -> MapLocator {
        let dir = std::env::temp_dir().join(format!("gh_tpsel_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("multimap.json");
        std::fs::write(&db, json).unwrap();
        let missing = |n: &str| Some(dir.join(n));
        let loc = MapLocator::with_paths(
            LocatorPaths {
                db_path: Some(db),
                terrain_npz_path: missing("t.npz"),
                cave_masks_npz_path: missing("c.npz"),
                ui_anchors_npz_path: missing("u.npz"),
                legacy_underground_db_path: missing("ug.json"),
            },
            None,
        );
        let _ = std::fs::remove_dir_all(&dir);
        loc
    }

    /// Map frame of the given size (screen px = world units at 1440p) with the panel open.
    fn frame(w: usize, h: usize, badge: bool, ring: Option<(f64, f64)>) -> Array3<u8> {
        frame_in(KEYBOARD, w, h, badge, ring)
    }

    fn frame_in(l: PanelLayout, w: usize, h: usize, badge: bool, ring: Option<(f64, f64)>) -> Array3<u8> {
        let ui = ui_scale_1440(w, h);
        Array3::from_shape_fn((h, w, 3), |(y, x, k)| {
            let (fx, fy) = (x as f64, y as f64);
            // Position on the panel, in keyboard-layout px.
            let u = ((fx - w as f64) / ui + REF_W - l.x) / l.scale + PANEL_X;
            let v = (fy / ui - l.y) / l.scale;
            let inside = l.scale == 1.0 || (u < 2565.0 && (0.0..1493.0).contains(&v));
            if u >= PANEL_X && inside {
                if badge && (u - 1971.0).hypot(v - 67.0) <= 13.0 {
                    return [230, 150, 20][k];
                }
                return if v < 95.0 { HEADER_BGR[k] } else { BODY_BGR[k] } as u8;
            }
            // Uneven ground, so the ring has something to stand out from.
            let ground = 90.0 + 25.0 * (fx * 0.05).sin() + 20.0 * (fy * 0.07).cos();
            let on_ring = ring.is_some_and(|(cx, cy)| {
                ((fx - cx).hypot(fy - cy) / (ui * l.scale) - 2.0 * RING_R).abs() <= 2.5
            });
            if on_ring { 250 } else { ground as u8 }
        })
    }

    fn view(scale: f64) -> ViewRegistration {
        ViewRegistration {
            map_id: 2,
            scale,
            tx: 0.0,
            ty: 0.0,
            inliers_count: 8,
            rmse: 1.0,
            terrain_score: 0.5,
            terrain_only: false,
            zoom_ratio_t: None,
            is_underground: false,
            candidates_count: 8,
        }
    }

    fn ids(sel: &TeleportSelection) -> Vec<i64> {
        sel.candidates.iter().map(|c| c.waypoint_id).collect()
    }

    #[test]
    fn panel_is_recognized_only_when_fully_shown() {
        for (w, h) in [(2560, 1440), (1920, 1080), (1440, 900), (3440, 1440)] {
            let f = frame(w, h, false, None);
            assert!(is_teleport_panel_open(f.view()), "{w}x{h}");
            // Halfway through its fade-in the map still shines through.
            let faded = f.mapv(|v| v / 2 + 40);
            assert!(!is_teleport_panel_open(faded.view()), "{w}x{h} faded");
        }
        for v in [0u8, 90, 214, 255] {
            let plain = Array3::<u8>::from_elem((1440, 2560, 3), v);
            assert!(!is_teleport_panel_open(plain.view()), "plain {v}");
        }
        // The map list drawer has the header colour all the way down.
        let drawer = Array3::from_shape_fn((1440, 2560, 3), |(_, _, k)| HEADER_BGR[k] as u8);
        assert!(!is_teleport_panel_open(drawer.view()));
    }

    #[test]
    fn ring_singles_out_the_selected_point_at_any_resolution() {
        let loc = locator("ring");
        for (w, h) in [(2560, 1440), (1920, 1080)] {
            let ui = ui_scale_1440(w, h);
            let f = frame(w, h, false, Some((900.0 * ui + 3.0, 700.0 * ui - 4.0)));
            let sel = select_from_view(&loc, f.view(), &view(1.0 / ui), false, &[]).unwrap();
            assert!(sel.certain, "{w}x{h}: {sel:?}");
            assert_eq!(ids(&sel), [2]);
            let px = sel.ring_px.unwrap();
            assert!(is_ring_still_at(f.view(), px));
            assert!(!is_ring_still_at(frame(w, h, false, None).view(), px));
        }
    }

    /// GitHub issue #13: with a controller the destination was never read.
    #[test]
    fn controller_panel_is_read_like_the_keyboard_one() {
        let loc = locator("controller");
        for (w, h) in [(2560, 1440), (1920, 1080), (3440, 1440)] {
            let ui = ui_scale_1440(w, h);
            for (badge, want) in [(false, 2), (true, 4)] {
                let f = frame_in(CONTROLLER, w, h, badge, Some((900.0 * ui + 2.0, 700.0 * ui - 3.0)));
                assert!(is_teleport_panel_open(f.view()), "{w}x{h}");
                assert!(!is_teleport_panel_open(f.mapv(|v| v / 2 + 40).view()), "{w}x{h} faded");
                assert_eq!(has_layer_badge(f.view()), badge, "{w}x{h}");
                let sel = select_from_view(&loc, f.view(), &view(1.0 / ui), badge, &[]).unwrap();
                assert_eq!((ids(&sel), sel.certain), (vec![want], true), "{w}x{h}: {sel:?}");
                assert!(is_ring_still_at(f.view(), sel.ring_px.unwrap()));
            }
        }
    }

    /// Real 7.x frames played with a controller (15940 on a PC, the others on a PS5); 12 and 50054 are
    /// statues. Four of the five were confirmed by where the player landed.
    #[test]
    fn real_controller_frames_name_their_destination() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let (db, npz) = (root.join("data/multimap_v4.json"), root.join("data/terrain_n2_v4.npz"));
        if !db.is_file() || !npz.is_file() {
            return;
        }
        let loc = MapLocator::with_paths(
            LocatorPaths {
                db_path: Some(db),
                terrain_npz_path: Some(npz),
                cave_masks_npz_path: Some("missing.npz".into()),
                ui_anchors_npz_path: Some("missing.npz".into()),
                legacy_underground_db_path: Some("missing.json".into()),
            },
            None,
        );
        for want in [15940, 12, 50054, 53863, 88128] {
            let png = root.join(format!("scratch/frame_fixtures/controller_mmap_{want}.png"));
            if !png.is_file() {
                continue;
            }
            let img = crate::image_io::read_image_bgr(&png).expect("frame");
            assert!(is_teleport_panel_open(img.view()), "{want}");
            let opts = ViewOptions { allow_terrain_only: false, translation_votes: true };
            let v = loc.locate_view_first_confident(img.view(), None, &[ViewHint::Map(2)], opts).unwrap();
            let sel = select_from_view(&loc, img.view(), &v, false, &[]).unwrap();
            assert_eq!((ids(&sel), sel.certain), (vec![want], true), "{sel:?}");
        }
    }

    /// Icons stand 8.5 world units above their spot, which is many pixels on a map zoomed in close.
    #[test]
    fn ring_is_found_above_the_spot_on_a_close_zoom() {
        let loc = locator("close");
        let mut v = view(0.35);
        (v.tx, v.ty) = (900.0 - 0.35 * 900.0, 700.0 - 0.35 * 700.0);
        let f = frame(2560, 1440, false, Some((900.0, 700.0 - 8.5 / 0.35)));
        let sel = select_from_view(&loc, f.view(), &v, false, &[]).unwrap();
        assert_eq!((ids(&sel), sel.certain), (vec![2], true), "{sel:?}");
    }

    #[test]
    fn layer_badge_tells_stacked_points_apart() {
        let loc = locator("badge");
        for (badge, want) in [(false, 2), (true, 4)] {
            let f = frame(2560, 1440, badge, Some((900.0, 700.0)));
            assert_eq!(has_layer_badge(f.view()), badge);
            let sel = select_from_view(&loc, f.view(), &view(1.0), badge, &[]).unwrap();
            assert_eq!((ids(&sel), sel.certain), (vec![want], true));
        }
    }

    #[test]
    fn without_a_ring_only_points_under_the_panel_remain_and_are_not_trusted() {
        let loc = locator("hidden");
        let f = frame(2560, 1440, false, None);
        let sel = select_from_view(&loc, f.view(), &view(1.0), false, &[]).unwrap();
        assert_eq!((ids(&sel), sel.certain), (vec![3], false));
    }

    #[test]
    fn garbled_cave_names_still_find_their_floor() {
        let loc = locator("name");
        let find = |t: &str| -> Vec<i64> {
            points_of_named_cave(&loc, t).0.iter().map(|c| c.waypoint_id).collect()
        };
        assert_eq!(find("Snezhnaya - Hang Déng Cäy Tinh Thé"), [4]);
        assert_eq!(find("Snezhnaya \u{2014} Crystal Tree Grotto"), [4]);
        assert_eq!(find("Khu MÖ Bó Hoang"), [5, 6]);
        for t in ["", "Liyue - Män Läm", "Fontaine - Döi Capitolinus", "-"] {
            assert_eq!(find(t), [0i64; 0], "{t}");
        }
    }

    #[test]
    fn shortened_cave_name_points_to_the_floor_one_can_teleport_to() {
        let floor = |id: i32, name: &str| {
            format!(
                r#"{{"id": {id}, "floor_name": "{name}", "floor_short": "B1", "index": 0,
                "overlay": {{"url": "https://x/{id}.png", "l_x": 0, "l_y": 0, "r_x": 9, "r_y": 9}}}}"#
            )
        };
        let json = format!(
            r#"{{"version": "4.0.0", "maps": {{"37": {{"id": 37, "name": "Temple",
                "point_groups": [{{"id": 199, "map_id": 37, "name": "", "floors": [{}, {}]}}],
                "waypoints": [{{"id": 96380, "label_id": 3, "is_primary": true, "x_pos": 93, "y_pos": 416,
                    "area_id": 0, "map_id": 37, "z_level": 0, "icon_sign": 1,
                    "point_group": {{"group_id": 199, "floor_id": 284}}}}]}}}}}}"#,
            floor(285, "Dien Tru Khong Gian - Sanh Sau"),
            floor(284, "Dien Tru Khong Gian - Sanh Truoc"),
        );
        let loc = locator_with("short", &json);
        let find = |t: &str| {
            let (points, exact) = points_of_named_cave(&loc, t);
            (points.iter().map(|c| c.waypoint_id).collect::<Vec<_>>(), exact)
        };
        assert_eq!(find("Temple - Dien Tru Khong Gian - Sanh Truoc"), (vec![96380], true));
        // Reads more like the rear hall, which has no teleport point: likely, but to be checked.
        assert_eq!(find("Temple - Dien Tru Khong Gian"), (vec![96380], false));
    }
}
