//! Unified HoYoLAB-style pure-Rust Native World Map renderer (`tiny-skia` + `cosmic-text`,
//! zero GPU/VRAM, zero WebView2). Combines full-bleed map canvas (`crate::map_viewport`),
//! collapsible left pin-filter sidebar with real circular HoYoLAB category icons, floating
//! top-right status/control pills, floor elevator, and mutually exclusive right drawer
//! (`PinDetail` or 3-tab `Settings`).

use super::layout::{
    ContextMenuState, DRAWER_MARGIN, DRAWER_TOP, DRAWER_W, FloorViewMode, InputField, LogicalRect,
    MAX_WORLD_MAP_VISIBLE_PINS, RightDrawerMode, RoutesDrawerTab, SIDEBAR_MARGIN, SIDEBAR_W,
    SettingsTab, VirtualPinRow, WorldMapHitRegion, WorldMapHitTarget, WorldMapPinDetail,
    WorldMapSnapshot, WorldMapUiState, build_matching_pin_hits, build_visible_pin_rows,
    fold_search_text,
};
use crate::HudResult;
use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use crate::map_viewport::{
    CachedMapMeta, DecodedAssetBank, IconKey, MarkerUiKind, ViewportCamera,
    build_floor_vertical_meta, build_rounded_rect_path, decode_bounded_image,
    draw_hoyolab_marker, draw_map_tiles_with_quality,
    draw_player_fov_and_arrow_world_map, draw_route_continuity_threads, draw_route_legs,
    draw_target_beacon_ring, draw_underground_overlay, is_pin_same_floor, resolve_floor_overlay,
    resolve_floor_vertical_rel, rgba_image_to_pixmap,
};
use crate::nav_hud::LOCKED_TARGET_GOLD;
use crate::radar_map::{DEFAULT_RADAR_ROUTE_COLOR, RadarAssetSource, RadarPin, RadarTargetHint};
use crate::ui_theme::{
    AMBER_STANDBY, ANTIQUE_GOLD, BRIGHT_GOLD, CRIMSON_OFFLINE, DARK_INK, EMERALD_ACTIVE,
    HAIRLINE_GOLD, HAIRLINE_GOLD_STRONG, MUTED_INK, OBS_SURFACE_HEAD,
    OBS_SURFACE_HOVER, OBS_SURFACE_INSET, OBS_SURFACE_RAISED, OBS_SURFACE_SOLID, PARCHMENT_INK, PARCHMENT_SECONDARY,
    TAB_ACTIVE_WASH, TELEMETRY_CYAN, ThemeAssets, draw_circle, draw_concentric_switch,
    draw_double_bevel_sheet, draw_filigree_frame, draw_four_point_star, draw_gear_icon, draw_line,
    draw_recenter_icon, draw_rosette_watermark, draw_scrollbar, draw_slider, fill_rounded_rect,
    stroke_circle, stroke_rounded_rect,
};
use cosmic_text::{Ellipsize, Wrap};
use gh_core::i18n::t_lang;
use gh_core::multimap::MultimapDb;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapPaint, Transform,
};

const MAP_OCEAN_RGBA: [u8; 4] = [0x14, 0x1A, 0x26, 0xFF];
/// 1:1 HoYoLAB Web Map CSS marker proportions (`~33 px` circular pin head, `~28.5 px` waypoint,
/// matching HoYoLAB `ciLayer` alongside `.gh-player-marker-wrap` 28 px disc + 30 px dart).
const WM_PIN_SCALE: f32 = 1.06;
const WM_WAYPOINT_SCALE: f32 = 0.92;
const GROUP_ROW_H: f32 = 30.0;
const CAT_ROW_H: f32 = 38.0;
const ACTIVE_RAIL_W: f32 = 46.0;

pub struct WorldMapRenderOutput {
    pub pixmap: Pixmap,
    pub hits: Vec<WorldMapHitRegion>,
    pub visible_pins: usize,
    pub visible_pins_screen: Vec<(f32, f32, String, bool)>,
    pub hits_preserved: bool,
    pub vis_pins_skipped: bool,
    pub dirty_rect_px: Option<(u32, u32, u32, u32)>,
    pub sidebar_max_scroll_y: f32,
    pub group_rail_max_scroll_y: f32,
    pub active_rail_max_scroll_y: f32,
    pub drawer_max_scroll_y: f32,
    pub slider_track_logical: Option<(f32, f32)>,
    pub ime_anchor_logical: (f32, f32),
    pub paint_ms: f32,
    pub has_missing_tiles: bool,
}

fn tr(lang: &str, key: &str) -> String {
    t_lang(key, Some(lang), &[])
}

fn tr_fmt(lang: &str, key: &str, args: &[(&str, &str)]) -> String {
    t_lang(key, Some(lang), args)
}

fn lang_short_label(lang: &str) -> &'static str {
    match lang {
        "vi" => "VI",
        "ja" => "JA",
        "ru" => "RU",
        "zh-hans" => "简",
        _ => "EN",
    }
}

/// `(map_id, label_id, dpi_q, icon_sign, z_level, floor_rel, is_wp, has_icon, op_bucket)`
type BakedPinKey = (i32, i32, u16, u8, i8, u8, bool, bool, u8);

#[derive(Clone)]
pub struct BakedSprite {
    pub pixmap: Arc<Pixmap>,
    pub ox: f32,
    pub oy: f32,
}

fn opacity_bucket(op: f32) -> (u8, f32) {
    if op >= 0.99 {
        (0, 1.0)
    } else if (op - 0.92).abs() < 0.015 {
        (1, 0.92)
    } else if (op - 0.46).abs() < 0.015 {
        (2, 0.46)
    } else if (op - 0.42).abs() < 0.015 {
        (3, 0.42)
    } else {
        (4, 1.0)
    }
}

fn tight_crop_sprite(sprite: Pixmap, half_px: f32) -> Option<BakedSprite> {
    let w = sprite.width() as usize;
    let h = sprite.height() as usize;
    let data = sprite.data();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in 0..h {
        let row = &data[y * w * 4..(y + 1) * w * 4];
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            if px[3] != 0 {
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let cw = (max_x - min_x + 1) as u32;
    let ch = (max_y - min_y + 1) as u32;
    let mut cropped = Pixmap::new(cw, ch)?;
    let dst = cropped.data_mut();
    let cstride = cw as usize * 4;
    let sstride = w * 4;
    for r in 0..ch as usize {
        let s_off = (min_y + r) * sstride + min_x * 4;
        let d_off = r * cstride;
        dst[d_off..d_off + cstride].copy_from_slice(&data[s_off..s_off + cstride]);
    }
    Some(BakedSprite {
        pixmap: Arc::new(cropped),
        ox: half_px - min_x as f32,
        oy: half_px - min_y as f32,
    })
}

const MAX_BAKED_PINS: usize = 1_024;
const MAX_BAKED_ROUTE_BADGES: usize = 256;

fn draw_five_point_star(
    pm: &mut tiny_skia::PixmapMut<'_>,
    cx: f32,
    cy: f32,
    outer_r: f32,
    inner_r: f32,
    rgba: [u8; 4],
) {
    let mut pb = PathBuilder::new();
    for i in 0..10 {
        let ang = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::PI / 5.0;
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        let px = cx + ang.cos() * r;
        let py = cy + ang.sin() * r;
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn hud_pos_label(lang: &str, mode: &str) -> String {
    match mode {
        "under_minimap" => tr(lang, "ui.wm.hud_pos.under_minimap"),
        "right_of_minimap" => tr(lang, "ui.wm.hud_pos.right_of_minimap"),
        "top_center" => tr(lang, "ui.wm.hud_pos.top_center"),
        "bottom_center" => tr(lang, "ui.wm.hud_pos.bottom_center"),
        "custom" => tr(lang, "ui.wm.hud_pos.custom"),
        _ => tr(lang, "ui.wm.hud_pos.under_minimap"),
    }
}

fn guide_zoom_label(lang: &str, mode: &str) -> String {
    match mode {
        "compact" => tr(lang, "ui.wm.ctrl.zoom_compact"),
        "large" => tr(lang, "ui.wm.ctrl.zoom_large"),
        _ => tr(lang, "ui.wm.ctrl.zoom_cycle"),
    }
}

fn guide_source_label(lang: &str, mode: &str) -> String {
    match mode {
        "community" => tr(lang, "ui.wm.ctrl.guide_src_community"),
        "hoyolab" => tr(lang, "ui.wm.ctrl.guide_src_hoyolab"),
        _ => tr(lang, "ui.wm.ctrl.guide_src_auto"),
    }
}

fn web_provider_display_name(lang: &str, provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "hoyolab" => "HoYoLAB",
        "miyoushe" => {
            if lang == "zh-hans" {
                "米游社"
            } else {
                "Miyoushe"
            }
        }
        "appsample" => "AppSample",
        "kongying" => "Kongying",
        _ => "Web Map",
    }
}

fn mmap_mode_label(lang: &str, mode: &str) -> String {
    match mode {
        "minimal" => tr(lang, "ui.wm.ctrl.mmap_minimal"),
        "off" => tr(lang, "ui.wm.ctrl.mmap_off"),
        _ => tr(lang, "ui.wm.ctrl.mmap_full"),
    }
}

fn format_short_age(now_ms: u64, ts_ms: u64) -> String {
    let diff_s = now_ms.saturating_sub(ts_ms) / 1000;
    if diff_s < 3600 {
        format!("{}m", (diff_s / 60).max(1))
    } else if diff_s < 86_400 {
        format!("{}h", diff_s / 3600)
    } else {
        format!("{}d", diff_s / 86_400)
    }
}

/// Inserts a caret marker (`|`) or tail-clips long single-line inputs so the edited end stays visible.
fn format_input_display(raw: &str, ime: &str, focused: bool, caret_chars: usize, max_chars: usize) -> String {
    if !focused {
        return raw.to_owned();
    }
    let chars: Vec<char> = raw.chars().collect();
    let c = caret_chars.min(chars.len());
    let mut out = String::with_capacity(raw.len() + ime.len() + 2);
    for ch in &chars[..c] {
        out.push(*ch);
    }
    out.push_str(ime);
    out.push('|');
    for ch in &chars[c..] {
        out.push(*ch);
    }
    if max_chars > 8 && out.chars().count() > max_chars {
        let all: Vec<char> = out.chars().collect();
        let caret_pos = c + ime.chars().count();
        let start = caret_pos.saturating_sub(max_chars.saturating_sub(4)).min(all.len().saturating_sub(max_chars));
        let end = (start + max_chars).min(all.len());
        let mut sliced = String::with_capacity(max_chars + 3);
        if start > 0 {
            sliced.push('…');
        }
        for ch in &all[start..end] {
            sliced.push(*ch);
        }
        return sliced;
    }
    out
}

pub struct CachedUiLayer {
    hash: u64,
    ox: i32,
    oy: i32,
    pixmap: Pixmap,
    hits: Vec<WorldMapHitRegion>,
    max_scroll: f32,
    aux_max_scroll: f32,
    slider_track: Option<(f32, f32)>,
    ime_anchor: (f32, f32),
}

impl CachedUiLayer {
    fn approx_bytes(&self) -> usize {
        self.pixmap.data().len()
    }
}

fn reuse_layer_pixmap(slot: &mut Option<CachedUiLayer>, w: u32, h: u32) -> Option<Pixmap> {
    if let Some(mut old) = slot.take()
        && old.pixmap.width() == w
        && old.pixmap.height() == h
    {
        old.pixmap.fill(Color::TRANSPARENT);
        return Some(old.pixmap);
    }
    Pixmap::new(w, h)
}

fn reuse_pixmap(slot: &mut Option<Pixmap>, w: u32, h: u32) -> Option<Pixmap> {
    if let Some(mut old) = slot.take()
        && old.width() == w
        && old.height() == h
    {
        old.fill(Color::TRANSPARENT);
        return Some(old);
    }
    Pixmap::new(w, h)
}

pub struct TileCanvasCache {
    pub map_id: i32,
    pub zoom_bits: u64,
    pub zoom: f64,
    pub dpi_q: u16,
    pub center_wx: f64,
    pub center_wy: f64,
    pub show_ug: bool,
    pub ug_floor_key: Option<(i32, i32, i32)>,
    pub bank_rev: u64,
    pub tile_gen: u64,
    pub has_missing_tiles: bool,
    pub hq: bool,
    pub pad_px: u32,
    pub view_w: u32,
    pub view_h: u32,
    pub pixmap: Pixmap,
}

impl TileCanvasCache {
    fn approx_bytes(&self) -> usize {
        self.pixmap.data().len()
    }
}

pub struct WorldMapAssetsCache {
    pub(crate) cached_map_meta: Option<Arc<CachedMapMeta>>,
    pub main_pixmap: Option<Pixmap>,
    pub tile_canvas: Option<TileCanvasCache>,
    pub baked_pins: HashMap<BakedPinKey, BakedSprite>,
    pub baked_route_badges: HashMap<(String, bool, bool, u16, u32), Arc<Pixmap>>,
    pub baked_dense_dots: Option<(u16, Arc<Pixmap>, Arc<Pixmap>)>,
    pub baked_map_id: i32,
    pub baked_dpi_q: u16,
    pub baked_ui_count: usize,
    pub sidebar_layer: Option<CachedUiLayer>,
    pub active_rail_layer: Option<CachedUiLayer>,
    pub top_pills_layer: Option<CachedUiLayer>,
    pub right_drawer_layer: Option<CachedUiLayer>,
    pub drawer_sub_pixmap: Option<Pixmap>,
    pub floating_ctrl_strips: Option<(u64, Vec<CachedUiLayer>)>,
    pub zoom_badge_layer: Option<CachedUiLayer>,
    pub telemetry_layer: Option<CachedUiLayer>,
    pub telemetry_last_drawn: Option<Instant>,
    pub guide_img_cache: Option<(String, usize, Arc<Pixmap>)>,
    pub static_scene_pixmap: Option<Pixmap>,
    pub static_scene_key: Option<u64>,
    pub static_scene_layer1_key: Option<u64>,
    pub last_layer1_cam: Option<(i32, u64, u64, u64)>,
    pub static_scene_clear_rect: Option<(u32, u32, u32, u32)>,
    pub static_scene_vis_count: usize,
    pub static_scene_max_scrolls: (f32, f32, f32, f32),
    pub static_scene_slider: Option<(f32, f32)>,
    pub static_scene_ime: (f32, f32),
    pub prev_player_dirty_rect: Option<(u32, u32, u32, u32)>,
    pub last_player_pose_drawn: Option<(i32, i32, i32, i32, i32)>,
    pub ui_cache_hits: u64,
    pub tile_canvas_hits: u64,
}

impl Default for WorldMapAssetsCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldMapAssetsCache {
    pub fn new() -> Self {
        Self {
            cached_map_meta: None,
            main_pixmap: None,
            tile_canvas: None,
            baked_pins: HashMap::new(),
            baked_route_badges: HashMap::new(),
            baked_dense_dots: None,
            baked_map_id: 0,
            baked_dpi_q: 0,
            baked_ui_count: 0,
            sidebar_layer: None,
            active_rail_layer: None,
            top_pills_layer: None,
            right_drawer_layer: None,
            drawer_sub_pixmap: None,
            floating_ctrl_strips: None,
            zoom_badge_layer: None,
            telemetry_layer: None,
            telemetry_last_drawn: None,
            guide_img_cache: None,
            static_scene_pixmap: None,
            static_scene_key: None,
            static_scene_layer1_key: None,
            last_layer1_cam: None,
            static_scene_clear_rect: None,
            static_scene_vis_count: 0,
            static_scene_max_scrolls: (0.0, 0.0, 0.0, 0.0),
            static_scene_slider: None,
            static_scene_ime: (0.0, 0.0),
            prev_player_dirty_rect: None,
            last_player_pose_drawn: None,
            ui_cache_hits: 0,
            tile_canvas_hits: 0,
        }
    }

    pub fn clear(&mut self) {
        self.cached_map_meta = None;
        self.main_pixmap = None;
        self.tile_canvas = None;
        self.baked_pins.clear();
        self.baked_route_badges.clear();
        self.baked_dense_dots = None;
        self.baked_map_id = 0;
        self.baked_dpi_q = 0;
        self.baked_ui_count = 0;
        self.sidebar_layer = None;
        self.active_rail_layer = None;
        self.top_pills_layer = None;
        self.right_drawer_layer = None;
        self.drawer_sub_pixmap = None;
        self.floating_ctrl_strips = None;
        self.zoom_badge_layer = None;
        self.telemetry_layer = None;
        self.telemetry_last_drawn = None;
        self.guide_img_cache = None;
        self.static_scene_pixmap = None;
        self.static_scene_key = None;
        self.static_scene_layer1_key = None;
        self.last_layer1_cam = None;
        self.static_scene_clear_rect = None;
        self.static_scene_vis_count = 0;
        self.prev_player_dirty_rect = None;
        self.last_player_pose_drawn = None;
        self.ui_cache_hits = 0;
        self.tile_canvas_hits = 0;
    }

    pub fn approx_bytes(&self) -> usize {
        let mp = self.main_pixmap.as_ref().map_or(0, |p| p.data().len());
        let tc = self.tile_canvas.as_ref().map_or(0, TileCanvasCache::approx_bytes);
        let bp: usize = self.baked_pins.values().map(|p| p.pixmap.data().len()).sum();
        let rb: usize = self.baked_route_badges.values().map(|p| p.data().len()).sum();
        let sb = self.sidebar_layer.as_ref().map_or(0, CachedUiLayer::approx_bytes);
        let ar = self.active_rail_layer.as_ref().map_or(0, CachedUiLayer::approx_bytes);
        let tp = self.top_pills_layer.as_ref().map_or(0, CachedUiLayer::approx_bytes);
        let rd = self.right_drawer_layer.as_ref().map_or(0, CachedUiLayer::approx_bytes);
        let ds = self.drawer_sub_pixmap.as_ref().map_or(0, |p| p.data().len());
        let fc: usize = self
            .floating_ctrl_strips
            .as_ref()
            .map_or(0, |(_, strips)| strips.iter().map(CachedUiLayer::approx_bytes).sum());
        let zb = self.zoom_badge_layer.as_ref().map_or(0, CachedUiLayer::approx_bytes);
        let tl = self
            .telemetry_layer
            .as_ref()
            .map_or(0, CachedUiLayer::approx_bytes);
        let gi = self
            .guide_img_cache
            .as_ref()
            .map_or(0, |(_, _, p)| p.data().len());
        let ss = self.static_scene_pixmap.as_ref().map_or(0, |p| p.data().len());
        mp + tc + bp + rb + sb + ar + tp + rd + ds + fc + zb + tl + gi + ss
    }

    fn sync_baked_scope(&mut self, map_id: i32, dpi_q: u16, ui_count: usize) {
        if self.baked_map_id != map_id || self.baked_dpi_q != dpi_q || self.baked_ui_count != ui_count {
            self.baked_pins.clear();
            self.baked_map_id = map_id;
            self.baked_dpi_q = dpi_q;
            self.baked_ui_count = ui_count;
        }
    }

    fn ensure_map_meta(&mut self, map_id: i32, db: &Arc<MultimapDb>) -> Arc<CachedMapMeta> {
        if let Some(ref c) = self.cached_map_meta
            && c.map_id == map_id
            && Arc::ptr_eq(&c.db, db)
        {
            return Arc::clone(c);
        }
        let built = Arc::new(CachedMapMeta {
            map_id,
            db: Arc::clone(db),
            floor_meta: build_floor_vertical_meta(db, map_id),
            floor_overlays: db.floor_overlays_for_map(map_id),
        });
        self.cached_map_meta = Some(Arc::clone(&built));
        built
    }
}

fn is_sidebar_hover(t: &WorldMapHitTarget) -> bool {
    matches!(
        t,
        WorldMapHitTarget::ToggleSidebar
            | WorldMapHitTarget::ToggleRegionPicker
            | WorldMapHitTarget::SelectMap(_)
            | WorldMapHitTarget::SelectArea(_)
            | WorldMapHitTarget::JumpToGroup(_)
            | WorldMapHitTarget::FocusSearch
            | WorldMapHitTarget::ClearSearch
            | WorldMapHitTarget::ToggleSelectedOnly
            | WorldMapHitTarget::ClearFilters
            | WorldMapHitTarget::ToggleShowMarked
            | WorldMapHitTarget::SyncFiltersFromWeb
            | WorldMapHitTarget::SavePreset
            | WorldMapHitTarget::ApplyPreset(_)
            | WorldMapHitTarget::DeletePreset(_)
            | WorldMapHitTarget::DownloadCatalog
            | WorldMapHitTarget::ToggleGroup(_)
            | WorldMapHitTarget::ToggleLabel(_)
            | WorldMapHitTarget::ToggleFocusLabel(_)
            | WorldMapHitTarget::ClearFocusKeys
            | WorldMapHitTarget::FocusMatchingPin(_)
            | WorldMapHitTarget::CheckAppUpdate
    )
}

fn is_top_pill_hover(t: &WorldMapHitTarget) -> bool {
    matches!(
        t,
        WorldMapHitTarget::ToggleEngineActive
            | WorldMapHitTarget::ToggleLangMenu
            | WorldMapHitTarget::SelectLanguage(_)
            | WorldMapHitTarget::ToggleRoutesDrawer
            | WorldMapHitTarget::ToggleSyncDrawer
            | WorldMapHitTarget::ToggleSettingsDrawer
            | WorldMapHitTarget::CloseWindow
    )
}

fn is_floating_ctrl_hover(t: &WorldMapHitTarget) -> bool {
    matches!(
        t,
        WorldMapHitTarget::SetFloor(_)
            | WorldMapHitTarget::ToggleUnderground
            | WorldMapHitTarget::ToggleFollow
            | WorldMapHitTarget::CenterPlayer
            | WorldMapHitTarget::FocusLockedTarget
            | WorldMapHitTarget::UnlockTarget
            | WorldMapHitTarget::ToggleManualPick
            | WorldMapHitTarget::ToggleWaypoints
            | WorldMapHitTarget::ToggleManualLockFloor
            | WorldMapHitTarget::UnlockManualFloor
            | WorldMapHitTarget::ClearFocusKeys
            | WorldMapHitTarget::ZoomIn
            | WorldMapHitTarget::ZoomOut
            | WorldMapHitTarget::RoutePrev
            | WorldMapHitTarget::RouteNext
            | WorldMapHitTarget::RouteClear
            | WorldMapHitTarget::ToggleRouteSectionsDrawer
            | WorldMapHitTarget::FocusActiveRouteSection
            | WorldMapHitTarget::ExportActiveRoute { .. }
            | WorldMapHitTarget::ToggleRouteResetMenu
            | WorldMapHitTarget::ResetActiveRoute
    )
}

fn is_drawer_hover(t: &WorldMapHitTarget) -> bool {
    matches!(
        t,
        WorldMapHitTarget::DrawerClose
            | WorldMapHitTarget::DrawerToggleMark(_)
            | WorldMapHitTarget::DrawerToggleLock(_)
            | WorldMapHitTarget::DrawerNextTip(_)
            | WorldMapHitTarget::DrawerOpenVideo(_)
            | WorldMapHitTarget::PowerActive
            | WorldMapHitTarget::PowerStandby
            | WorldMapHitTarget::PowerQuit
            | WorldMapHitTarget::OpenWebMap
            | WorldMapHitTarget::SwitchGame
            | WorldMapHitTarget::SettingsTab(_)
            | WorldMapHitTarget::ToggleNoBrowserFallback
            | WorldMapHitTarget::ToggleAutoSync
            | WorldMapHitTarget::ToggleMinimap360
            | WorldMapHitTarget::ToggleMiniHud
            | WorldMapHitTarget::CycleHudPos
            | WorldMapHitTarget::EditHudLayout
            | WorldMapHitTarget::ToggleGuideCard
            | WorldMapHitTarget::CycleGuideZoom
            | WorldMapHitTarget::CycleGuideSource
            | WorldMapHitTarget::CycleMmapMode
            | WorldMapHitTarget::ToggleCaptureVisible
            | WorldMapHitTarget::ToggleCombatAutoFade
            | WorldMapHitTarget::ToggleVideoFollow
            | WorldMapHitTarget::ToggleLiveRadar
            | WorldMapHitTarget::RadarZoomStep(_)
            | WorldMapHitTarget::RadarOpacityStep(_)
            | WorldMapHitTarget::LaunchBorderless
            | WorldMapHitTarget::CheckAppUpdate
            | WorldMapHitTarget::SyncMapData
            | WorldMapHitTarget::ToggleAutostart
            | WorldMapHitTarget::ToggleLanCompanion
            | WorldMapHitTarget::ResetLayout
            | WorldMapHitTarget::ToggleAudioMaster
            | WorldMapHitTarget::VolumeSlider
            | WorldMapHitTarget::TestSound
            | WorldMapHitTarget::ToggleCue(_)
            | WorldMapHitTarget::RecordHotkey(_)
            | WorldMapHitTarget::ResetHotkeys
            | WorldMapHitTarget::OpenRoutesCommunity
            | WorldMapHitTarget::RoutesTab(_)
            | WorldMapHitTarget::FocusAllRouteSections
            | WorldMapHitTarget::ExportActiveRoute { .. }
            | WorldMapHitTarget::SaveActiveRoute
            | WorldMapHitTarget::ResetRouteSection(_)
            | WorldMapHitTarget::SelectRouteSection(_)
            | WorldMapHitTarget::ToggleRouteSectionEnabled(_)
            | WorldMapHitTarget::RouteSectionsEnableAll
            | WorldMapHitTarget::RouteSectionsOnlyActive
            | WorldMapHitTarget::ToggleRouteSectionsHideDone
            | WorldMapHitTarget::FocusRouteSectionSearch
            | WorldMapHitTarget::ClearRouteSectionSearch
            | WorldMapHitTarget::ImportRouteFiles
            | WorldMapHitTarget::FocusRouteShareUrl
            | WorldMapHitTarget::ClearRouteShareUrl
            | WorldMapHitTarget::ImportRouteShareUrl
            | WorldMapHitTarget::FocusRouteSearch
            | WorldMapHitTarget::ClearRouteSearch
            | WorldMapHitTarget::SubmitRouteSearch
            | WorldMapHitTarget::RefreshRoutes
            | WorldMapHitTarget::OpenRoutesFolder
            | WorldMapHitTarget::ToggleRouteAutoPass
            | WorldMapHitTarget::ToggleRouteAutoDetour
            | WorldMapHitTarget::ResetActiveRoute
            | WorldMapHitTarget::RoutePrev
            | WorldMapHitTarget::RouteNext
            | WorldMapHitTarget::RouteClear
            | WorldMapHitTarget::LoadSavedRoute(_)
            | WorldMapHitTarget::ResetSavedRoute(_)
            | WorldMapHitTarget::DeleteSavedRoute(_)
            | WorldMapHitTarget::BuildTspFromVisiblePins
            | WorldMapHitTarget::SetCommCategory(_)
            | WorldMapHitTarget::ToggleCommCurrentMapOnly
            | WorldMapHitTarget::ToggleCommSkipMarked
            | WorldMapHitTarget::CommLoadMore
            | WorldMapHitTarget::CommPreviewPack(_)
            | WorldMapHitTarget::CommDownloadPack(_)
            | WorldMapHitTarget::CommPreviewBack
            | WorldMapHitTarget::CommPreviewPreset(_)
            | WorldMapHitTarget::CommPreviewTogglePath(_)
            | WorldMapHitTarget::CommPreviewDownloadSelected
            | WorldMapHitTarget::ClearPendingSync
            | WorldMapHitTarget::FocusDiagNote
            | WorldMapHitTarget::DiagCapture
            | WorldMapHitTarget::DiagSaveZip
            | WorldMapHitTarget::DiagOpenFolder
    )
}

fn hash_sidebar(
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_h: f32,
    dpi_q: u16,
    icon_gen: u64,
    bank_icon_rev: u64,
) -> u64 {
    let mut h = DefaultHasher::new();
    snap.lang.hash(&mut h);
    snap.version.hash(&mut h);
    snap.app_update_available.hash(&mut h);
    snap.viewed_map_id.hash(&mut h);
    snap.viewed_area_id.hash(&mut h);
    snap.current_region_label.hash(&mut h);
    snap.current_map_name.hash(&mut h);
    snap.region_collected.hash(&mut h);
    snap.region_total.hash(&mut h);
    snap.pin_source_mode.hash(&mut h);
    snap.active_web_provider.hash(&mut h);
    snap.web_filter_overridden.hash(&mut h);
    snap.catalog_loading.hash(&mut h);
    snap.catalog_available.hash(&mut h);
    snap.pin_index_bytes.hash(&mut h);
    snap.presets.hash(&mut h);
    snap.show_marked.hash(&mut h);
    snap.focused_label_ids.hash(&mut h);
    if ui.sidebar_collapsed {
        snap.groups
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|it| it.selected)
            .count()
            .hash(&mut h);
    } else {
        snap.groups.hash(&mut h);
        let eff = ui.effective_search_text();
        let trimmed = eff.trim();
        if trimmed.starts_with('#') || trimmed.chars().count() >= 2 {
            build_matching_pin_hits(snap, ui).hash(&mut h);
        }
    }
    ui.sidebar_collapsed.hash(&mut h);
    ui.region_picker_open.hash(&mut h);
    ui.selected_only.hash(&mut h);
    (ui.focused_input == Some(InputField::SearchPins)).hash(&mut h);
    ui.search_query.hash(&mut h);
    ui.input_caret.hash(&mut h);
    ui.input_select_all.hash(&mut h);
    ui.ime_composition.hash(&mut h);
    ui.collapsed_groups.hash(&mut h);
    (ui.sidebar_scroll_y.round() as i32).hash(&mut h);
    (ui.group_rail_scroll_y.round() as i32).hash(&mut h);
    if let Some(ref ht) = ui.hovered_target
        && is_sidebar_hover(ht)
    {
        ht.hash(&mut h);
    }
    (logical_h.round() as i32).hash(&mut h);
    dpi_q.hash(&mut h);
    icon_gen.hash(&mut h);
    bank_icon_rev.hash(&mut h);
    h.finish()
}

fn hash_top_pills(snap: &WorldMapSnapshot, ui: &WorldMapUiState, logical_w: f32, dpi_q: u16) -> u64 {
    let mut h = DefaultHasher::new();
    snap.lang.hash(&mut h);
    snap.engine_active.hash(&mut h);
    snap.pin_source_mode.hash(&mut h);
    snap.active_web_provider.hash(&mut h);
    snap.web_filter_overridden.hash(&mut h);
    snap.sync_pending_ops.hash(&mut h);
    snap.sync_mismatch.hash(&mut h);
    snap.active_route_title.is_some().hash(&mut h);
    snap.comm_download_title.is_some().hash(&mut h);
    ui.lang_menu_open.hash(&mut h);
    matches!(ui.right_drawer, RightDrawerMode::Routes(_)).hash(&mut h);
    matches!(ui.right_drawer, RightDrawerMode::Settings(_)).hash(&mut h);
    matches!(
        ui.right_drawer,
        RightDrawerMode::Settings(SettingsTab::RoutesDiag)
    )
    .hash(&mut h);
    if let Some(ref ht) = ui.hovered_target
        && is_top_pill_hover(ht)
    {
        ht.hash(&mut h);
    }
    (logical_w.round() as i32).hash(&mut h);
    dpi_q.hash(&mut h);
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn hash_floating_controls(
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    effective_floors: &[(i32, String)],
    map_left: f32,
    map_right: f32,
    logical_w: f32,
    logical_h: f32,
    dpi_q: u16,
) -> u64 {
    let mut h = DefaultHasher::new();
    snap.lang.hash(&mut h);
    snap.viewed_map_id.hash(&mut h);
    snap.player_map_id.hash(&mut h);
    snap.player_map_name.hash(&mut h);
    snap.player_pos.is_some().hash(&mut h);
    snap.player_is_underground.hash(&mut h);
    ui.live_pose_override.as_ref().is_some_and(|p| p.pos.is_some()).hash(&mut h);
    snap.manual_floor_locked.hash(&mut h);
    snap.manual_floor_label.hash(&mut h);
    snap.focused_label_ids.hash(&mut h);
    snap.target.as_ref().map(|t| (&t.id, t.is_locked)).hash(&mut h);
    snap.target_display_name.hash(&mut h);
    if let Some(ref st) = snap.streamer {
        true.hash(&mut h);
        st.map_id.hash(&mut h);
        st.world_x.round().to_bits().hash(&mut h);
        st.world_y.round().to_bits().hash(&mut h);
        st.heading_deg.map(|d| d.round() as i32).hash(&mut h);
        st.paused.hash(&mut h);
        st.cooldown_s.hash(&mut h);
        st.distance_m.map(|d| d.round() as i32).hash(&mut h);
        st.is_underground.hash(&mut h);
        st.nearest_tp_label.hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    snap.show_waypoints.hash(&mut h);
    snap.active_route_title.hash(&mut h);
    snap.route_section_idx.hash(&mut h);
    snap.route_section_count.hash(&mut h);
    snap.route_section_color.hash(&mut h);
    snap.route_section_done.hash(&mut h);
    snap.route_section_total.hash(&mut h);
    effective_floors.hash(&mut h);
    snap.pins.is_empty().hash(&mut h);
    ui.empty_guide_dismissed.hash(&mut h);
    ui.follow_player.hash(&mut h);
    ui.floor_view_mode.hash(&mut h);
    ui.view_underground.hash(&mut h);
    ui.selected_floor_id.hash(&mut h);
    ui.manual_pick_mode.hash(&mut h);
    ui.manual_lock_floor.hash(&mut h);
    ui.clear_route_confirm_armed.hash(&mut h);
    ui.route_reset_menu_open.hash(&mut h);
    (!matches!(ui.right_drawer, RightDrawerMode::None)).hash(&mut h);
    matches!(ui.right_drawer, RightDrawerMode::RouteSections).hash(&mut h);
    if let Some(ref ht) = ui.hovered_target
        && is_floating_ctrl_hover(ht)
    {
        ht.hash(&mut h);
    }
    (map_left.round() as i32).hash(&mut h);
    (map_right.round() as i32).hash(&mut h);
    (logical_w.round() as i32).hash(&mut h);
    (logical_h.round() as i32).hash(&mut h);
    dpi_q.hash(&mut h);
    h.finish()
}

fn blit_tile_canvas_window(src: &Pixmap, dst: &mut Pixmap, src_x: usize, src_y: usize) {
    let dst_w = dst.width() as usize;
    let dst_h = dst.height() as usize;
    let src_w = src.width() as usize;
    let src_h = src.height() as usize;
    if src_x.saturating_add(dst_w) > src_w || src_y.saturating_add(dst_h) > src_h {
        return;
    }
    let src_stride = src_w * 4;
    let dst_stride = dst_w * 4;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for row in 0..dst_h {
        let s0 = (src_y + row) * src_stride + src_x * 4;
        let d0 = row * dst_stride;
        dst_data[d0..d0 + dst_stride].copy_from_slice(&src_data[s0..s0 + dst_stride]);
    }
}

/// Fast premultiplied-RGBA8 SourceOver blit: skips transparent `a == 0` pixels and copies opaque
/// `a == 255` pixels directly, eliminating per-call `tiny_skia::draw_pixmap` overhead.
fn blit_premul_over(dst: &mut Pixmap, src: &Pixmap, dst_x: i32, dst_y: i32, opacity_u8: u8) {
    if opacity_u8 == 0 {
        return;
    }
    let dw = dst.width() as i32;
    let dh = dst.height() as i32;
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = (dst_x + sw).min(dw);
    let y1 = (dst_y + sh).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let copy_w = (x1 - x0) as usize;
    let src_x0 = (x0 - dst_x) as usize;
    let src_y0 = (y0 - dst_y) as usize;
    let dst_x0 = x0 as usize;
    let dst_y0 = y0 as usize;
    let dst_stride = dst.width() as usize * 4;
    let src_stride = src.width() as usize * 4;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    let rows = (y1 - y0) as usize;

    if opacity_u8 == 255 {
        for r in 0..rows {
            let s_off = (src_y0 + r) * src_stride + src_x0 * 4;
            let d_off = (dst_y0 + r) * dst_stride + dst_x0 * 4;
            let s_row = &src_data[s_off..s_off + copy_w * 4];
            let d_row = &mut dst_data[d_off..d_off + copy_w * 4];
            for (sp, dp) in s_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = sp[3];
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    *dp = *sp;
                } else {
                    let inv = 255u32 - u32::from(a);
                    dp[0] = (u32::from(sp[0]) + ((u32::from(dp[0]) * inv + 128) >> 8)).min(255) as u8;
                    dp[1] = (u32::from(sp[1]) + ((u32::from(dp[1]) * inv + 128) >> 8)).min(255) as u8;
                    dp[2] = (u32::from(sp[2]) + ((u32::from(dp[2]) * inv + 128) >> 8)).min(255) as u8;
                    dp[3] = (u32::from(sp[3]) + ((u32::from(dp[3]) * inv + 128) >> 8)).min(255) as u8;
                }
            }
        }
    } else {
        let op = u32::from(opacity_u8);
        for r in 0..rows {
            let s_off = (src_y0 + r) * src_stride + src_x0 * 4;
            let d_off = (dst_y0 + r) * dst_stride + dst_x0 * 4;
            let s_row = &src_data[s_off..s_off + copy_w * 4];
            let d_row = &mut dst_data[d_off..d_off + copy_w * 4];
            for (sp, dp) in s_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let raw_a = sp[3];
                if raw_a == 0 {
                    continue;
                }
                let sa = (u32::from(raw_a) * op + 128) >> 8;
                if sa == 0 {
                    continue;
                }
                let inv = 255u32 - sa;
                let sr = (u32::from(sp[0]) * op + 128) >> 8;
                let sg = (u32::from(sp[1]) * op + 128) >> 8;
                let sb = (u32::from(sp[2]) * op + 128) >> 8;
                dp[0] = (sr + ((u32::from(dp[0]) * inv + 128) >> 8)).min(255) as u8;
                dp[1] = (sg + ((u32::from(dp[1]) * inv + 128) >> 8)).min(255) as u8;
                dp[2] = (sb + ((u32::from(dp[2]) * inv + 128) >> 8)).min(255) as u8;
                dp[3] = (sa + ((u32::from(dp[3]) * inv + 128) >> 8)).min(255) as u8;
            }
        }
    }
}

/// Ultra-fast axis-aligned opaque scaled blit using a precomputed X-LUT for brief smooth-zoom
/// animation frames before `TIMER_ID_HQ_SETTLE` restores full Bilinear tiles.
fn blit_scaled_opaque(
    src: &Pixmap,
    dst: &mut Pixmap,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    bg_rgba: [u8; 4],
) {
    let dw = dst.width() as usize;
    let dh = dst.height() as usize;
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 || scale <= 1e-4 {
        return;
    }
    let inv_scale = 1.0 / scale;
    let mut x_lut: Vec<usize> = Vec::with_capacity(dw);
    let mut x_start = dw;
    let mut x_end = 0usize;
    for dx in 0..dw {
        let sx = ((dx as f32 - offset_x) * inv_scale).floor() as i32;
        if sx >= 0 && (sx as usize) < sw {
            if x_start == dw {
                x_start = dx;
            }
            x_end = dx + 1;
            x_lut.push(sx as usize);
        } else {
            x_lut.push(usize::MAX);
        }
    }
    let src_px = src.pixels();
    let dst_px = dst.pixels_mut();
    let bg = tiny_skia::PremultipliedColorU8::from_rgba(
        bg_rgba[0], bg_rgba[1], bg_rgba[2], bg_rgba[3],
    )
    .unwrap_or(tiny_skia::PremultipliedColorU8::TRANSPARENT);
    let valid_lut = if x_start < x_end {
        &x_lut[x_start..x_end]
    } else {
        &[]
    };
    for dy in 0..dh {
        let dst_row = &mut dst_px[dy * dw..(dy + 1) * dw];
        let sy = ((dy as f32 - offset_y) * inv_scale).floor() as i32;
        if sy < 0 || (sy as usize) >= sh || valid_lut.is_empty() {
            dst_row.fill(bg);
            continue;
        }
        if x_start > 0 {
            dst_row[..x_start].fill(bg);
        }
        let src_row = &src_px[(sy as usize) * sw..(sy as usize + 1) * sw];
        let mid = &mut dst_row[x_start..x_end];
        for (dp, &sx) in mid.iter_mut().zip(valid_lut.iter()) {
            *dp = src_row[sx];
        }
        if x_end < dw {
            dst_row[x_end..].fill(bg);
        }
    }
}

fn short_floor_elevator_label(raw: &str, idx: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return format!("B{}", idx + 1);
    }
    if trimmed.chars().count() <= 5 {
        return trimmed.to_owned();
    }
    for tok in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        let up = tok.to_ascii_uppercase();
        if (up.starts_with('B') || up.ends_with('F')) && up.len() <= 4 {
            return up;
        }
    }
    format!("B{}", idx + 1)
}

fn hash_right_drawer(
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
    logical_h: f32,
    dpi_q: u16,
    icon_gen: u64,
    bank_icon_rev: u64,
) -> u64 {
    let mut h = DefaultHasher::new();
    snap.snapshot_rev.hash(&mut h);
    snap.lang.hash(&mut h);
    (logical_w.round() as i32).hash(&mut h);
    (logical_h.round() as i32).hash(&mut h);
    dpi_q.hash(&mut h);
    icon_gen.hash(&mut h);
    bank_icon_rev.hash(&mut h);
    (ui.drawer_scroll_y.round() as i32).hash(&mut h);
    if let Some(ref ht) = ui.hovered_target
        && is_drawer_hover(ht)
    {
        ht.hash(&mut h);
    }
    match &ui.right_drawer {
        RightDrawerMode::None => 0u8.hash(&mut h),
        RightDrawerMode::PinDetail(pid) => {
            1u8.hash(&mut h);
            pid.hash(&mut h);
            snap.viewed_map_id.hash(&mut h);
            snap.player_map_id.hash(&mut h);
            if let Some(ref det) = snap.selected_pin_detail {
                let p_opt = ui
                    .live_pose_override
                    .as_ref()
                    .filter(|p| p.map_id == snap.viewed_map_id)
                    .and_then(|p| p.pos)
                    .or_else(|| (snap.player_map_id == snap.viewed_map_id).then_some(snap.player_pos).flatten());
                if let Some((px, py)) = p_opt {
                    (((det.lng - px).hypot(det.lat - py) / 5.0).round() as i64).hash(&mut h);
                }
                det.guide_image_bytes.as_ref().map(|b| b.len()).hash(&mut h);
            }
        }
        RightDrawerMode::RouteSections => {
            4u8.hash(&mut h);
            ui.route_sec_search_query.hash(&mut h);
            ui.route_sec_hide_done.hash(&mut h);
            ui.input_caret.hash(&mut h);
            (ui.focused_input == Some(InputField::RouteSectionSearch)).hash(&mut h);
            if ui.focused_input == Some(InputField::RouteSectionSearch) {
                ui.ime_composition.hash(&mut h);
            }
        }
        RightDrawerMode::Routes(tab) => {
            3u8.hash(&mut h);
            (*tab as u8).hash(&mut h);
            snap.comm_skip_marked.hash(&mut h);
            ui.route_search_query.hash(&mut h);
            ui.route_share_url_query.hash(&mut h);
            ui.input_caret.hash(&mut h);
            ui.delete_route_confirm.hash(&mut h);
            ui.clear_route_confirm_armed.hash(&mut h);
            ui.comm_category.hash(&mut h);
            ui.comm_current_map_only.hash(&mut h);
            ui.comm_preview_pack_key.hash(&mut h);
            ui.comm_preview_overrides.hash(&mut h);
            (ui.focused_input == Some(InputField::RouteSearch)).hash(&mut h);
            (ui.focused_input == Some(InputField::RouteShareUrl)).hash(&mut h);
            if matches!(
                ui.focused_input,
                Some(InputField::RouteSearch | InputField::RouteShareUrl)
            ) {
                ui.ime_composition.hash(&mut h);
            }
        }
        RightDrawerMode::Settings(tab) => {
            2u8.hash(&mut h);
            (*tab as u8).hash(&mut h);
            snap.engine_active.hash(&mut h);
            ui.quit_confirm_armed.hash(&mut h);
            match tab {
                SettingsTab::Control => {
                    snap.guide_zoom_mode.hash(&mut h);
                    snap.guide_source.hash(&mut h);
                    snap.mmap_overlay_mode.hash(&mut h);
                    snap.combat_auto_fade.hash(&mut h);
                    snap.video_follow_enabled.hash(&mut h);
                    ((snap.radar_zoom * 100.0).round() as i32).hash(&mut h);
                    snap.radar_opacity.hash(&mut h);
                    snap.uipi_mismatch.hash(&mut h);
                    snap.autostart_enabled.hash(&mut h);
                    snap.autostart_supported.hash(&mut h);
                    snap.app_update_available.hash(&mut h);
                    snap.app_update_label.hash(&mut h);
                    snap.lan_running.hash(&mut h);
                    snap.lan_clients.hash(&mut h);
                    snap.audio_volume.hash(&mut h);
                }
                SettingsTab::Hotkeys => {
                    ui.recording_hotkey.hash(&mut h);
                    ui.reset_hk_confirm_armed.hash(&mut h);
                }
                SettingsTab::RoutesDiag => {
                    ui.clear_route_confirm_armed.hash(&mut h);
                    ui.clear_pending_confirm_armed.hash(&mut h);
                    (ui.focused_input == Some(InputField::DiagNote)).hash(&mut h);
                    ui.diag_note.hash(&mut h);
                    ui.input_caret.hash(&mut h);
                    ui.ime_composition.hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn draw_or_bake_marker(
    pm: &mut Pixmap,
    sx: f32,
    sy: f32,
    u: f32,
    opacity: f32,
    key: BakedPinKey,
    icon_pm: Option<&Pixmap>,
    ui_sprites: &HashMap<MarkerUiKind, Arc<Pixmap>>,
    wm_cache: &mut WorldMapAssetsCache,
    _dpi: f32,
) {
    // Size baked sprite box from actual marker scale `u` (`z_level` reaches -19.5*u, underground
    // badge reaches +18.5*u) so full 1:1 Web Map pins never clip at 100%–200% DPI.
    let half_need = (22.0 * u).ceil().max(18.0);
    let sz_px = (half_need * 2.0) as u32;
    let half_px = half_need;
    let floor_rel_opt = match key.5 {
        1 => Some(crate::map_viewport::FloorVerticalRel::Above),
        2 => Some(crate::map_viewport::FloorVerticalRel::Below),
        3 => Some(crate::map_viewport::FloorVerticalRel::Different),
        _ => None,
    };
    let baked_opt = if let Some(cached) = wm_cache.baked_pins.get(&key) {
        Some(cached.clone())
    } else if let Some(mut sprite) = Pixmap::new(sz_px, sz_px) {
        let bake_op = match key.8 {
            0 => 1.0,
            1 => 0.92,
            2 => 0.46,
            3 => 0.42,
            _ => 1.0,
        };
        draw_hoyolab_marker(
            &mut sprite,
            half_px,
            half_px,
            u,
            icon_pm,
            ui_sprites,
            false,
            false,
            key.3 as i32,
            key.4 as i32,
            floor_rel_opt,
            bake_op,
            None,
        );
        let cropped = tight_crop_sprite(sprite, half_px).unwrap_or_else(|| {
            let empty = Pixmap::new(1, 1).expect("1x1 fallback");
            BakedSprite {
                pixmap: Arc::new(empty),
                ox: 0.0,
                oy: 0.0,
            }
        });
        if wm_cache.baked_pins.len() >= MAX_BAKED_PINS {
            wm_cache.baked_pins.clear();
        }
        wm_cache.baked_pins.insert(key, cropped.clone());
        Some(cropped)
    } else {
        None
    };
    if let Some(sp) = baked_opt {
        let op_u8 = if key.8 <= 3 {
            255
        } else {
            (opacity.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        let ix = (sx - sp.ox).round() as i32;
        let iy = (sy - sp.oy).round() as i32;
        blit_premul_over(pm, &sp.pixmap, ix, iy, op_u8);
    } else {
        draw_hoyolab_marker(
            pm,
            sx,
            sy,
            u,
            icon_pm,
            ui_sprites,
            false,
            false,
            key.3 as i32,
            key.4 as i32,
            floor_rel_opt,
            opacity,
            None,
        );
    }
}

pub(crate) struct MissingAssetCallbacks<'a> {
    pub on_missing_tile: &'a mut dyn FnMut(i32, i32, i32),
    pub on_missing_icon: &'a mut dyn FnMut(IconKey),
    pub on_missing_ui: &'a mut dyn FnMut(MarkerUiKind),
    pub on_missing_ug: &'a mut dyn FnMut(i32, i32, i32),
}

struct UiCtx<'a> {
    pm: &'a mut Pixmap,
    tr: &'a mut HudFonts,
    dpi: f32,
    lang: &'a str,
    hits: Vec<WorldMapHitRegion>,
    hovered: &'a Option<WorldMapHitTarget>,
    slider_track: Option<(f32, f32)>,
    ime_anchor: (f32, f32),
}

impl<'a> UiCtx<'a> {
    fn hit(&mut self, rect: LogicalRect, target: WorldMapHitTarget) {
        self.hits.push(WorldMapHitRegion { rect, target });
    }

    fn is_hovered(&self, target: &WorldMapHitTarget) -> bool {
        self.hovered.as_ref() == Some(target)
    }

    fn measure_label_w(&mut self, text: &str, size: f32) -> f32 {
        let d = self.dpi;
        let mut style = TextStyle::new(size * d, FontWeightRole::Semibold, PARCHMENT_INK)
            .with_line_height(size * 1.25 * d);
        if self.lang == "zh-hans"
            && let Some(fam) = self.tr.sc_sans_family()
        {
            style = style.with_family(fam);
        }
        self.tr
            .measure_text(text, style, None, Wrap::None, Ellipsize::None)
            .width
            / d
    }

    #[allow(clippy::too_many_arguments)]
    fn text_trunc(
        &mut self,
        text: &str,
        lx: f32,
        ly: f32,
        max_w: f32,
        size: f32,
        weight: FontWeightRole,
        color: [u8; 4],
        align: TextAlign,
    ) {
        if text.is_empty() || max_w <= 2.0 {
            return;
        }
        let d = self.dpi;
        let mut style = TextStyle::new(size * d, weight, color).with_line_height(size * 1.25 * d);
        if self.lang == "zh-hans"
            && let Some(fam) = self.tr.sc_sans_family()
        {
            style = style.with_family(fam);
        }
        let mut pm_mut = self.pm.as_mut();
        self.tr
            .draw_truncated_line(&mut pm_mut, text, lx * d, ly * d, max_w * d, align, style);
    }

    #[allow(clippy::too_many_arguments)]
    fn pill_button(
        &mut self,
        rect: LogicalRect,
        label: &str,
        primary: bool,
        accent_border: Option<[u8; 4]>,
        target: WorldMapHitTarget,
        font_sz: f32,
    ) {
        let d = self.dpi;
        let hov = self.is_hovered(&target);
        let (bg, border, fg) = if primary {
            (
                if hov { BRIGHT_GOLD } else { ANTIQUE_GOLD },
                BRIGHT_GOLD,
                DARK_INK,
            )
        } else {
            (
                if hov {
                    OBS_SURFACE_HOVER
                } else {
                    OBS_SURFACE_RAISED
                },
                accent_border.unwrap_or(if hov {
                    HAIRLINE_GOLD_STRONG
                } else {
                    HAIRLINE_GOLD
                }),
                PARCHMENT_INK,
            )
        };
        let mut pm_mut = self.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            rect.x * d,
            rect.y * d,
            rect.w * d,
            rect.h * d,
            rect.h * 0.5 * d,
            bg,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
            rect.h * 0.5 * d,
            1.0 * d,
            border,
        );
        let ty = rect.y + (rect.h - font_sz * 1.25) * 0.5;
        self.text_trunc(
            label,
            rect.x + 6.0,
            ty,
            (rect.w - 12.0).max(4.0),
            font_sz,
            FontWeightRole::Semibold,
            fg,
            TextAlign::Center,
        );
        self.hit(rect, target);
    }

    fn chip(
        &mut self,
        rect: LogicalRect,
        label: &str,
        active: bool,
        target: WorldMapHitTarget,
        font_sz: f32,
    ) {
        let d = self.dpi;
        let hov = self.is_hovered(&target);
        let bg = if active {
            TAB_ACTIVE_WASH
        } else if hov {
            OBS_SURFACE_HOVER
        } else {
            OBS_SURFACE_INSET
        };
        let border = if active {
            BRIGHT_GOLD
        } else if hov {
            HAIRLINE_GOLD_STRONG
        } else {
            HAIRLINE_GOLD
        };
        let fg = if active {
            BRIGHT_GOLD
        } else {
            PARCHMENT_SECONDARY
        };
        let mut pm_mut = self.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            rect.x * d,
            rect.y * d,
            rect.w * d,
            rect.h * d,
            6.0 * d,
            bg,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
            6.0 * d,
            1.0 * d,
            border,
        );
        let ty = rect.y + (rect.h - font_sz * 1.25) * 0.5;
        self.text_trunc(
            label,
            rect.x + 4.0,
            ty,
            (rect.w - 8.0).max(4.0),
            font_sz,
            FontWeightRole::Semibold,
            fg,
            TextAlign::Center,
        );
        self.hit(rect, target);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_world_map(
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
    logical_h: f32,
    dpi_scale: f32,
    assets: Option<&dyn RadarAssetSource>,
    bank: &Mutex<DecodedAssetBank>,
    wm_cache: &mut WorldMapAssetsCache,
    theme: &mut ThemeAssets,
    fonts: &mut HudFonts,
    mut missing: Option<MissingAssetCallbacks<'_>>,
) -> HudResult<WorldMapRenderOutput> {
    let t0 = Instant::now();
    let dpi = dpi_scale.clamp(0.75, 2.5);
    let dpi_q = (dpi * 100.0).round() as u16;
    let pw = (logical_w * dpi).round().clamp(320.0, 3840.0) as u32;
    let ph = (logical_h * dpi).round().clamp(240.0, 2160.0) as u32;
    let lang = if snap.lang.is_empty() {
        "en"
    } else {
        snap.lang.as_str()
    };
    fonts.ensure_sc_fonts_for_lang(lang);
    let icon_gen = assets.map_or(0, |a| a.icon_generation());
    let assets_tile_gen = assets.map_or(0, |a| a.tile_generation());

    // Reuse main_pixmap directly across frames (zero per-frame full-screen alloc).
    let mut pm = match wm_cache.main_pixmap.take() {
        Some(existing) if existing.width() == pw && existing.height() == ph => existing,
        _ => Pixmap::new(pw, ph)
            .ok_or_else(|| crate::HudError::Render("world_map pixmap allocation failed".to_owned()))?,
    };

    let raw_cam = ViewportCamera::new(
        ui.camera.center_wx,
        ui.camera.center_wy,
        ui.camera.zoom,
        pw,
        ph,
        dpi,
    );

    let sidebar_open = !ui.sidebar_collapsed;
    let drawer_open = !matches!(ui.right_drawer, RightDrawerMode::None);
    let has_active_rail = snap
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .any(|it| it.selected && it.label_id > 0);
    let map_left = if sidebar_open {
        SIDEBAR_MARGIN + SIDEBAR_W + 8.0 + if has_active_rail { ACTIVE_RAIL_W + 6.0 } else { 24.0 }
    } else if has_active_rail {
        SIDEBAR_MARGIN + ACTIVE_RAIL_W + 8.0
    } else {
        12.0
    };
    // Resolve live pose override (from high-frequency tracking thread without cloning snapshot Arc).
    let (live_mid, live_pos, live_body, live_cam, live_ug, live_fid, _live_fshort) =
        if let Some(ref lp) = ui.live_pose_override {
            (
                lp.map_id,
                lp.pos,
                lp.body_deg,
                lp.cam_deg,
                lp.is_underground,
                lp.floor_id,
                lp.floor_short.as_str(),
            )
        } else {
            (
                snap.player_map_id,
                snap.player_pos,
                snap.player_body_deg,
                snap.player_cam_deg,
                snap.player_is_underground,
                snap.player_floor_id,
                snap.player_floor_short.as_str(),
            )
        };

    // Reserve right-edge 48px column for zoom stack & floor elevator so route bar / toasts never overlap.
    let map_right = if drawer_open {
        (logical_w - DRAWER_W - DRAWER_MARGIN - 58.0).max(map_left + 120.0)
    } else {
        (logical_w - 60.0).max(map_left + 120.0)
    };

    // Layer 1: Overscanned crisp Bilinear Tile Canvas with zero-jitter integer-locked pan blit,
    // zero-hitch drag edge-crossing (direct opaque tile blitter), and smooth scaled-blit zoom.
    let visible_pins_count;
    let vis_pins_skipped;
    let mut visible_pins_screen: Vec<(f32, f32, String, bool)> = Vec::new();
    let mut pin_hits: Vec<WorldMapHitRegion> = Vec::new();
    let mut hovered_pin_info: Option<(&RadarPin, f32, f32)> = None;
    let effective_floors: Vec<(i32, String)>;
    let eff_cam: ViewportCamera;
    let bank_icon_rev: u64;
    let mut player_draw_pose: Option<(i32, f32, f32, f64, f64)> = None;
    let static_scene_key_now: Option<u64>;
    let mut static_scene_clear_rect_now: Option<(u32, u32, u32, u32)> = None;
    let can_save_static: bool;
    {
        let (ui_sprites, bank_rev, icon_rev_snap) = {
            let b = bank.lock().unwrap_or_else(|e| e.into_inner());
            (b.ui_sprites.clone(), b.content_rev, b.icon_rev)
        };
        bank_icon_rev = icon_rev_snap;
        wm_cache.sync_baked_scope(snap.viewed_map_id, dpi_q, ui_sprites.len());

        let meta_opt = assets.map(|src| {
            for &kind in MarkerUiKind::ALL {
                if !ui_sprites.contains_key(&kind)
                    && let Some(ref mut m) = missing
                {
                    (m.on_missing_ui)(kind);
                }
            }
            let db = src.maps_db();
            wm_cache.ensure_map_meta(snap.viewed_map_id, &db)
        });

        let (show_ug, eff_fid) = match ui.floor_view_mode {
            FloorViewMode::Surface => (false, None),
            FloorViewMode::Floor(fid) => (true, Some(fid)),
            FloorViewMode::FollowPlayer => {
                if ui.selected_floor_id.is_some() {
                    (true, ui.selected_floor_id)
                } else if ui.view_underground {
                    (true, None)
                } else {
                    let ug = snap.viewed_map_id == live_mid && live_ug;
                    (ug, ug.then_some(live_fid).flatten())
                }
            }
        };
        let ug_rec_opt = if show_ug {
            meta_opt.as_ref().and_then(|meta| {
                resolve_floor_overlay(
                    &meta.floor_overlays,
                    None,
                    eff_fid,
                    raw_cam.center_wx,
                    raw_cam.center_wy,
                )
            })
        } else {
            None
        };
        let ug_floor_key = ug_rec_opt.map(|r| (r.map_id, r.group_id, r.floor_id));

        let pad_px: u32 = if pw > 2200 || ph > 1400 { 256 } else { 320 };
        let zoom_bits = raw_cam.zoom.to_bits();
        let scale = raw_cam.scale_px_per_world();
        let interactive_now = ui.dragging || ui.fast_interactive || ui.player_gliding;

        // Fast dirty-rect player-only update path: when ONLY player pose changed inside the
        // unobstructed map interior, restore the previous ~88x88 px patch from `static_scene_pixmap`
        // and redraw only the player arrow + FOV cone (<0.2 ms, zero full-screen swizzle!).
        let has_blocking_overlay = ui.context_menu.is_some()
            || ui.region_picker_open
            || ui.lang_menu_open
            || ui.route_reset_menu_open
            || ui.hovered_pin_id.is_some()
            || control_hover_draws_tooltip(snap, ui)
            || ui.active_toast().is_some()
            || (snap.pins.is_empty() && snap.target.is_none() && !ui.empty_guide_dismissed);
        let static_key = {
            let mut h = DefaultHasher::new();
            snap.snapshot_rev.hash(&mut h);
            snap.viewed_map_id.hash(&mut h);
            snap.pin_source_mode.hash(&mut h);
            snap.active_web_provider.hash(&mut h);
            snap.web_filter_overridden.hash(&mut h);
            snap.guide_source.hash(&mut h);
            snap.pins.len().hash(&mut h);
            pw.hash(&mut h);
            ph.hash(&mut h);
            dpi_q.hash(&mut h);
            raw_cam.center_wx.to_bits().hash(&mut h);
            raw_cam.center_wy.to_bits().hash(&mut h);
            zoom_bits.hash(&mut h);
            show_ug.hash(&mut h);
            ug_floor_key.hash(&mut h);
            bank_rev.hash(&mut h);
            assets_tile_gen.hash(&mut h);
            icon_gen.hash(&mut h);
            bank_icon_rev.hash(&mut h);
            ui.floor_view_mode.hash(&mut h);
            ui.selected_floor_id.hash(&mut h);
            ui.view_underground.hash(&mut h);
            live_mid.hash(&mut h);
            live_ug.hash(&mut h);
            live_fid.hash(&mut h);
            ui.selected_pin_id.hash(&mut h);
            ui.hovered_target.hash(&mut h);
            ui.sidebar_collapsed.hash(&mut h);
            ui.right_drawer.hash(&mut h);
            if matches!(ui.right_drawer, RightDrawerMode::PinDetail(_))
                && let Some(ref det) = snap.selected_pin_detail
            {
                det.pin_id.hash(&mut h);
                det.guide_image_bytes.as_ref().map(|b| b.len()).hash(&mut h);
                if let Some((px, py)) = live_pos
                    && snap.viewed_map_id == live_mid
                {
                    (((det.lng - px).hypot(det.lat - py) / 5.0).round() as i64).hash(&mut h);
                }
            }
            ui.sidebar_scroll_y.round().to_bits().hash(&mut h);
            ui.drawer_scroll_y.round().to_bits().hash(&mut h);
            ui.active_rail_scroll_y.round().to_bits().hash(&mut h);
            ui.group_rail_scroll_y.round().to_bits().hash(&mut h);
            ui.manual_pick_mode.hash(&mut h);
            ui.manual_lock_floor.hash(&mut h);
            snap.pins.is_empty().hash(&mut h);
    ui.empty_guide_dismissed.hash(&mut h);
    ui.follow_player.hash(&mut h);
            ui.search_query.hash(&mut h);
            ui.route_search_query.hash(&mut h);
            ui.route_sec_search_query.hash(&mut h);
            ui.route_share_url_query.hash(&mut h);
            ui.diag_note.hash(&mut h);
            ui.ime_composition.hash(&mut h);
            ui.focused_input.map(|f| f as u8).hash(&mut h);
            ui.input_caret.hash(&mut h);
            ui.input_select_all.hash(&mut h);
            ui.recording_hotkey.hash(&mut h);
            ui.comm_category.hash(&mut h);
            ui.comm_current_map_only.hash(&mut h);
            ui.comm_preview_overrides.hash(&mut h);
            ui.route_sec_hide_done.hash(&mut h);
            ui.quit_confirm_armed.hash(&mut h);
            ui.reset_hk_confirm_armed.hash(&mut h);
            ui.clear_route_confirm_armed.hash(&mut h);
            ui.clear_pending_confirm_armed.hash(&mut h);
            ui.delete_route_confirm.hash(&mut h);
            ui.selected_only.hash(&mut h);
            ui.collapsed_groups.hash(&mut h);
            ui.empty_guide_dismissed.hash(&mut h);
            has_blocking_overlay.hash(&mut h);
            h.finish()
        };
        let cur_cam_key = (
            snap.viewed_map_id,
            raw_cam.center_wx.to_bits(),
            raw_cam.center_wy.to_bits(),
            zoom_bits,
        );
        let cam_moved = wm_cache
            .last_layer1_cam
            .is_some_and(|prev| prev != cur_cam_key);
        let can_use_static = !ui.dragging && !ui.fast_interactive && !has_blocking_overlay;
        can_save_static = can_use_static && !(ui.follow_player && ui.player_gliding && cam_moved);

        let new_pose_info = if snap.viewed_map_id == live_mid {
            if let Some((smid, pwx, pwy, body, cam_d)) = ui.smooth_player
                && smid == snap.viewed_map_id
            {
                let (px, py) = raw_cam.world_to_px(pwx, pwy);
                Some((snap.viewed_map_id, px, py, cam_d, body))
            } else if let Some((pwx, pwy)) = live_pos {
                let (px, py) = raw_cam.world_to_px(pwx, pwy);
                let body = live_body.or(live_cam).unwrap_or(0.0);
                let cam_d = live_cam.unwrap_or(body);
                Some((snap.viewed_map_id, px, py, cam_d, body))
            } else {
                None
            }
        } else {
            None
        };
        let pose_rect = |px: f32, py: f32| -> (u32, u32, u32, u32) {
            let rad = (44.0 * dpi).ceil();
            let x0 = (px - rad).floor().clamp(0.0, pw as f32) as u32;
            let y0 = (py - rad).floor().clamp(0.0, ph as f32) as u32;
            let x1 = (px + rad).ceil().clamp(0.0, pw as f32) as u32;
            let y1 = (py + rad).ceil().clamp(0.0, ph as f32) as u32;
            (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
        };
        let rect_inside_clear = |r: (u32, u32, u32, u32), clear: (u32, u32, u32, u32)| -> bool {
            r.0 >= clear.0
                && r.1 >= clear.1
                && r.0.saturating_add(r.2) <= clear.0.saturating_add(clear.2)
                && r.1.saturating_add(r.3) <= clear.1.saturating_add(clear.3)
        };
        if can_use_static
            && wm_cache.static_scene_key == Some(static_key)
            && let Some(ref static_pm) = wm_cache.static_scene_pixmap
            && static_pm.width() == pw
            && static_pm.height() == ph
            && let Some(clear_rect) = wm_cache.static_scene_clear_rect
            && let Some((pmid, npx, npy, ncam, nbody)) = new_pose_info
        {
            let new_r = pose_rect(npx, npy);
            let old_ok = wm_cache
                .prev_player_dirty_rect
                .is_none_or(|or| rect_inside_clear(or, clear_rect));
            if old_ok && rect_inside_clear(new_r, clear_rect) {
                let mut union_r = new_r;
                if let Some(or) = wm_cache.prev_player_dirty_rect {
                    // Restore background pixels cleanly from static_scene_pixmap.
                    let stride = pw as usize * 4;
                    let src_d = static_pm.data();
                    let dst_d = pm.data_mut();
                    for row in or.1..or.1.saturating_add(or.3) {
                        let off0 = row as usize * stride + or.0 as usize * 4;
                        let off1 = off0 + or.2 as usize * 4;
                        dst_d[off0..off1].copy_from_slice(&src_d[off0..off1]);
                    }
                    let x0 = or.0.min(new_r.0);
                    let y0 = or.1.min(new_r.1);
                    let x1 = or.0.saturating_add(or.2).max(new_r.0.saturating_add(new_r.2));
                    let y1 = or.1.saturating_add(or.3).max(new_r.1.saturating_add(new_r.3));
                    union_r = (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0));
                }
                draw_player_fov_and_arrow_world_map(&mut pm, npx, npy, ncam, nbody, dpi, None);
                wm_cache.prev_player_dirty_rect = Some(new_r);
                wm_cache.last_player_pose_drawn = Some((
                    pmid,
                    npx.round() as i32,
                    npy.round() as i32,
                    ncam.round() as i32,
                    nbody.round() as i32,
                ));
                let paint_ms = t0.elapsed().as_secs_f32() * 1000.0;
                return Ok(WorldMapRenderOutput {
                    pixmap: pm,
                    hits: Vec::new(),
                    visible_pins: wm_cache.static_scene_vis_count,
                    visible_pins_screen: Vec::new(),
                    hits_preserved: true,
                    vis_pins_skipped: false,
                    dirty_rect_px: Some(union_r),
                    sidebar_max_scroll_y: wm_cache.static_scene_max_scrolls.0,
                    group_rail_max_scroll_y: wm_cache.static_scene_max_scrolls.1,
                    active_rail_max_scroll_y: wm_cache.static_scene_max_scrolls.2,
                    drawer_max_scroll_y: wm_cache.static_scene_max_scrolls.3,
                    slider_track_logical: wm_cache.static_scene_slider,
                    ime_anchor_logical: wm_cache.static_scene_ime,
                    paint_ms,
                    has_missing_tiles: wm_cache
                        .tile_canvas
                        .as_ref()
                        .is_some_and(|tc| tc.has_missing_tiles),
                });
            }
        }
        static_scene_key_now = Some(static_key);
        let clear_x0 = (map_left * dpi).ceil().clamp(0.0, pw as f32) as u32;
        let clear_y0 = (96.0 * dpi).ceil().clamp(0.0, ph as f32) as u32;
        let clear_x1 = (map_right * dpi).floor().clamp(0.0, pw as f32) as u32;
        let clear_y1 = ((logical_h - 156.0) * dpi).floor().clamp(0.0, ph as f32) as u32;
        if clear_x1 > clear_x0 && clear_y1 > clear_y0 {
            static_scene_clear_rect_now =
                Some((clear_x0, clear_y0, clear_x1 - clear_x0, clear_y1 - clear_y0));
        }

        // Path 1: Fast exact pan (same zoom/map/ug within ±pad_px overscan).
        // During active drag/zoom, NEVER stall to rebuild the whole canvas just because a
        // background tile arrived; HQ settle refreshes seamlessly as soon as input pauses.
        let mut used_fast_path = false;
        let mut resolved_cam = raw_cam;

        if let Some(ref tc) = wm_cache.tile_canvas
            && tc.map_id == snap.viewed_map_id
            && tc.zoom_bits == zoom_bits
            && tc.dpi_q == dpi_q
            && tc.show_ug == show_ug
            && tc.ug_floor_key == ug_floor_key
            && (tc.bank_rev == bank_rev || interactive_now)
            && (!tc.has_missing_tiles || tc.tile_gen == assets_tile_gen || interactive_now)
            && (tc.hq || interactive_now)
            && tc.view_w == pw
            && tc.view_h == ph
        {
            let shift_x = ((raw_cam.center_wx - tc.center_wx) * scale).round() as i32;
            let shift_y = ((raw_cam.center_wy - tc.center_wy) * scale).round() as i32;
            if shift_x.unsigned_abs() <= tc.pad_px && shift_y.unsigned_abs() <= tc.pad_px {
                let sx_u = (tc.pad_px as i32 + shift_x) as usize;
                let sy_u = (tc.pad_px as i32 + shift_y) as usize;
                blit_tile_canvas_window(&tc.pixmap, &mut pm, sx_u, sy_u);
                wm_cache.tile_canvas_hits = wm_cache.tile_canvas_hits.saturating_add(1);
                // Lock pins/waypoints/routes/player to the exact same integer pan delta -> 0 px jitter!
                resolved_cam = ViewportCamera::new(
                    tc.center_wx + f64::from(shift_x) / scale,
                    tc.center_wy + f64::from(shift_y) / scale,
                    raw_cam.zoom,
                    pw,
                    ph,
                    dpi,
                );
                used_fast_path = true;
            }
        }

        // Path 2: Smooth 60+ FPS interactive zoom animation blit (X-LUT opaque scanline scale).
        if !used_fast_path
            && ui.fast_interactive
            && let Some(ref tc) = wm_cache.tile_canvas
            && tc.map_id == snap.viewed_map_id
            && tc.dpi_q == dpi_q
            && tc.show_ug == show_ug
            && tc.ug_floor_key == ug_floor_key
            && tc.view_w == pw
            && tc.view_h == ph
        {
            let zoom_ratio = 2f64.powf(raw_cam.zoom - tc.zoom) as f32;
            if (0.35..=2.8).contains(&zoom_ratio) {
                let (tc_sx, tc_sy) = raw_cam.world_to_px(tc.center_wx, tc.center_wy);
                let off_x = tc_sx - (tc.pixmap.width() as f32 * 0.5) * zoom_ratio;
                let off_y = tc_sy - (tc.pixmap.height() as f32 * 0.5) * zoom_ratio;
                blit_scaled_opaque(
                    &tc.pixmap,
                    &mut pm,
                    zoom_ratio,
                    off_x,
                    off_y,
                    MAP_OCEAN_RGBA,
                );
                wm_cache.tile_canvas_hits = wm_cache.tile_canvas_hits.saturating_add(1);
                used_fast_path = true;
            }
        }

        // Path 3: Build overscanned tile_canvas using direct opaque tile blitter
        // (~3-4 ms Nearest when crossing overscan edge mid-drag, ~8-10 ms Bilinear on HQ settle).
        if !used_fast_path {
            let tc_w = pw.saturating_add(pad_px.saturating_mul(2));
            let tc_h = ph.saturating_add(pad_px.saturating_mul(2));
            let mut tc_pm = match wm_cache.tile_canvas.take() {
                Some(old) if old.pixmap.width() == tc_w && old.pixmap.height() == tc_h => old.pixmap,
                _ => Pixmap::new(tc_w, tc_h).ok_or_else(|| {
                    crate::HudError::Render("world_map tile_canvas allocation failed".to_owned())
                })?,
            };
            tc_pm.fill(Color::from_rgba8(
                MAP_OCEAN_RGBA[0],
                MAP_OCEAN_RGBA[1],
                MAP_OCEAN_RGBA[2],
                MAP_OCEAN_RGBA[3],
            ));
            let tc_cam = ViewportCamera::new(
                raw_cam.center_wx,
                raw_cam.center_wy,
                raw_cam.zoom,
                tc_w,
                tc_h,
                dpi,
            );
            let tile_q = if interactive_now {
                FilterQuality::Nearest
            } else {
                FilterQuality::Bilinear
            };
            let mut path3_missing_tiles = false;
            if let Some(ref meta) = meta_opt {
                if let Some(mdata) = meta.db.map(snap.viewed_map_id)
                    && let Some(ref d2) = mdata.detail_v2
                    && !d2.map_version.trim().is_empty()
                {
                    draw_map_tiles_with_quality(
                        &mut tc_pm,
                        &tc_cam,
                        snap.viewed_map_id,
                        d2,
                        bank,
                        None,
                        tile_q,
                        |tz, tx, ty| {
                            path3_missing_tiles = true;
                            if let Some(ref mut m) = missing {
                                (m.on_missing_tile)(tz, tx, ty);
                            }
                        },
                    );
                }
                if show_ug {
                    let mut dim_p = Paint::default();
                    dim_p.set_color_rgba8(10, 12, 18, 128);
                    if let Some(rect_path) =
                        build_rounded_rect_path(0.0, 0.0, tc_w as f32, tc_h as f32, 0.0)
                    {
                        tc_pm.fill_path(
                            &rect_path,
                            &dim_p,
                            FillRule::Winding,
                            Transform::identity(),
                            None,
                        );
                    }
                    if let Some(rec) = ug_rec_opt {
                        let ug_pm = {
                            let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                            b.ug.get(&(rec.map_id, rec.group_id, rec.floor_id))
                        };
                        if let Some(ug_img) = ug_pm {
                            draw_underground_overlay(&mut tc_pm, &tc_cam, rec, &ug_img, None);
                        } else {
                            path3_missing_tiles = true;
                            if let Some(ref mut m) = missing {
                                (m.on_missing_ug)(rec.map_id, rec.group_id, rec.floor_id);
                            }
                        }
                    }
                }
            }
            draw_subtle_map_grid(&mut tc_pm, &tc_cam);
            blit_tile_canvas_window(&tc_pm, &mut pm, pad_px as usize, pad_px as usize);
            wm_cache.tile_canvas = Some(TileCanvasCache {
                map_id: snap.viewed_map_id,
                zoom_bits,
                zoom: raw_cam.zoom,
                dpi_q,
                center_wx: raw_cam.center_wx,
                center_wy: raw_cam.center_wy,
                show_ug,
                ug_floor_key,
                bank_rev,
                tile_gen: assets_tile_gen,
                has_missing_tiles: path3_missing_tiles,
                hq: !interactive_now,
                pad_px,
                view_w: pw,
                view_h: ph,
                pixmap: tc_pm,
            });
        }

        eff_cam = resolved_cam;
        let cam = &eff_cam;

        // Dynamic camera-aware HoYoLAB Floor Elevator: shows overlapping cave floors under the
        // current map view center (never stuck at a distant player pos; hides cleanly outside caves).
        effective_floors = if let Some(ref meta) = meta_opt {
            let view_pad = ((f64::from(pw) * 0.25) / cam.scale_px_per_world()).clamp(120.0, 320.0);
            let mut cands: Vec<_> = meta
                .floor_overlays
                .iter()
                .filter(|r| {
                    r.floor_id != 0
                        && (r.lx - view_pad) <= cam.center_wx
                        && cam.center_wx <= (r.rx + view_pad)
                        && (r.ly - view_pad) <= cam.center_wy
                        && cam.center_wy <= (r.ry + view_pad)
                })
                .collect();
            cands.sort_by_key(|r| (r.group_id, r.floor_id));
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for rec in cands {
                if seen.insert(rec.floor_id) {
                    let lbl = snap
                        .available_floors
                        .iter()
                        .find(|(fid, _)| *fid == rec.floor_id)
                        .map(|(_, l)| l.clone())
                        .unwrap_or_else(|| short_floor_elevator_label(&rec.floor_name, out.len()));
                    out.push((rec.floor_id, lbl));
                    if out.len() >= 6 {
                        break;
                    }
                }
            }
            out
        } else {
            snap.available_floors.clone()
        };

        draw_route_legs(&mut pm, cam, &snap.route_legs, None);

        // Batch-snapshot all visible waypoint icons under a single lock.
        if snap.show_waypoints
            && let Some(ref meta) = meta_opt
            && let Some(mdata) = meta.db.map(snap.viewed_map_id)
        {
            let mut vis_wps = Vec::new();
            for wp in &mdata.waypoints {
                if !wp.is_primary || wp.label_id <= 0 {
                    continue;
                }
                let (sx, sy) = cam.world_to_px(wp.x_pos, wp.y_pos);
                if sx < -24.0 || sx > pw as f32 + 24.0 || sy < -24.0 || sy > ph as f32 + 24.0 {
                    continue;
                }
                vis_wps.push((wp, sx, sy));
            }
            let mut wp_icons: HashMap<i32, Option<Arc<Pixmap>>> = HashMap::new();
            {
                let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                for (wp, _, _) in &vis_wps {
                    wp_icons.entry(wp.label_id).or_insert_with(|| {
                        b.icons.get(&IconKey::Label(snap.viewed_map_id, wp.label_id))
                    });
                }
            }
            let mut missed_wp_lids = std::collections::HashSet::new();
            for (wp, sx, sy) in vis_wps {
                let wp_icon = wp_icons.get(&wp.label_id).and_then(|o| o.as_deref());
                if wp_icon.is_none()
                    && missed_wp_lids.insert(wp.label_id)
                    && let Some(ref mut m) = missing
                {
                    (m.on_missing_icon)(IconKey::Label(snap.viewed_map_id, wp.label_id));
                }
                let (wp_op_b, _) = opacity_bucket(0.92);
                let key: BakedPinKey = (
                    snap.viewed_map_id,
                    wp.label_id,
                    dpi_q,
                    wp.icon_sign.clamp(0, 3) as u8,
                    wp.z_level.clamp(-8, 7) as i8,
                    0u8,
                    true,
                    wp_icon.is_some(),
                    wp_op_b,
                );
                draw_or_bake_marker(
                    &mut pm,
                    sx,
                    sy,
                    WM_WAYPOINT_SCALE * dpi,
                    0.92,
                    key,
                    wp_icon,
                    &ui_sprites,
                    wm_cache,
                    dpi,
                );
            }
        }

        let empty_floor_meta = HashMap::new();
        let floor_meta_ref = meta_opt
            .as_ref()
            .map_or(&empty_floor_meta, |m| &m.floor_meta);

        let has_focus = !snap.focus_keys.is_empty();
        let target_id = snap.target.as_ref().map(|t| t.id.as_str());
        let selected_id = ui.selected_pin_id.as_deref();
        let hovered_id = ui.hovered_pin_id.as_deref();
        let live_fid_str = live_fid.map(|f| f.to_string());
        let sel_fid_str = match ui.floor_view_mode {
            FloorViewMode::Floor(f) => Some(f.to_string()),
            FloorViewMode::Surface => None,
            FloorViewMode::FollowPlayer => ui.selected_floor_id.map(|f| f.to_string()),
        };
        let margin = 28.0 * dpi;
        let cw_f = pw as f32;
        let ch_f = ph as f32;

        let mut visible: Vec<(&RadarPin, f32, f32, bool, bool, bool, bool)> = Vec::new();
        for pin in snap.pins.iter() {
            if snap.excluded_ids.contains(&pin.id) && !(snap.show_marked && pin.marked) {
                continue;
            }
            if pin.marked && !snap.show_marked {
                continue;
            }
            let (sx, sy) = cam.world_to_px(pin.lng, pin.lat);
            if sx < -margin || sx > cw_f + margin || sy < -margin || sy > ch_f + margin {
                continue;
            }
            let same_floor = match ui.floor_view_mode {
                FloorViewMode::Surface => !pin.is_underground,
                FloorViewMode::Floor(_) => {
                    is_pin_same_floor(pin, true, sel_fid_str.as_deref())
                }
                FloorViewMode::FollowPlayer => {
                    if sel_fid_str.is_some() {
                        is_pin_same_floor(pin, true, sel_fid_str.as_deref())
                    } else if snap.viewed_map_id == live_mid {
                        is_pin_same_floor(pin, live_ug, live_fid_str.as_deref())
                    } else {
                        true
                    }
                }
            };
            let is_target = target_id == Some(pin.id.as_str());
            let is_selected = selected_id == Some(pin.id.as_str());
            let focused = is_target
                || is_selected
                || !has_focus
                || gh_core::nav_controller::pin_matches_focus_keys(
                    Some(pin.label_id as i64).filter(|&v| v > 0),
                    &pin.category,
                    &snap.focus_keys,
                );
            visible.push((pin, sx, sy, same_floor, focused, is_target, is_selected));
            if visible.len() >= MAX_WORLD_MAP_VISIBLE_PINS {
                break;
            }
        }
        visible_pins_count = visible.len();
        visible.sort_by_key(|(_, _, _, same_floor, focused, is_target, is_sel)| {
            (*is_sel as u8) * 8 + (*is_target as u8) * 4 + (*focused as u8) * 2 + (*same_floor as u8)
        });
        // Screen-space overdraw culling for extreme density (>800 pins): highest-priority pins
        // sit at the tail of `visible`; keep them first, then reverse back to painter's order.
        if visible.len() > 800 {
            let cell_px = if interactive_now {
                (22.0 * dpi).max(16.0)
            } else {
                (10.0 * dpi).max(8.0)
            };
            let pad_i = margin.ceil() as i32;
            let gw = (((cw_f + 2.0 * margin) / cell_px).ceil() as usize).max(1);
            let gh = (((ch_f + 2.0 * margin) / cell_px).ceil() as usize).max(1);
            let mut occupied = vec![0u8; gw.saturating_mul(gh)];
            let mut kept = Vec::with_capacity(visible.len().min(occupied.len() + 8));
            for item in visible.into_iter().rev() {
                if item.5 || item.6 {
                    kept.push(item);
                    continue;
                }
                let cx = (((item.1 + pad_i as f32) / cell_px).max(0.0) as usize).min(gw - 1);
                let cy = (((item.2 + pad_i as f32) / cell_px).max(0.0) as usize).min(gh - 1);
                let idx = cy * gw + cx;
                if occupied[idx] == 0 {
                    occupied[idx] = 1;
                    kept.push(item);
                }
            }
            kept.reverse();
            visible = kept;
        }

        // Batch-lookup all visible pin icons (Label + Url fallback for AppSample/Kongying) under ONE lock.
        let mut pin_icons: HashMap<i32, Option<Arc<Pixmap>>> = HashMap::new();
        let mut url_icons: HashMap<String, Option<Arc<Pixmap>>> = HashMap::new();
        if assets.is_some() {
            let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
            for (pin, _, _, _, _, _, _) in &visible {
                if pin.label_id > 0 {
                    pin_icons.entry(pin.label_id).or_insert_with(|| {
                        b.icons.get(&IconKey::Label(snap.viewed_map_id, pin.label_id))
                    });
                } else if let Some(ref url) = pin.icon_url
                    && !url.is_empty()
                {
                    url_icons.entry(url.clone()).or_insert_with(|| {
                        b.icons.get(&IconKey::Url(url.clone()))
                    });
                }
            }
        }
        let mut missed_pin_lids = std::collections::HashSet::new();
        let mut missed_urls = std::collections::HashSet::new();

        let dense_dot_mode =
            (cam.zoom < -2.2 && visible.len() > 400)
                || (visible.len() > 1_200 && dpi >= 1.5 && cam.zoom < -1.5);
        let (dot_unmarked, dot_marked) = if dense_dot_mode {
            let cached_ok = wm_cache
                .baked_dense_dots
                .as_ref()
                .is_some_and(|(dq, _, _)| *dq == dpi_q);
            if !cached_ok {
                let r = 4.0 * dpi;
                let sz = ((r + 2.0).ceil() * 2.0).max(8.0) as u32;
                let half = sz as f32 * 0.5;
                let mk_dot = |rgba: [u8; 4]| -> Arc<Pixmap> {
                    let mut p = Pixmap::new(sz, sz).expect("dense dot pixmap");
                    if let Some(c) = PathBuilder::from_circle(half, half, r) {
                        let mut paint = Paint {
                            anti_alias: true,
                            ..Default::default()
                        };
                        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
                        p.fill_path(&c, &paint, FillRule::Winding, Transform::identity(), None);
                    }
                    Arc::new(p)
                };
                wm_cache.baked_dense_dots = Some((
                    dpi_q,
                    mk_dot([211, 188, 142, 232]),
                    mk_dot([150, 160, 175, 168]),
                ));
            }
            wm_cache
                .baked_dense_dots
                .as_ref()
                .map(|(_, u, m)| (Some(Arc::clone(u)), Some(Arc::clone(m))))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let target_accent = snap
            .target
            .as_ref()
            .and_then(|t| t.accent)
            .unwrap_or(DEFAULT_RADAR_ROUTE_COLOR);
        let skip_vis_screen = (ui.dragging || ui.fast_interactive) && visible_pins_count > 800;
        vis_pins_skipped = skip_vis_screen;
        let skip_pin_hits = ui.skip_pin_hits || skip_vis_screen;
        let mut drew_target = false;
        if !skip_vis_screen {
            visible_pins_screen.reserve(visible.len());
        }

        for (pin, sx, sy, same_floor, focused, is_target, is_selected) in &visible {
            if *is_target {
                drew_target = true;
            }
            if hovered_id == Some(pin.id.as_str()) {
                hovered_pin_info = Some((*pin, *sx, *sy));
            }
            let lx = *sx / dpi;
            let ly = *sy / dpi;
            if !skip_vis_screen {
                visible_pins_screen.push((lx, ly, pin.id.clone(), *same_floor));
            }
            let is_locked = *is_target && snap.target.as_ref().is_some_and(|t| t.is_locked);
            let op: f32 = if *is_selected || *is_target {
                1.0
            } else if pin.marked {
                0.42
            } else if *same_floor && *focused {
                1.0
            } else {
                0.46
            };
            if dense_dot_mode && !*is_selected && !*is_target {
                let sp_opt = if pin.marked {
                    dot_marked.as_deref()
                } else {
                    dot_unmarked.as_deref()
                };
                if let Some(sp) = sp_opt {
                    let op_u8 = (op.clamp(0.0, 1.0) * 255.0).round() as u8;
                    let half = sp.width() as i32 / 2;
                    blit_premul_over(
                        &mut pm,
                        sp,
                        sx.round() as i32 - half,
                        sy.round() as i32 - half,
                        op_u8,
                    );
                }
                if !skip_pin_hits {
                    pin_hits.push(WorldMapHitRegion {
                        rect: LogicalRect::new(lx - 8.0, ly - 8.0, 16.0, 16.0),
                        target: WorldMapHitTarget::PinHit(pin.id.clone()),
                    });
                }
                continue;
            }

            let icon_pm = if assets.is_some() {
                if pin.label_id > 0 {
                    let cached = pin_icons.get(&pin.label_id).and_then(|o| o.as_deref());
                    if cached.is_none()
                        && missed_pin_lids.insert(pin.label_id)
                        && let Some(ref mut m) = missing
                    {
                        (m.on_missing_icon)(IconKey::Label(snap.viewed_map_id, pin.label_id));
                    }
                    cached
                } else if let Some(ref url) = pin.icon_url
                    && !url.is_empty()
                {
                    let cached = url_icons.get(url.as_str()).and_then(|o| o.as_deref());
                    if cached.is_none()
                        && missed_urls.insert(url.clone())
                        && let Some(ref mut m) = missing
                    {
                        (m.on_missing_icon)(IconKey::Url(url.clone()));
                    }
                    cached
                } else {
                    None
                }
            } else {
                None
            };
            let floor_rel = if snap.viewed_map_id == live_mid
                && ui.floor_view_mode != FloorViewMode::Surface
            {
                resolve_floor_vertical_rel(
                    live_ug,
                    live_fid,
                    pin.is_underground,
                    pin.floor_id.as_deref(),
                    floor_meta_ref,
                )
            } else {
                None
            };

            if *is_selected || *is_target {
                if *is_selected {
                    draw_target_beacon_ring(&mut pm, *sx, *sy, 23.5 * dpi, BRIGHT_GOLD, dpi, None);
                } else if is_locked {
                    draw_target_beacon_ring(
                        &mut pm,
                        *sx,
                        *sy,
                        22.5 * dpi,
                        LOCKED_TARGET_GOLD,
                        dpi,
                        None,
                    );
                } else if snap.target.as_ref().is_some_and(|t| t.is_route_stop) {
                    draw_target_beacon_ring(&mut pm, *sx, *sy, 22.5 * dpi, target_accent, dpi, None);
                }
                draw_hoyolab_marker(
                    &mut pm,
                    *sx,
                    *sy,
                    WM_PIN_SCALE * 1.15 * dpi,
                    icon_pm,
                    &ui_sprites,
                    true,
                    is_locked,
                    pin.icon_sign,
                    pin.z_level,
                    floor_rel,
                    op,
                    None,
                );
            } else {
                let frel_u8 = match floor_rel {
                    None => 0u8,
                    Some(crate::map_viewport::FloorVerticalRel::Above) => 1u8,
                    Some(crate::map_viewport::FloorVerticalRel::Below) => 2u8,
                    Some(crate::map_viewport::FloorVerticalRel::Different) => 3u8,
                };
                let lid_key = if pin.label_id > 0 {
                    pin.label_id
                } else if let Some(ref u) = pin.icon_url {
                    // Hash URL into negative space so distinct provider icons bake separately.
                    let mut uh = DefaultHasher::new();
                    u.hash(&mut uh);
                    -((uh.finish() & 0x7FFF_FFFF).max(1) as i32)
                } else {
                    0
                };
                let (op_b, _) = opacity_bucket(op);
                let key: BakedPinKey = (
                    snap.viewed_map_id,
                    lid_key,
                    dpi_q,
                    pin.icon_sign.clamp(0, 3) as u8,
                    pin.z_level.clamp(-8, 7) as i8,
                    frel_u8,
                    false,
                    icon_pm.is_some(),
                    op_b,
                );
                draw_or_bake_marker(
                    &mut pm,
                    *sx,
                    *sy,
                    WM_PIN_SCALE * dpi,
                    op,
                    key,
                    icon_pm,
                    &ui_sprites,
                    wm_cache,
                    dpi,
                );
            }
            if !skip_pin_hits {
                pin_hits.push(WorldMapHitRegion {
                    rect: LogicalRect::new(lx - 18.0, ly - 18.0, 36.0, 36.0),
                    target: WorldMapHitTarget::PinHit(pin.id.clone()),
                });
            }
        }

        // Always render active/locked target marker even when absent from local filter pins.
        if !drew_target
            && let Some(ref tgt) = snap.target
        {
            let (sx, sy) = cam.world_to_px(tgt.lng, tgt.lat);
            if sx >= -margin && sx <= cw_f + margin && sy >= -margin && sy <= ch_f + margin {
                let accent = if tgt.is_locked {
                    LOCKED_TARGET_GOLD
                } else {
                    tgt.accent.unwrap_or(target_accent)
                };
                draw_target_beacon_ring(&mut pm, sx, sy, 22.5 * dpi, accent, dpi, None);
                draw_hoyolab_marker(
                    &mut pm,
                    sx,
                    sy,
                    WM_PIN_SCALE * 1.15 * dpi,
                    None,
                    &ui_sprites,
                    true,
                    tgt.is_locked,
                    if tgt.is_underground { 1 } else { 0 },
                    0,
                    None,
                    1.0,
                    None,
                );
                let lx = sx / dpi;
                let ly = sy / dpi;
                pin_hits.push(WorldMapHitRegion {
                    rect: LogicalRect::new(lx - 19.0, ly - 19.0, 38.0, 38.0),
                    target: WorldMapHitTarget::PinHit(tgt.id.clone()),
                });
            }
        }

        draw_route_continuity_threads(&mut pm, cam, &snap.route_legs, None);

        // Web Map-identical Route Overlay: dashed amber curved teleport leg, clickable S{n}
        // overview section badges, and crisp numbered stop circles `1, 2, 3`.
        draw_world_map_route_overlay(&mut pm, cam, snap, fonts, dpi, dpi_q, wm_cache, &mut pin_hits);

        if let Some(ref anc) = snap.route_anchor
            && snap.route_teleport_leg.is_none()
        {
            draw_hint_beacon(&mut pm, cam, anc, 15.0);
        }

        // Video Follow-Play Streamer Beacon on Native World Map (rose-magenta tether + dart + pill).
        if let Some(ref st) = snap.streamer
            && st.map_id == snap.viewed_map_id
        {
            let (sx, sy) = cam.world_to_px(st.world_x, st.world_y);
            let player_on_map = (snap.viewed_map_id == live_mid)
                .then(|| {
                    ui.smooth_player
                        .filter(|(smid, ..)| *smid == snap.viewed_map_id)
                        .map(|(_, wx, wy, _, _)| (wx, wy))
                        .or(live_pos)
                })
                .flatten();
            if let Some((pwx, pwy)) = player_on_map {
                let (px, py) = cam.world_to_px(pwx, pwy);
                let mut tp = PathBuilder::new();
                tp.move_to(px, py);
                tp.line_to(sx, sy);
                if let Some(tether) = tp.finish() {
                    let mut lp = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    lp.set_color_rgba8(244, 114, 182, 150);
                    let ls = tiny_skia::Stroke {
                        width: (1.7 * dpi).clamp(1.2, 2.8),
                        dash: tiny_skia::StrokeDash::new(vec![6.0 * dpi, 4.5 * dpi], 0.0),
                        ..tiny_skia::Stroke::default()
                    };
                    pm.stroke_path(&tether, &lp, &ls, Transform::identity(), None);
                }
            }
            if sx >= -40.0 && sx <= pw as f32 + 40.0 && sy >= -40.0 && sy <= ph as f32 + 40.0 {
                if let Some(ring) = PathBuilder::from_circle(sx, sy, 13.5 * dpi) {
                    let mut gp = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    gp.set_color_rgba8(244, 114, 182, 76);
                    pm.fill_path(&ring, &gp, FillRule::Winding, Transform::identity(), None);
                }
                let ang = st
                    .heading_deg
                    .map(|deg| (deg as f32).to_radians())
                    .unwrap_or(0.0);
                crate::star_dart::draw_star_dart(
                    &mut pm,
                    sx,
                    sy,
                    11.5 * dpi,
                    ang,
                    crate::star_dart::StarDartStyle::STREAMER,
                    Transform::identity(),
                    None,
                );
                let pill_txt = if st.cooldown_s > 0 {
                    format!("⏳ {}s", st.cooldown_s)
                } else if st.paused {
                    match st.distance_m {
                        Some(d) => format!("⏸ {}m", d.round() as i32),
                        None => "⏸".to_owned(),
                    }
                } else {
                    match st.distance_m {
                        Some(d) => format!("▶ {}m", d.round() as i32),
                        None => "▶".to_owned(),
                    }
                };
                let pill_txt = if st.is_underground {
                    format!("{pill_txt} · UG")
                } else {
                    pill_txt
                };
                let accent = if st.cooldown_s > 0 {
                    [245, 217, 155, 248]
                } else if st.paused {
                    [251, 191, 36, 250]
                } else {
                    [244, 114, 182, 250]
                };
                let fs = (10.5 * dpi).max(10.5);
                let st_txt = TextStyle::new(fs, FontWeightRole::Bold, accent)
                    .with_line_height((13.0 * dpi).max(13.0));
                let m = fonts.measure_text(&pill_txt, st_txt, None, Wrap::None, Ellipsize::None);
                let bw = (m.width + 12.0 * dpi).clamp(36.0 * dpi, 140.0 * dpi);
                let bh = (18.0 * dpi).round();
                let bx = (sx - bw * 0.5).clamp(8.0 * dpi, (pw as f32 - bw - 8.0 * dpi).max(8.0));
                let by = (sy - 16.0 * dpi - bh).clamp(8.0 * dpi, (ph as f32 - bh - 8.0 * dpi).max(8.0));
                if let Some(bg) = build_rounded_rect_path(bx, by, bw, bh, 6.0 * dpi) {
                    let mut p = Paint { anti_alias: true, ..Default::default() };
                    p.set_color_rgba8(14, 18, 28, 224);
                    pm.fill_path(&bg, &p, FillRule::Winding, Transform::identity(), None);
                    let mut rim = Paint { anti_alias: true, ..Default::default() };
                    rim.set_color_rgba8(accent[0], accent[1], accent[2], 195);
                    pm.stroke_path(
                        &bg,
                        &rim,
                        &tiny_skia::Stroke { width: (1.1 * dpi).max(1.0), ..tiny_skia::Stroke::default() },
                        Transform::identity(),
                        None,
                    );
                }
                let ty = by + (bh - m.visual_height.max(fs * 0.72)) * 0.5 - m.visual_top_offset;
                let _ = fonts.draw_text(
                    &mut pm.as_mut(),
                    &pill_txt,
                    bx,
                    ty,
                    Some(bw),
                    TextAlign::Center,
                    Wrap::None,
                    Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(1)),
                    st_txt,
                    TextEffect::None,
                );
            }
        }

        // Save static map+pins+routes scene BEFORE drawing player arrow so future player-only
        // glide ticks can copy back just the ~88x88 dirty patch. Skip the 15-33 MB memcpy when
        // Layer 1 inputs haven't changed since the cached snapshot.
        wm_cache.last_layer1_cam = Some(cur_cam_key);
        if can_save_static && static_scene_clear_rect_now.is_some() {
            let layer1_key = {
                let mut h = DefaultHasher::new();
                snap.viewed_map_id.hash(&mut h);
                pw.hash(&mut h);
                ph.hash(&mut h);
                dpi_q.hash(&mut h);
                cam.center_wx.to_bits().hash(&mut h);
                cam.center_wy.to_bits().hash(&mut h);
                zoom_bits.hash(&mut h);
                show_ug.hash(&mut h);
                ug_floor_key.hash(&mut h);
                ui.floor_view_mode.hash(&mut h);
                ui.selected_floor_id.hash(&mut h);
                ui.view_underground.hash(&mut h);
                live_mid.hash(&mut h);
                live_ug.hash(&mut h);
                live_fid.hash(&mut h);
                bank_rev.hash(&mut h);
                bank_icon_rev.hash(&mut h);
                assets_tile_gen.hash(&mut h);
                icon_gen.hash(&mut h);
                ui_sprites.len().hash(&mut h);
                interactive_now.hash(&mut h);
                wm_cache
                    .tile_canvas
                    .as_ref()
                    .map(|tc| (tc.hq, tc.has_missing_tiles))
                    .hash(&mut h);
                snap.show_waypoints.hash(&mut h);
                snap.show_marked.hash(&mut h);
                snap.focused_label_ids.hash(&mut h);
                snap.pins.len().hash(&mut h);
                for p in snap.pins.iter() {
                    (&p.id, p.marked, p.label_id, p.lat.to_bits(), p.lng.to_bits()).hash(&mut h);
                }
                hash_str_set(&snap.excluded_ids, &mut h);
                hash_str_set(&snap.focus_keys, &mut h);
                snap.route_legs.len().hash(&mut h);
                for l in snap.route_legs.iter() {
                    (
                        l.step_index,
                        l.done,
                        l.emphasized,
                        l.color,
                        l.from_lat.to_bits(),
                        l.from_lng.to_bits(),
                        l.to_lat.to_bits(),
                        l.to_lng.to_bits(),
                    )
                        .hash(&mut h);
                }
                snap.target
                    .as_ref()
                    .map(|t| {
                        (
                            &t.id,
                            t.lat.to_bits(),
                            t.lng.to_bits(),
                            t.is_locked,
                            t.is_underground,
                            t.is_route_stop,
                            t.accent,
                        )
                    })
                    .hash(&mut h);
                snap.route_anchor
                    .as_ref()
                    .map(|a| (&a.id, a.lat.to_bits(), a.lng.to_bits(), a.accent))
                    .hash(&mut h);
                snap.route_teleport_leg
                    .map(|((a, b), (c, d))| (a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()))
                    .hash(&mut h);
                snap.route_active_stops.len().hash(&mut h);
                for s in &snap.route_active_stops {
                    (s.step, &s.pin_id, s.lat.to_bits(), s.lng.to_bits(), s.done).hash(&mut h);
                }
                snap.route_overview_badges.len().hash(&mut h);
                for b in &snap.route_overview_badges {
                    (
                        b.section_index,
                        b.lat.to_bits(),
                        b.lng.to_bits(),
                        b.color_rgba,
                        b.enabled,
                    )
                        .hash(&mut h);
                }
                ui.selected_pin_id.hash(&mut h);
                if let Some(ref st) = snap.streamer {
                    true.hash(&mut h);
                    st.map_id.hash(&mut h);
                    st.world_x.round().to_bits().hash(&mut h);
                    st.world_y.round().to_bits().hash(&mut h);
                    st.heading_deg.map(|d| d.round() as i32).hash(&mut h);
                    st.paused.hash(&mut h);
                    st.cooldown_s.hash(&mut h);
                    st.distance_m.map(|d| d.round() as i32).hash(&mut h);
                    st.is_underground.hash(&mut h);
                    st.nearest_tp_label.hash(&mut h);
                } else {
                    false.hash(&mut h);
                }
                h.finish()
            };
            let already_fresh = wm_cache.static_scene_layer1_key == Some(layer1_key)
                && wm_cache
                    .static_scene_pixmap
                    .as_ref()
                    .is_some_and(|ss| ss.width() == pw && ss.height() == ph);
            if !already_fresh {
                match wm_cache.static_scene_pixmap.as_mut() {
                    Some(ss) if ss.width() == pw && ss.height() == ph => {
                        ss.data_mut().copy_from_slice(pm.data());
                    }
                    _ => {
                        wm_cache.static_scene_pixmap = Some(pm.clone());
                    }
                }
                wm_cache.static_scene_layer1_key = Some(layer1_key);
            }
        }

        if snap.viewed_map_id == live_mid {
            if let Some((smid, pwx, pwy, body, cam_d)) = ui.smooth_player
                && smid == snap.viewed_map_id
            {
                let (px, py) = cam.world_to_px(pwx, pwy);
                player_draw_pose = Some((smid, px, py, cam_d, body));
                draw_player_fov_and_arrow_world_map(&mut pm, px, py, cam_d, body, dpi, None);
            } else if let Some((pwx, pwy)) = live_pos {
                let (px, py) = cam.world_to_px(pwx, pwy);
                let body = live_body.or(live_cam).unwrap_or(0.0);
                let cam_d = live_cam.unwrap_or(body);
                player_draw_pose = Some((live_mid, px, py, cam_d, body));
                draw_player_fov_and_arrow_world_map(&mut pm, px, py, cam_d, body, dpi, None);
            }
        }
    }

    let mut ctx = UiCtx {
        pm: &mut pm,
        tr: fonts,
        dpi,
        lang,
        hits: Vec::with_capacity(pin_hits.len() + 96),
        hovered: &ui.hovered_target,
        slider_track: None,
        ime_anchor: (SIDEBAR_MARGIN + 22.0, SIDEBAR_MARGIN + 132.0),
    };
    ctx.hit(
        LogicalRect::new(0.0, 0.0, logical_w, logical_h),
        WorldMapHitTarget::CanvasEmpty,
    );
    ctx.hits.extend(pin_hits);

    if visible_pins_count == 0
        && snap.pins.is_empty()
        && snap.target.is_none()
        && !ui.empty_guide_dismissed
    {
        let avail_w = (map_right - map_left).max(260.0);
        let card_w = (avail_w - 32.0).clamp(260.0, 440.0);
        let card_h = if card_w < 340.0 { 226.0 } else { 196.0 };
        let card_x = map_left + (avail_w - card_w) * 0.5;
        let card_y = (logical_h * 0.5 - card_h * 0.5).max(58.0);
        let card_rect = LogicalRect::new(card_x, card_y, card_w, card_h);
        ctx.hit(card_rect.clone(), WorldMapHitTarget::PanelBlocker);
        {
            let mut pm_mut = ctx.pm.as_mut();
            draw_double_bevel_sheet(
                &mut pm_mut,
                card_x * dpi,
                card_y * dpi,
                card_w * dpi,
                card_h * dpi,
                dpi,
            );
            draw_line(
                &mut pm_mut,
                (card_x + 12.0) * dpi,
                (card_y + 34.0) * dpi,
                (card_x + card_w - 12.0) * dpi,
                (card_y + 34.0) * dpi,
                1.0 * dpi,
                HAIRLINE_GOLD,
            );
        }
        let title_key = if snap.pin_source_mode == "browser_live" {
            "ui.wm.empty.title_live"
        } else {
            "ui.wm.empty.title_offline"
        };
        ctx.text_trunc(
            &tr(lang, title_key),
            card_x + 14.0,
            card_y + 10.0,
            card_w - 28.0,
            12.2,
            FontWeightRole::Bold,
            ANTIQUE_GOLD,
            TextAlign::Center,
        );
        let body_y = card_y + 44.0;
        let line_step = if card_w < 340.0 { 42.0 } else { 32.0 };
        for (idx, step_key) in [
            "ui.wm.empty.step_filter",
            "ui.wm.empty.step_sync",
            "ui.wm.empty.step_hotkeys",
        ]
        .iter()
        .enumerate()
        {
            let mut st = TextStyle::new(10.4 * dpi, FontWeightRole::Regular, PARCHMENT_INK)
                .with_line_height(14.5 * dpi);
            if lang == "zh-hans"
                && let Some(fam) = ctx.tr.sc_sans_family()
            {
                st = st.with_family(fam);
            }
            let mut pm_mut = ctx.pm.as_mut();
            let _ = ctx.tr.draw_text(
                &mut pm_mut,
                &tr(lang, step_key),
                (card_x + 16.0) * dpi,
                (body_y + idx as f32 * line_step) * dpi,
                Some((card_w - 32.0) * dpi),
                TextAlign::Left,
                Wrap::Word,
                Ellipsize::None,
                st,
                TextEffect::None,
            );
        }
        let btn_y = card_y + card_h - 38.0;
        let btn_gap = 10.0;
        let btn_w = ((card_w - 32.0 - btn_gap) * 0.5).max(100.0);
        ctx.pill_button(
            LogicalRect::new(card_x + 16.0, btn_y, btn_w, 26.0),
            &tr(lang, "ui.wm.empty.btn_routes"),
            true,
            Some(BRIGHT_GOLD),
            WorldMapHitTarget::ToggleRoutesDrawer,
            10.2,
        );
        ctx.pill_button(
            LogicalRect::new(card_x + 16.0 + btn_w + btn_gap, btn_y, btn_w, 26.0),
            &tr(lang, "ui.wm.empty.btn_dismiss"),
            false,
            Some(HAIRLINE_GOLD),
            WorldMapHitTarget::DismissEmptyGuide,
            10.2,
        );
    }

    // Layer 2: Dirty-keyed Collapsible Left HoYoLAB-style Pin Filter Sidebar.
    let sb_hash = hash_sidebar(snap, ui, logical_h, dpi_q, icon_gen, bank_icon_rev);
    let (sidebar_max_scroll_y, group_rail_max_scroll_y) = if let Some(ref cached) = wm_cache.sidebar_layer
        && cached.hash == sb_hash
    {
        wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
        blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
        ctx.hits.extend(cached.hits.iter().cloned());
        if ui.focused_input == Some(InputField::SearchPins) {
            ctx.ime_anchor = cached.ime_anchor;
        }
        (cached.max_scroll, cached.aux_max_scroll)
    } else {
        let (lw_sb, lh_sb, ox_l, oy_l) = if ui.sidebar_collapsed {
            (154.0, 42.0, SIDEBAR_MARGIN - 2.0, SIDEBAR_MARGIN - 2.0)
        } else {
            (
                SIDEBAR_W + 26.0,
                (logical_h - SIDEBAR_MARGIN * 2.0 + 4.0).max(204.0),
                SIDEBAR_MARGIN - 2.0,
                SIDEBAR_MARGIN - 2.0,
            )
        };
        let spw = (lw_sb * dpi).ceil().max(1.0) as u32;
        let sph = (lh_sb * dpi).ceil().max(1.0) as u32;
        if let Some(mut sb_pm) = reuse_layer_pixmap(&mut wm_cache.sidebar_layer, spw, sph) {
            let mut sb_ctx = UiCtx {
                pm: &mut sb_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(64),
                hovered: &ui.hovered_target,
                slider_track: None,
                ime_anchor: (SIDEBAR_MARGIN + 22.0, SIDEBAR_MARGIN + 132.0),
            };
            let (max_s, rail_s) = render_left_sidebar(
                &mut sb_ctx,
                snap,
                ui,
                logical_h,
                theme,
                bank,
                assets.is_some(),
                &mut missing,
                ox_l,
                oy_l,
            );
            let mut hits_win = sb_ctx.hits;
            for hr in &mut hits_win {
                hr.rect.x += ox_l;
                hr.rect.y += oy_l;
            }
            let ime_win = (sb_ctx.ime_anchor.0 + ox_l, sb_ctx.ime_anchor.1 + oy_l);
            let ox_px = (ox_l * dpi).round() as i32;
            let oy_px = (oy_l * dpi).round() as i32;
            blit_premul_over(ctx.pm, &sb_pm, ox_px, oy_px, 255);
            ctx.hits.extend(hits_win.iter().cloned());
            if ui.focused_input == Some(InputField::SearchPins) {
                ctx.ime_anchor = ime_win;
            }
            wm_cache.sidebar_layer = Some(CachedUiLayer {
                hash: sb_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: sb_pm,
                hits: hits_win,
                max_scroll: max_s,
                aux_max_scroll: rail_s,
                slider_track: None,
                ime_anchor: ime_win,
            });
            (max_s, rail_s)
        } else {
            render_left_sidebar(
                &mut ctx,
                snap,
                ui,
                logical_h,
                theme,
                bank,
                assets.is_some(),
                &mut missing,
                0.0,
                0.0,
            )
        }
    };

    // Layer 2b: Dirty-keyed outer Active-Categories Vertical Cart Rail with prominent `★` Focus Stars.
    let mut ar_h = DefaultHasher::new();
    snap.lang.hash(&mut ar_h);
    snap.viewed_map_id.hash(&mut ar_h);
    snap.focused_label_ids.hash(&mut ar_h);
    for g in &snap.groups {
        for it in &g.items {
            if it.selected && it.label_id > 0 {
                it.label_id.hash(&mut ar_h);
                it.name.hash(&mut ar_h);
            }
        }
    }
    ui.sidebar_collapsed.hash(&mut ar_h);
    (ui.active_rail_scroll_y.round() as i32).hash(&mut ar_h);
    (logical_h.round() as i32).hash(&mut ar_h);
    dpi_q.hash(&mut ar_h);
    icon_gen.hash(&mut ar_h);
    bank_icon_rev.hash(&mut ar_h);
    if let Some(ref ht) = ui.hovered_target
        && matches!(
            ht,
            WorldMapHitTarget::ToggleLabel(_) | WorldMapHitTarget::ToggleFocusLabel(_)
        )
    {
        ht.hash(&mut ar_h);
    }
    let ar_hash = ar_h.finish();
    let active_rail_max_scroll_y = if !has_active_rail {
        wm_cache.active_rail_layer = None;
        0.0
    } else if let Some(ref cached) = wm_cache.active_rail_layer
        && cached.hash == ar_hash
    {
        wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
        blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
        ctx.hits.extend(cached.hits.iter().cloned());
        cached.max_scroll
    } else {
        let rx_l = if ui.sidebar_collapsed {
            SIDEBAR_MARGIN - 2.0
        } else {
            SIDEBAR_MARGIN + SIDEBAR_W + 4.0
        };
        let ry_l = SIDEBAR_MARGIN + 50.0;
        let rw_l = ACTIVE_RAIL_W + 6.0;
        let rh_l = (logical_h - ry_l - 12.0).max(64.0);
        if let Some(mut ar_pm) = reuse_layer_pixmap(
            &mut wm_cache.active_rail_layer,
            (rw_l * dpi).ceil().max(1.0) as u32,
            (rh_l * dpi).ceil().max(1.0) as u32,
        ) {
            let mut ar_ctx = UiCtx {
                pm: &mut ar_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(24),
                hovered: &ui.hovered_target,
                slider_track: None,
                ime_anchor: ctx.ime_anchor,
            };
            let max_s = render_active_categories_rail(
                &mut ar_ctx,
                snap,
                ui,
                logical_h,
                bank,
                assets.is_some(),
                &mut missing,
                rx_l,
                ry_l,
            );
            let mut hits_win = ar_ctx.hits;
            for hr in &mut hits_win {
                hr.rect.x += rx_l;
                hr.rect.y += ry_l;
            }
            let ox_px = (rx_l * dpi).round() as i32;
            let oy_px = (ry_l * dpi).round() as i32;
            blit_premul_over(ctx.pm, &ar_pm, ox_px, oy_px, 255);
            ctx.hits.extend(hits_win.iter().cloned());
            wm_cache.active_rail_layer = Some(CachedUiLayer {
                hash: ar_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: ar_pm,
                hits: hits_win,
                max_scroll: max_s,
                aux_max_scroll: 0.0,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            });
            max_s
        } else {
            render_active_categories_rail(
                &mut ctx,
                snap,
                ui,
                logical_h,
                bank,
                assets.is_some(),
                &mut missing,
                0.0,
                0.0,
            )
        }
    };

    // Layer 3: Dirty-keyed Top-right floating pill cluster.
    let tp_hash = hash_top_pills(snap, ui, logical_w, dpi_q);
    if let Some(ref cached) = wm_cache.top_pills_layer
        && cached.hash == tp_hash
    {
        wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
        blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
        ctx.hits.extend(cached.hits.iter().cloned());
    } else {
        let ox_l = (logical_w - 532.0).max(0.0);
        let oy_l = 8.0;
        let tp_w = (logical_w - ox_l).max(64.0);
        let tp_h = 38.0;
        if let Some(mut tp_pm) = reuse_layer_pixmap(
            &mut wm_cache.top_pills_layer,
            (tp_w * dpi).ceil() as u32,
            (tp_h * dpi).ceil() as u32,
        ) {
            let mut tp_ctx = UiCtx {
                pm: &mut tp_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(8),
                hovered: &ui.hovered_target,
                slider_track: None,
                ime_anchor: ctx.ime_anchor,
            };
            render_top_right_pills(&mut tp_ctx, snap, ui, logical_w, ox_l, oy_l);
            let mut hits_win = tp_ctx.hits;
            for hr in &mut hits_win {
                hr.rect.x += ox_l;
                hr.rect.y += oy_l;
            }
            let ox_px = (ox_l * dpi).round() as i32;
            let oy_px = (oy_l * dpi).round() as i32;
            blit_premul_over(ctx.pm, &tp_pm, ox_px, oy_px, 255);
            ctx.hits.extend(hits_win.iter().cloned());
            wm_cache.top_pills_layer = Some(CachedUiLayer {
                hash: tp_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: tp_pm,
                hits: hits_win,
                max_scroll: 0.0,
                aux_max_scroll: 0.0,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            });
        } else {
            render_top_right_pills(&mut ctx, snap, ui, logical_w, 0.0, 0.0);
        }
    }

    // Layer 4: Dirty-keyed tight Floating Map Control strips (right edge, bottom dock, optional top banner)
    // — avoids allocating or alpha-blending an 8.3 MB full-screen transparent Pixmap every frame.
    let fc_hash = hash_floating_controls(
        snap,
        ui,
        &effective_floors,
        map_left,
        map_right,
        logical_w,
        logical_h,
        dpi_q,
    );
    if let Some((cached_hash, ref strips)) = wm_cache.floating_ctrl_strips
        && cached_hash == fc_hash
    {
        wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
        for strip in strips {
            blit_premul_over(ctx.pm, &strip.pixmap, strip.ox, strip.oy, 255);
            ctx.hits.extend(strip.hits.iter().cloned());
        }
    } else {
        let mut old_strips = wm_cache
            .floating_ctrl_strips
            .take()
            .map(|(_, s)| s)
            .unwrap_or_default();
        let mut take_strip_pm = |w: u32, h: u32| -> Option<Pixmap> {
            if let Some(pos) = old_strips
                .iter()
                .position(|l| l.pixmap.width() == w && l.pixmap.height() == h)
            {
                let mut pm = old_strips.swap_remove(pos).pixmap;
                pm.fill(Color::TRANSPARENT);
                return Some(pm);
            }
            Pixmap::new(w, h)
        };
        let mut strips: Vec<CachedUiLayer> = Vec::with_capacity(3);
        let right_edge = if drawer_open {
            (logical_w - DRAWER_W - DRAWER_MARGIN - 12.0).max(map_left + 80.0)
        } else {
            logical_w - 14.0
        };

        // Strip A: Right edge (zoom stack, reticle, dynamic floor elevator).
        let r_ox_l = (right_edge - 50.0).max(0.0);
        let r_oy_l = 48.0f32;
        let r_w = 56.0f32;
        let r_h = (logical_h - r_oy_l - 8.0).max(160.0);
        if let Some(mut r_pm) =
            take_strip_pm((r_w * dpi).ceil().max(1.0) as u32, (r_h * dpi).ceil().max(1.0) as u32)
        {
            let mut r_ctx = UiCtx {
                pm: &mut r_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(14),
                hovered: &ui.hovered_target,
                slider_track: None,
                ime_anchor: ctx.ime_anchor,
            };
            render_floating_right_controls(
                &mut r_ctx,
                snap,
                ui,
                &effective_floors,
                right_edge,
                logical_h,
                r_ox_l,
                r_oy_l,
            );
            let mut hits_win = r_ctx.hits;
            for hr in &mut hits_win {
                hr.rect.x += r_ox_l;
                hr.rect.y += r_oy_l;
            }
            let ox_px = (r_ox_l * dpi).round() as i32;
            let oy_px = (r_oy_l * dpi).round() as i32;
            blit_premul_over(ctx.pm, &r_pm, ox_px, oy_px, 255);
            ctx.hits.extend(hits_win.iter().cloned());
            strips.push(CachedUiLayer {
                hash: fc_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: r_pm,
                hits: hits_win,
                max_scroll: 0.0,
                aux_max_scroll: 0.0,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            });
        }

        // Strip B: Bottom map dock (Manual Dock, Recenter pill, Target Lock pill).
        let b_ox_l = (map_left - 4.0).max(0.0);
        let b_oy_l = (logical_h - 154.0).max(0.0);
        let b_w = (map_right - map_left + 8.0).max(64.0);
        let b_h = 112.0f32;
        if let Some(mut b_pm) =
            take_strip_pm((b_w * dpi).ceil().max(1.0) as u32, (b_h * dpi).ceil().max(1.0) as u32)
        {
            let mut b_ctx = UiCtx {
                pm: &mut b_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(10),
                hovered: &ui.hovered_target,
                slider_track: None,
                ime_anchor: ctx.ime_anchor,
            };
            render_floating_bottom_controls(
                &mut b_ctx,
                snap,
                ui,
                map_left,
                map_right,
                logical_h,
                b_ox_l,
                b_oy_l,
            );
            let mut hits_win = b_ctx.hits;
            for hr in &mut hits_win {
                hr.rect.x += b_ox_l;
                hr.rect.y += b_oy_l;
            }
            let ox_px = (b_ox_l * dpi).round() as i32;
            let oy_px = (b_oy_l * dpi).round() as i32;
            blit_premul_over(ctx.pm, &b_pm, ox_px, oy_px, 255);
            ctx.hits.extend(hits_win.iter().cloned());
            strips.push(CachedUiLayer {
                hash: fc_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: b_pm,
                hits: hits_win,
                max_scroll: 0.0,
                aux_max_scroll: 0.0,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            });
        }

        // Strip C: Optional top-center banner (Manual Pick banner OR Active Route bar).
        if ui.manual_pick_mode || snap.active_route_title.is_some() {
            let t_ox_l = (map_left - 4.0).max(0.0);
            let t_oy_l = 48.0f32;
            let t_w = (map_right - map_left + 8.0).max(64.0);
            let t_h = 44.0f32;
            if let Some(mut t_pm) =
                take_strip_pm((t_w * dpi).ceil().max(1.0) as u32, (t_h * dpi).ceil().max(1.0) as u32)
            {
                let mut t_ctx = UiCtx {
                    pm: &mut t_pm,
                    tr: ctx.tr,
                    dpi,
                    lang,
                    hits: Vec::with_capacity(8),
                    hovered: &ui.hovered_target,
                    slider_track: None,
                    ime_anchor: ctx.ime_anchor,
                };
                if ui.manual_pick_mode {
                    render_manual_pick_banner(&mut t_ctx, ui, map_left, map_right, t_ox_l, t_oy_l);
                } else {
                    render_active_route_bar(&mut t_ctx, snap, ui, map_left, map_right, t_ox_l, t_oy_l);
                }
                let mut hits_win = t_ctx.hits;
                for hr in &mut hits_win {
                    hr.rect.x += t_ox_l;
                    hr.rect.y += t_oy_l;
                }
                let ox_px = (t_ox_l * dpi).round() as i32;
                let oy_px = (t_oy_l * dpi).round() as i32;
                blit_premul_over(ctx.pm, &t_pm, ox_px, oy_px, 255);
                ctx.hits.extend(hits_win.iter().cloned());
                strips.push(CachedUiLayer {
                    hash: fc_hash,
                    ox: ox_px,
                    oy: oy_px,
                    pixmap: t_pm,
                    hits: hits_win,
                    max_scroll: 0.0,
                    aux_max_scroll: 0.0,
                    slider_track: None,
                    ime_anchor: (0.0, 0.0),
                });
            }
        }

        wm_cache.floating_ctrl_strips = Some((fc_hash, strips));
    }

    // Layer 4a: Micro-cached Zoom % badge (decoupled from heavy floating_ctrl_strips so smooth zoom
    // never redraws floor elevator / route bar / bottom dock).
    {
        let right_edge = if drawer_open {
            (logical_w - DRAWER_W - DRAWER_MARGIN - 12.0).max(map_left + 80.0)
        } else {
            logical_w - 14.0
        };
        let btn_w = 36.0;
        let zx = right_edge - btn_w;
        let zy = logical_h - 16.0 - 32.0 - 25.0;
        let zoom_pct_i = (2f64.powf(ui.camera.zoom) * 100.0).round() as i32;
        let mut zb_h = DefaultHasher::new();
        zoom_pct_i.hash(&mut zb_h);
        (zx.round() as i32).hash(&mut zb_h);
        (zy.round() as i32).hash(&mut zb_h);
        dpi_q.hash(&mut zb_h);
        let zb_hash = zb_h.finish();
        if let Some(ref cached) = wm_cache.zoom_badge_layer
            && cached.hash == zb_hash
        {
            blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
            ctx.hits.extend(cached.hits.iter().cloned());
        } else if let Some(mut z_pm) = reuse_layer_pixmap(
            &mut wm_cache.zoom_badge_layer,
            ((btn_w + 2.0) * dpi).ceil() as u32,
            (23.0 * dpi).ceil() as u32,
        ) {
            let mut z_ctx = UiCtx {
                pm: &mut z_pm,
                tr: ctx.tr,
                dpi,
                lang,
                hits: Vec::with_capacity(1),
                hovered: &None,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            };
            {
                let mut pm_mut = z_ctx.pm.as_mut();
                fill_rounded_rect(&mut pm_mut, 1.0 * dpi, 1.0 * dpi, btn_w * dpi, 21.0 * dpi, 10.5 * dpi, OBS_SURFACE_HEAD);
                stroke_rounded_rect(&mut pm_mut, [1.0 * dpi, 1.0 * dpi, btn_w * dpi, 21.0 * dpi], 10.5 * dpi, 0.9 * dpi, HAIRLINE_GOLD);
            }
            let zlbl = format!("{zoom_pct_i}%");
            z_ctx.text_trunc(&zlbl, 3.0, 5.0, btn_w - 4.0, 9.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Center);
            let mut z_hits = vec![WorldMapHitRegion {
                rect: LogicalRect::new(zx, zy, btn_w, 21.0),
                target: WorldMapHitTarget::PanelBlocker,
            }];
            let ox_px = ((zx - 1.0) * dpi).round() as i32;
            let oy_px = ((zy - 1.0) * dpi).round() as i32;
            blit_premul_over(ctx.pm, &z_pm, ox_px, oy_px, 255);
            ctx.hits.append(&mut z_hits);
            wm_cache.zoom_badge_layer = Some(CachedUiLayer {
                hash: zb_hash,
                ox: ox_px,
                oy: oy_px,
                pixmap: z_pm,
                hits: vec![WorldMapHitRegion {
                    rect: LogicalRect::new(zx, zy, btn_w, 21.0),
                    target: WorldMapHitTarget::PanelBlocker,
                }],
                max_scroll: 0.0,
                aux_max_scroll: 0.0,
                slider_track: None,
                ime_anchor: (0.0, 0.0),
            });
        }
    }

    // Layer 4b: Bottom-left Telemetry pill (cached & reused during active drag -> 0 ms text shaping).
    if map_right - map_left >= 220.0 {
        let is_loading = snap.catalog_loading || ui.assets_loading;
        let tel_w = (map_right - map_left - 62.0).clamp(150.0, 360.0);
        let tel_x = map_left;
        let tel_y = logical_h - 42.0;
        let mut tel_h = DefaultHasher::new();
        snap.lang.hash(&mut tel_h);
        snap.engine_active.hash(&mut tel_h);
        is_loading.hash(&mut tel_h);
        visible_pins_count.hash(&mut tel_h);
        (eff_cam.center_wy.round() as i32).hash(&mut tel_h);
        (eff_cam.center_wx.round() as i32).hash(&mut tel_h);
        ((ui.last_paint_ms * 2.0).round() as i32).hash(&mut tel_h);
        (tel_w.round() as i32).hash(&mut tel_h);
        (tel_x.round() as i32).hash(&mut tel_h);
        (tel_y.round() as i32).hash(&mut tel_h);
        dpi_q.hash(&mut tel_h);
        let tel_hash = tel_h.finish();

        let tel_fresh = ui.player_gliding
            && wm_cache
                .telemetry_last_drawn
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(200));
        if let Some(ref cached) = wm_cache.telemetry_layer
            && (cached.hash == tel_hash || ui.dragging || tel_fresh)
        {
            wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
            blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
            ctx.hits.extend(cached.hits.iter().cloned());
        } else {
            let ox_l = tel_x - 2.0;
            let oy_l = tel_y - 2.0;
            let tw_px = ((tel_w + 4.0) * dpi).ceil().max(1.0) as u32;
            let th_px = (30.0 * dpi).ceil().max(1.0) as u32;
            if let Some(mut tel_pm) = reuse_layer_pixmap(&mut wm_cache.telemetry_layer, tw_px, th_px) {
                let mut tel_ctx = UiCtx {
                    pm: &mut tel_pm,
                    tr: ctx.tr,
                    dpi,
                    lang,
                    hits: Vec::new(),
                    hovered: &ui.hovered_target,
                    slider_track: None,
                    ime_anchor: ctx.ime_anchor,
                };
                render_telemetry_pill(
                    &mut tel_ctx,
                    snap,
                    ui,
                    &eff_cam,
                    2.0,
                    2.0,
                    tel_w,
                    visible_pins_count,
                    is_loading,
                );
                let ox_px = (ox_l * dpi).round() as i32;
                let oy_px = (oy_l * dpi).round() as i32;
                let tel_hit = vec![WorldMapHitRegion {
                    rect: LogicalRect::new(tel_x, tel_y, tel_w, 26.0),
                    target: WorldMapHitTarget::PanelBlocker,
                }];
                blit_premul_over(ctx.pm, &tel_pm, ox_px, oy_px, 255);
                ctx.hits.extend(tel_hit.iter().cloned());
                wm_cache.telemetry_layer = Some(CachedUiLayer {
                    hash: tel_hash,
                    ox: ox_px,
                    oy: oy_px,
                    pixmap: tel_pm,
                    hits: tel_hit,
                    max_scroll: 0.0,
                    aux_max_scroll: 0.0,
                    slider_track: None,
                    ime_anchor: (0.0, 0.0),
                });
                wm_cache.telemetry_last_drawn = Some(Instant::now());
            }
        }
    }

    // Layer 5: Dirty-keyed mutually exclusive Right Slide-Over Drawer (PinDetail OR 3-tab Settings).
    let mut drawer_max_scroll_y = 0.0f32;
    if !matches!(ui.right_drawer, RightDrawerMode::None) {
        let rd_hash = hash_right_drawer(snap, ui, logical_w, logical_h, dpi_q, icon_gen, bank_icon_rev);
        let dx = (logical_w - DRAWER_W - DRAWER_MARGIN).max(SIDEBAR_MARGIN);
        let dh = (logical_h - DRAWER_TOP - DRAWER_MARGIN).max(200.0);
        if let Some(ref cached) = wm_cache.right_drawer_layer
            && cached.hash == rd_hash
        {
            wm_cache.ui_cache_hits = wm_cache.ui_cache_hits.saturating_add(1);
            blit_premul_over(ctx.pm, &cached.pixmap, cached.ox, cached.oy, 255);
            ctx.hits.extend(cached.hits.iter().cloned());
            if cached.slider_track.is_some() {
                ctx.slider_track = cached.slider_track;
            }
            if matches!(
                ui.focused_input,
                Some(
                    InputField::DiagNote
                        | InputField::RouteSearch
                        | InputField::RouteSectionSearch
                        | InputField::RouteShareUrl
                )
            ) {
                ctx.ime_anchor = cached.ime_anchor;
            }
            drawer_max_scroll_y = cached.max_scroll;
        } else {
            let ox_l = dx - 2.0;
            let oy_l = DRAWER_TOP - 2.0;
            let rw = DRAWER_W + 4.0;
            let rh = dh + 4.0;
            if let Some(mut rd_pm) = reuse_layer_pixmap(
                &mut wm_cache.right_drawer_layer,
                (rw * dpi).ceil() as u32,
                (rh * dpi).ceil() as u32,
            ) {
                let mut rd_ctx = UiCtx {
                    pm: &mut rd_pm,
                    tr: ctx.tr,
                    dpi,
                    lang,
                    hits: Vec::with_capacity(64),
                    hovered: &ui.hovered_target,
                    slider_track: None,
                    ime_anchor: ctx.ime_anchor,
                };
                let max_s = match &ui.right_drawer {
                    RightDrawerMode::PinDetail(_) => render_pin_drawer(
                        &mut rd_ctx,
                        snap,
                        ui,
                        2.0,
                        2.0,
                        DRAWER_W,
                        dh,
                        wm_cache,
                        bank,
                        assets.is_some(),
                        &mut missing,
                    ),
                    RightDrawerMode::RouteSections => render_route_sections_drawer(
                        &mut rd_ctx,
                        snap,
                        ui,
                        2.0,
                        2.0,
                        DRAWER_W,
                        dh,
                        &mut wm_cache.drawer_sub_pixmap,
                    ),
                    RightDrawerMode::Routes(tab) => render_routes_drawer(
                        &mut rd_ctx,
                        snap,
                        ui,
                        *tab,
                        2.0,
                        2.0,
                        DRAWER_W,
                        dh,
                        &mut wm_cache.drawer_sub_pixmap,
                    ),
                    RightDrawerMode::Settings(tab) => render_settings_drawer(
                        &mut rd_ctx,
                        snap,
                        ui,
                        *tab,
                        2.0,
                        2.0,
                        DRAWER_W,
                        dh,
                        &mut wm_cache.drawer_sub_pixmap,
                    ),
                    RightDrawerMode::None => 0.0,
                };
                let mut hits_win = rd_ctx.hits;
                for hr in &mut hits_win {
                    hr.rect.x += ox_l;
                    hr.rect.y += oy_l;
                }
                let slider_win = rd_ctx.slider_track.map(|(sx, sw)| (sx + ox_l, sw));
                let ime_win = (rd_ctx.ime_anchor.0 + ox_l, rd_ctx.ime_anchor.1 + oy_l);
                let ox_px = (ox_l * dpi).round() as i32;
                let oy_px = (oy_l * dpi).round() as i32;
                blit_premul_over(ctx.pm, &rd_pm, ox_px, oy_px, 255);
                ctx.hits.extend(hits_win.iter().cloned());
                if slider_win.is_some() {
                    ctx.slider_track = slider_win;
                }
                if matches!(
                    ui.focused_input,
                    Some(
                        InputField::DiagNote
                            | InputField::RouteSearch
                            | InputField::RouteSectionSearch
                            | InputField::RouteShareUrl
                    )
                ) {
                    ctx.ime_anchor = ime_win;
                }
                wm_cache.right_drawer_layer = Some(CachedUiLayer {
                    hash: rd_hash,
                    ox: ox_px,
                    oy: oy_px,
                    pixmap: rd_pm,
                    hits: hits_win,
                    max_scroll: max_s,
                    aux_max_scroll: 0.0,
                    slider_track: slider_win,
                    ime_anchor: ime_win,
                });
                drawer_max_scroll_y = max_s;
            }
        }
    } else {
        wm_cache.right_drawer_layer = None;
        wm_cache.drawer_sub_pixmap = None;
    }

    // Layer 5b: Region Switcher Popup, Language Menu, Route Reset Dropdown, Hover Tooltips, Context Menu, Toast.
    if ui.region_picker_open && !ui.sidebar_collapsed {
        render_region_picker_popup(&mut ctx, snap, logical_h);
    }
    if ui.lang_menu_open {
        render_language_menu_popup(&mut ctx, snap, logical_w);
    }
    if ui.route_reset_menu_open && snap.active_route_title.is_some() && snap.route_section_count > 1 {
        render_route_reset_menu(&mut ctx, snap, map_left, map_right);
    }
    if !ui.dragging
        && ui.context_menu.is_none()
        && !ui.region_picker_open
        && !ui.lang_menu_open
        && !ui.route_reset_menu_open
    {
        if let Some((hpin, hsx, hsy)) = hovered_pin_info {
            render_pin_hover_tooltip(&mut ctx, snap, hpin, hsx / dpi, hsy / dpi, logical_w);
        } else {
            render_control_hover_tooltip(&mut ctx, snap, ui, logical_w, logical_h);
        }
    }
    if let Some(ref cm) = ui.context_menu {
        render_map_context_menu(&mut ctx, snap, ui, cm, logical_w, logical_h);
    }
    if let Some(toast) = ui.active_toast() {
        let top_y = if ui.manual_pick_mode || snap.active_route_title.is_some() {
            94.0
        } else {
            54.0
        };
        render_inline_toast(&mut ctx, &toast.text, toast.accent, map_left, map_right, top_y);
    }

    // Layer 6: Outer double antique-gold filigree border + corner L-brackets.
    {
        let mut pm_mut = ctx.pm.as_mut();
        draw_filigree_frame(&mut pm_mut, pw as f32, ph as f32, dpi);
    }

    let hits = ctx.hits;
    let slider_track_logical = ctx.slider_track;
    let ime_anchor_logical = ctx.ime_anchor;
    if can_save_static && static_scene_clear_rect_now.is_some() {
        wm_cache.static_scene_key = static_scene_key_now;
        wm_cache.static_scene_clear_rect = static_scene_clear_rect_now;
        wm_cache.static_scene_vis_count = visible_pins_count;
        wm_cache.static_scene_max_scrolls = (
            sidebar_max_scroll_y,
            group_rail_max_scroll_y,
            active_rail_max_scroll_y,
            drawer_max_scroll_y,
        );
        wm_cache.static_scene_slider = slider_track_logical;
        wm_cache.static_scene_ime = ime_anchor_logical;
        if let Some((pmid, npx, npy, ncam, nbody)) = player_draw_pose {
            let rad = (44.0 * dpi).ceil();
            let x0 = (npx - rad).floor().clamp(0.0, pw as f32) as u32;
            let y0 = (npy - rad).floor().clamp(0.0, ph as f32) as u32;
            let x1 = (npx + rad).ceil().clamp(0.0, pw as f32) as u32;
            let y1 = (npy + rad).ceil().clamp(0.0, ph as f32) as u32;
            wm_cache.prev_player_dirty_rect =
                Some((x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)));
            wm_cache.last_player_pose_drawn = Some((
                pmid,
                npx.round() as i32,
                npy.round() as i32,
                ncam.round() as i32,
                nbody.round() as i32,
            ));
        } else {
            wm_cache.prev_player_dirty_rect = None;
            wm_cache.last_player_pose_drawn = None;
        }
    } else {
        wm_cache.static_scene_key = None;
        wm_cache.prev_player_dirty_rect = None;
        wm_cache.last_player_pose_drawn = None;
    }
    let paint_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(WorldMapRenderOutput {
        pixmap: pm,
        hits,
        visible_pins: visible_pins_count,
        visible_pins_screen,
        hits_preserved: false,
        vis_pins_skipped,
        dirty_rect_px: None,
        sidebar_max_scroll_y,
        group_rail_max_scroll_y,
        active_rail_max_scroll_y,
        drawer_max_scroll_y,
        slider_track_logical,
        ime_anchor_logical,
        paint_ms,
        has_missing_tiles: wm_cache
            .tile_canvas
            .as_ref()
            .is_some_and(|tc| tc.has_missing_tiles),
    })
}

fn draw_subtle_map_grid(pm: &mut Pixmap, cam: &ViewportCamera) {
    let step = if cam.zoom >= 0.0 {
        256.0
    } else if cam.zoom >= -1.5 {
        512.0
    } else {
        1024.0
    };
    let (x0, x1, y0, y1) = cam.world_bounds();
    let gx0 = (x0 / step).floor() as i64;
    let gx1 = (x1 / step).ceil() as i64;
    let gy0 = (y0 / step).floor() as i64;
    let gy1 = (y1 / step).ceil() as i64;
    if (gx1 - gx0) > 64 || (gy1 - gy0) > 64 {
        return;
    }
    let mut pm_mut = pm.as_mut();
    for gx in gx0..=gx1 {
        let (sx, _) = cam.world_to_px(gx as f64 * step, cam.center_wy);
        draw_line(&mut pm_mut, sx, 0.0, sx, cam.height as f32, 0.6, [0xD3, 0xBC, 0x8E, 0x18]);
    }
    for gy in gy0..=gy1 {
        let (_, sy) = cam.world_to_px(cam.center_wx, gy as f64 * step);
        draw_line(&mut pm_mut, 0.0, sy, cam.width as f32, sy, 0.6, [0xD3, 0xBC, 0x8E, 0x18]);
    }
}

fn draw_hint_beacon(pm: &mut Pixmap, cam: &ViewportCamera, hint: &RadarTargetHint, radius: f32) {
    let (tx, ty) = cam.world_to_px(hint.lng, hint.lat);
    if tx < 0.0 || tx > cam.width as f32 || ty < 0.0 || ty > cam.height as f32 {
        return;
    }
    let accent = hint.accent.unwrap_or(DEFAULT_RADAR_ROUTE_COLOR);
    draw_target_beacon_ring(pm, tx, ty, radius * cam.dpi_scale, accent, cam.dpi_scale, None);
    if let Some(core) = PathBuilder::from_circle(tx, ty, 3.8 * cam.dpi_scale) {
        let mut cp = Paint {
            anti_alias: true,
            ..Default::default()
        };
        cp.set_color_rgba8(255, 255, 255, 245);
        pm.fill_path(&core, &cp, FillRule::Winding, Transform::identity(), None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_category_icon_or_monogram(
    c: &mut UiCtx<'_>,
    map_id: i32,
    label_id: u32,
    name: &str,
    cx: f32,
    cy: f32,
    size: f32,
    selected: bool,
    bank: &Mutex<DecodedAssetBank>,
    has_assets: bool,
    missing: &mut Option<MissingAssetCallbacks<'_>>,
) {
    let d = c.dpi;
    let r = size * 0.5;
    let icon_pm = if has_assets && label_id > 0 {
        let key = IconKey::Label(map_id, label_id as i32);
        let cached = {
            let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
            b.icons.get(&key)
        };
        if cached.is_none()
            && let Some(m) = missing
        {
            (m.on_missing_icon)(key);
        }
        cached
    } else {
        None
    };

    {
        let mut pm_mut = c.pm.as_mut();
        draw_circle(
            &mut pm_mut,
            cx * d,
            cy * d,
            r * d,
            if selected {
                [0x2F, 0x35, 0x46, 0xFF]
            } else {
                OBS_SURFACE_SOLID
            },
        );
        stroke_circle(
            &mut pm_mut,
            cx * d,
            cy * d,
            r * d,
            1.0 * d,
            if selected { BRIGHT_GOLD } else { HAIRLINE_GOLD },
        );
    }

    if let Some(ipm) = icon_pm {
        let target_px = (size - 4.0) * d;
        let iw = ipm.width().max(1) as f32;
        let ih = ipm.height().max(1) as f32;
        let sc = (target_px / iw).min(target_px / ih);
        let dw = iw * sc;
        let dh = ih * sc;
        let paint = PixmapPaint {
            opacity: 1.0,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        let tf = Transform::from_scale(sc, sc).post_translate(cx * d - dw * 0.5, cy * d - dh * 0.5);
        c.pm.draw_pixmap(0, 0, (*ipm).as_ref(), &paint, tf, None);
    } else {
        let initial: String = name
            .chars()
            .find(|ch| ch.is_alphanumeric())
            .map(|ch| ch.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_owned());
        c.text_trunc(
            &initial,
            cx - r,
            cy - (size * 0.28),
            size,
            (size * 0.42).clamp(10.0, 14.0),
            FontWeightRole::Bold,
            if selected { BRIGHT_GOLD } else { ANTIQUE_GOLD },
            TextAlign::Center,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_left_sidebar(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_h: f32,
    theme: &mut ThemeAssets,
    bank: &Mutex<DecodedAssetBank>,
    has_assets: bool,
    missing: &mut Option<MissingAssetCallbacks<'_>>,
    ox_l: f32,
    oy_l: f32,
) -> (f32, f32) {
    let d = c.dpi;
    let lang = c.lang;
    let selected_total: usize = snap
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .filter(|it| it.selected)
        .count();

    if ui.sidebar_collapsed {
        let pill = LogicalRect::new(SIDEBAR_MARGIN - ox_l, SIDEBAR_MARGIN - oy_l, 146.0, 34.0);
        let target = WorldMapHitTarget::ToggleSidebar;
        let hov = c.is_hovered(&target);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                pill.x * d,
                pill.y * d,
                pill.w * d,
                pill.h * d,
                17.0 * d,
                if hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_HEAD },
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [pill.x * d, pill.y * d, pill.w * d, pill.h * d],
                17.0 * d,
                1.1 * d,
                if hov { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG },
            );
        }
        if let Some(emblem) = theme.emblem_for_size((22.0 * d).round().max(16.0) as u32) {
            let paint = PixmapPaint {
                opacity: 1.0,
                quality: FilterQuality::Bilinear,
                ..PixmapPaint::default()
            };
            c.pm.draw_pixmap(
                ((pill.x + 7.0) * d).round() as i32,
                ((pill.y + 6.0) * d).round() as i32,
                emblem.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        }
        let lbl = tr_fmt(
            lang,
            "ui.wm.sidebar.expand",
            &[("count", &selected_total.to_string())],
        );
        c.text_trunc(
            &lbl,
            pill.x + 34.0,
            pill.y + 9.0,
            88.0,
            11.0,
            FontWeightRole::Semibold,
            PARCHMENT_INK,
            TextAlign::Left,
        );
        c.text_trunc(
            "▶",
            pill.x + pill.w - 22.0,
            pill.y + 9.0,
            16.0,
            10.5,
            FontWeightRole::Bold,
            ANTIQUE_GOLD,
            TextAlign::Center,
        );
        c.hit(pill, target);
        return (0.0, 0.0);
    }

    let sx = SIDEBAR_MARGIN - ox_l;
    let sy = SIDEBAR_MARGIN - oy_l;
    let sw = SIDEBAR_W;
    let sh = (logical_h - SIDEBAR_MARGIN * 2.0).max(200.0);
    let inner_x = sx + 12.0;
    let inner_w = sw - 24.0;

    // Panel backdrop + Rosette watermark + blocker hit region.
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, sx * d, sy * d, sw * d, sh * d, 10.0 * d, OBS_SURFACE_HEAD);
        draw_rosette_watermark(&mut pm_mut, (sx + sw * 0.5) * d, (sy + sh * 0.55) * d, 118.0 * d, d);
        draw_double_bevel_sheet(&mut pm_mut, sx * d, sy * d, sw * d, sh * d, d);
    }
    c.hit(LogicalRect::new(sx, sy, sw, sh), WorldMapHitTarget::PanelBlocker);

    // Attached collapse tab on right edge near top (matches HoYoLAB `<` arrow above cart rail).
    let tab_rect = LogicalRect::new(sx + sw - 1.0, sy + 12.0, 22.0, 34.0);
    let tab_target = WorldMapHitTarget::ToggleSidebar;
    let tab_hov = c.is_hovered(&tab_target);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            tab_rect.x * d,
            tab_rect.y * d,
            tab_rect.w * d,
            tab_rect.h * d,
            8.0 * d,
            if tab_hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_HEAD },
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [tab_rect.x * d, tab_rect.y * d, tab_rect.w * d, tab_rect.h * d],
            8.0 * d,
            1.0 * d,
            if tab_hov { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG },
        );
    }
    c.text_trunc(
        "◀",
        tab_rect.x,
        tab_rect.y + 9.0,
        tab_rect.w,
        10.0,
        FontWeightRole::Bold,
        ANTIQUE_GOLD,
        TextAlign::Center,
    );
    c.hit(tab_rect, tab_target);

    // Header: HoYoLAB-style Region Switcher (`[emblem] Liyue [⇄ Chuyển]`, collected/total, version).
    if let Some(emblem) = theme.emblem_for_size((28.0 * d).round().max(16.0) as u32) {
        let paint = PixmapPaint {
            opacity: 1.0,
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        c.pm.draw_pixmap(
            (inner_x * d).round() as i32,
            ((sy + 11.0) * d).round() as i32,
            emblem.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
    }
    let reg_label = if snap.current_region_label.is_empty() {
        snap.current_map_name.as_str()
    } else {
        snap.current_region_label.as_str()
    };
    let reg_name_w = (reg_label.chars().count() as f32 * 8.2).clamp(48.0, 126.0);
    c.text_trunc(
        reg_label,
        inner_x + 34.0,
        sy + 11.0,
        reg_name_w,
        13.5,
        FontWeightRole::Semibold,
        BRIGHT_GOLD,
        TextAlign::Left,
    );
    let sw_lbl = format!("⇄ {}", tr(lang, "ui.wm.region.switch_btn"));
    let sw_w = (22.0 + sw_lbl.chars().count() as f32 * 5.8).clamp(68.0, 96.0);
    let sw_x = (inner_x + 38.0 + reg_name_w).min(sx + sw - 12.0 - sw_w);
    c.pill_button(
        LogicalRect::new(sw_x, sy + 9.0, sw_w, 21.0),
        &sw_lbl,
        ui.region_picker_open,
        Some(if ui.region_picker_open {
            BRIGHT_GOLD
        } else {
            HAIRLINE_GOLD_STRONG
        }),
        WorldMapHitTarget::ToggleRegionPicker,
        9.6,
    );

    let ver_str = format!("v{}", snap.version.trim_start_matches(['v', 'V']));
    let ver_rect = LogicalRect::new(sx + sw - 12.0 - 54.0, sy + 32.0, 54.0, 16.0);
    let ver_tgt = WorldMapHitTarget::CheckAppUpdate;
    let ver_hov = c.is_hovered(&ver_tgt);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            ver_rect.x * d,
            ver_rect.y * d,
            ver_rect.w * d,
            ver_rect.h * d,
            8.0 * d,
            if snap.app_update_available {
                [0x1A, 0x35, 0x26, 0xF0]
            } else if ver_hov {
                OBS_SURFACE_HOVER
            } else {
                OBS_SURFACE_INSET
            },
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [ver_rect.x * d, ver_rect.y * d, ver_rect.w * d, ver_rect.h * d],
            8.0 * d,
            0.8 * d,
            if snap.app_update_available {
                EMERALD_ACTIVE
            } else if ver_hov {
                HAIRLINE_GOLD_STRONG
            } else {
                HAIRLINE_GOLD
            },
        );
    }
    let ver_disp = if snap.app_update_available {
        format!("{ver_str} ↑")
    } else {
        ver_str
    };
    c.text_trunc(
        &ver_disp,
        ver_rect.x + 2.0,
        ver_rect.y + 1.5,
        ver_rect.w - 4.0,
        8.6,
        FontWeightRole::Semibold,
        if snap.app_update_available {
            EMERALD_ACTIVE
        } else {
            ANTIQUE_GOLD
        },
        TextAlign::Center,
    );
    c.hit(ver_rect, ver_tgt);
    let sub_line = if snap.region_total > 0 {
        let pct = ((snap.region_collected as f64 / snap.region_total as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32;
        tr_fmt(
            lang,
            "ui.wm.region.progress",
            &[
                ("pct", &pct.to_string()),
                ("done", &snap.region_collected.to_string()),
                ("total", &snap.region_total.to_string()),
            ],
        )
    } else if selected_total > 0 {
        tr_fmt(
            lang,
            "ui.cc.pins.selected_count",
            &[("count", &selected_total.to_string())],
        )
    } else {
        tr(lang, "ui.wm.region.hint_all")
    };
    c.text_trunc(
        &sub_line,
        inner_x + 34.0,
        sy + 32.0,
        inner_w - 94.0,
        9.4,
        FontWeightRole::Regular,
        if selected_total > 0 { PARCHMENT_SECONDARY } else { MUTED_INK },
        TextAlign::Left,
    );

    // Recessed search input box (`Ctrl+F`) directly below region switcher header.
    let search_y = sy + 54.0;
    let search_rect = LogicalRect::new(inner_x, search_y, inner_w, 30.0);
    let search_focused = ui.focused_input == Some(InputField::SearchPins);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            search_rect.x * d,
            search_rect.y * d,
            search_rect.w * d,
            search_rect.h * d,
            8.0 * d,
            OBS_SURFACE_INSET,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [
                search_rect.x * d,
                search_rect.y * d,
                search_rect.w * d,
                search_rect.h * d,
            ],
            8.0 * d,
            1.1 * d,
            if search_focused {
                BRIGHT_GOLD
            } else {
                HAIRLINE_GOLD
            },
        );
    }
    let eff = ui.effective_search_text();
    if eff.is_empty() && !search_focused {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.search_placeholder"),
            search_rect.x + 10.0,
            search_rect.y + 8.0,
            search_rect.w - 36.0,
            11.0,
            FontWeightRole::Regular,
            MUTED_INK,
            TextAlign::Left,
        );
    } else {
        if search_focused && ui.input_select_all && !ui.search_query.is_empty() {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                (search_rect.x + 8.0) * d,
                (search_rect.y + 6.0) * d,
                (search_rect.w - 40.0) * d,
                18.0 * d,
                3.0 * d,
                [0x38, 0xBD, 0xF8, 0x55],
            );
        }
        let disp = format_input_display(
            &ui.search_query,
            if search_focused { ui.ime_composition.as_str() } else { "" },
            search_focused,
            ui.input_caret,
            34,
        );
        c.text_trunc(
            &disp,
            search_rect.x + 10.0,
            search_rect.y + 8.0,
            search_rect.w - 36.0,
            11.2,
            FontWeightRole::Regular,
            PARCHMENT_INK,
            TextAlign::Left,
        );
        if search_focused && !ui.ime_composition.is_empty() {
            let mut pm_mut = c.pm.as_mut();
            draw_line(
                &mut pm_mut,
                (search_rect.x + 10.0) * d,
                (search_rect.y + 24.0) * d,
                (search_rect.x + 110.0).min(search_rect.x + search_rect.w - 32.0) * d,
                (search_rect.y + 24.0) * d,
                1.2 * d,
                BRIGHT_GOLD,
            );
        }
    }
    if search_focused {
        c.ime_anchor = (search_rect.x + 10.0, search_rect.y + 26.0);
    }
    c.hit(
        LogicalRect::new(
            search_rect.x,
            search_rect.y,
            search_rect.w - 28.0,
            search_rect.h,
        ),
        WorldMapHitTarget::FocusSearch,
    );
    if !eff.is_empty() {
        let clr = LogicalRect::new(search_rect.x + search_rect.w - 26.0, search_rect.y + 4.0, 22.0, 22.0);
        c.text_trunc("×", clr.x, clr.y + 2.0, clr.w, 13.0, FontWeightRole::Bold, MUTED_INK, TextAlign::Center);
        c.hit(clr, WorldMapHitTarget::ClearSearch);
    }

    // Quick filter chips row.
    let chip_y = search_y + 36.0;
    let cw_sel = 78.0;
    let cw_clr = 58.0;
    let cw_mrk = 98.0;
    let cw_pre = (inner_w - cw_sel - cw_clr - cw_mrk - 12.0).max(58.0);
    c.chip(
        LogicalRect::new(inner_x, chip_y, cw_sel, 22.0),
        &tr(lang, "ui.cc.pins.selected_only"),
        ui.selected_only,
        WorldMapHitTarget::ToggleSelectedOnly,
        10.0,
    );
    c.chip(
        LogicalRect::new(inner_x + cw_sel + 4.0, chip_y, cw_clr, 22.0),
        &tr(lang, "ui.cc.pins.clear_all"),
        false,
        WorldMapHitTarget::ClearFilters,
        10.0,
    );
    c.chip(
        LogicalRect::new(inner_x + cw_sel + cw_clr + 8.0, chip_y, cw_mrk, 22.0),
        &tr(lang, "ui.cc.pins.show_marked"),
        snap.show_marked,
        WorldMapHitTarget::ToggleShowMarked,
        10.0,
    );
    c.chip(
        LogicalRect::new(inner_x + cw_sel + cw_clr + cw_mrk + 12.0, chip_y, cw_pre, 22.0),
        &tr(lang, "ui.cc.pins.save_preset"),
        false,
        WorldMapHitTarget::SavePreset,
        10.0,
    );

    let mut list_y = chip_y + 28.0;
    if snap.pin_source_mode == "browser_live" {
        let src_name = web_provider_display_name(lang, &snap.active_web_provider);
        let is_foreign = !snap.active_web_provider.is_empty()
            && !matches!(snap.active_web_provider.as_str(), "hoyolab" | "miyoushe");
        let is_override = snap.web_filter_overridden;
        let bar_h = if is_override { 24.0 } else { 20.0 };
        let notice_rect = LogicalRect::new(inner_x, list_y, inner_w, bar_h);
        let (bg, border, accent) = if is_override {
            (
                [0x3D, 0x22, 0x16, 0xEB],
                [0xF5, 0x9E, 0x0B, 0xA8],
                AMBER_STANDBY,
            )
        } else {
            (
                [0x19, 0x2F, 0x3A, 0xEB],
                [0x7E, 0xE8, 0xFF, 0x70],
                TELEMETRY_CYAN,
            )
        };
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                notice_rect.x * d,
                notice_rect.y * d,
                notice_rect.w * d,
                notice_rect.h * d,
                6.0 * d,
                bg,
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [
                    notice_rect.x * d,
                    notice_rect.y * d,
                    notice_rect.w * d,
                    notice_rect.h * d,
                ],
                6.0 * d,
                0.9 * d,
                border,
            );
            draw_four_point_star(
                &mut pm_mut,
                (notice_rect.x + 10.0) * d,
                (notice_rect.y + bar_h * 0.5) * d,
                3.0 * d,
                accent,
            );
        }
        let msg = if is_override && is_foreign {
            tr(lang, "ui.wm.browser_live_foreign").replace("{source}", src_name)
        } else if is_override {
            tr(lang, "ui.wm.browser_live_override").replace("{source}", src_name)
        } else if !snap.active_web_provider.is_empty() {
            tr(lang, "ui.wm.browser_live_source").replace("{source}", src_name)
        } else {
            tr(lang, "ui.wm.browser_live_notice")
        };
        let sync_lbl = if is_override {
            tr(lang, "ui.wm.btn.sync_from_web")
        } else {
            String::new()
        };
        let btn_w = if is_override {
            (c.measure_label_w(&sync_lbl, 8.8) + 14.0).clamp(58.0, 92.0)
        } else {
            0.0
        };
        c.text_trunc(
            &msg,
            notice_rect.x + 18.0,
            notice_rect.y + if is_override { 5.0 } else { 3.5 },
            (notice_rect.w - 24.0 - if is_override { btn_w + 6.0 } else { 0.0 }).max(40.0),
            9.2,
            FontWeightRole::Semibold,
            accent,
            TextAlign::Left,
        );
        if is_override {
            c.pill_button(
                LogicalRect::new(
                    notice_rect.x + notice_rect.w - btn_w - 3.0,
                    notice_rect.y + 3.0,
                    btn_w,
                    bar_h - 6.0,
                ),
                &sync_lbl,
                false,
                Some(AMBER_STANDBY),
                WorldMapHitTarget::SyncFiltersFromWeb,
                8.8,
            );
        }
        list_y += bar_h + 4.0;
    }
    if !snap.presets.is_empty() {
        let mut px = inner_x;
        for name in snap.presets.iter().take(4) {
            let pw = 76.0;
            if px + pw > inner_x + inner_w + 1.0 {
                break;
            }
            let chip_rect = LogicalRect::new(px, list_y, pw, 20.0);
            let del_rect = LogicalRect::new(px + pw - 16.0, list_y + 1.0, 15.0, 18.0);
            let apply_tgt = WorldMapHitTarget::ApplyPreset(name.clone());
            let del_tgt = WorldMapHitTarget::DeletePreset(name.clone());
            let chip_hov = c.is_hovered(&apply_tgt);
            let del_hov = c.is_hovered(&del_tgt);
            {
                let mut pm_mut = c.pm.as_mut();
                fill_rounded_rect(
                    &mut pm_mut,
                    chip_rect.x * d,
                    chip_rect.y * d,
                    chip_rect.w * d,
                    chip_rect.h * d,
                    6.0 * d,
                    if chip_hov || del_hov {
                        OBS_SURFACE_HOVER
                    } else {
                        OBS_SURFACE_INSET
                    },
                );
                stroke_rounded_rect(
                    &mut pm_mut,
                    [
                        chip_rect.x * d,
                        chip_rect.y * d,
                        chip_rect.w * d,
                        chip_rect.h * d,
                    ],
                    6.0 * d,
                    0.9 * d,
                    if del_hov {
                        CRIMSON_OFFLINE
                    } else if chip_hov {
                        HAIRLINE_GOLD_STRONG
                    } else {
                        HAIRLINE_GOLD
                    },
                );
            }
            c.text_trunc(
                name,
                px + 5.0,
                list_y + 3.5,
                pw - 22.0,
                9.6,
                FontWeightRole::Semibold,
                PARCHMENT_SECONDARY,
                TextAlign::Left,
            );
            c.text_trunc(
                "×",
                del_rect.x,
                list_y + 2.5,
                del_rect.w,
                10.4,
                FontWeightRole::Bold,
                if del_hov { CRIMSON_OFFLINE } else { MUTED_INK },
                TextAlign::Center,
            );
            c.hit(chip_rect, apply_tgt);
            c.hit(del_rect, del_tgt);
            px += pw + 4.0;
        }
        list_y += 26.0;
    }

    // Divider above category icon grid.
    {
        let mut pm_mut = c.pm.as_mut();
        draw_line(
            &mut pm_mut,
            inner_x * d,
            list_y * d,
            (inner_x + inner_w) * d,
            list_y * d,
            1.0 * d,
            HAIRLINE_GOLD,
        );
    }
    list_y += 6.0;

    // Sidebar footer bar.
    let footer_h = 30.0;
    let footer_y = sy + sh - footer_h;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_line(
            &mut pm_mut,
            inner_x * d,
            footer_y * d,
            (inner_x + inner_w) * d,
            footer_y * d,
            1.0 * d,
            HAIRLINE_GOLD,
        );
    }
    let pin_mb = format!("{:.1}", snap.pin_index_bytes as f64 / (1024.0 * 1024.0));
    let foot_txt = tr_fmt(lang, "ui.wm.sidebar.footer", &[("pin_mb", &pin_mb)]);
    c.text_trunc(
        &foot_txt,
        inner_x,
        footer_y + 8.0,
        inner_w,
        10.0,
        FontWeightRole::Regular,
        PARCHMENT_SECONDARY,
        TextAlign::Center,
    );

    // Virtualized 2-column HoYoLAB category icon grid.
    let list_h = (footer_y - list_y - 4.0).max(60.0);
    if snap.catalog_loading {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.loading_catalog"),
            inner_x,
            list_y + list_h * 0.44,
            inner_w,
            11.8,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Center,
        );
        return (0.0, 0.0);
    }
    if !snap.catalog_available && snap.groups.is_empty() {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.empty_catalog"),
            inner_x,
            list_y + list_h * 0.36,
            inner_w,
            11.5,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Center,
        );
        c.pill_button(
            LogicalRect::new(inner_x + (inner_w - 176.0) * 0.5, list_y + list_h * 0.48, 176.0, 28.0),
            &tr(lang, "ui.cc.pins.download_catalog"),
            true,
            None,
            WorldMapHitTarget::DownloadCatalog,
            11.0,
        );
        return (0.0, 0.0);
    }

    // HoYoLAB 2-pane body: Left Group Jump Rail (88px) + Right Full-Width Category List.
    let rows = build_visible_pin_rows(snap, ui);
    if rows.is_empty() {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.no_matches"),
            inner_x,
            list_y + list_h * 0.44,
            inner_w,
            11.5,
            FontWeightRole::Regular,
            MUTED_INK,
            TextAlign::Center,
        );
        return (0.0, 0.0);
    }

    // Left Group Jump Rail (scrollable, matches HoYoLAB's left category navigation column).
    let rail_w = 88.0;
    let rail_sep_x = inner_x + rail_w + 3.0;
    let pane_x = inner_x + rail_w + 7.0;
    let pane_w = (inner_w - rail_w - 7.0).max(160.0);
    {
        let mut pm_mut = c.pm.as_mut();
        draw_line(
            &mut pm_mut,
            rail_sep_x * d,
            list_y * d,
            rail_sep_x * d,
            (list_y + list_h) * d,
            0.9 * d,
            HAIRLINE_GOLD,
        );
    }
    let rail_content_h = snap.groups.len() as f32 * 26.0;
    let rail_max_scroll = (rail_content_h - list_h).max(0.0);
    let rail_scroll = ui.group_rail_scroll_y.clamp(0.0, rail_max_scroll);
    let mut gy = list_y - rail_scroll;
    for g in &snap.groups {
        if gy + 25.0 < list_y {
            gy += 26.0;
            continue;
        }
        if gy + 26.0 > footer_y - 4.0 {
            break;
        }
        let sel_in_g = g.items.iter().filter(|it| it.selected).count();
        let grect = LogicalRect::new(inner_x, gy, rail_w, 25.0);
        let gtgt = WorldMapHitTarget::JumpToGroup(g.group_id);
        let ghov = c.is_hovered(&gtgt);
        if sel_in_g > 0 || ghov {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                grect.x * d,
                grect.y * d,
                grect.w * d,
                grect.h * d,
                5.0 * d,
                if sel_in_g > 0 {
                    TAB_ACTIVE_WASH
                } else {
                    OBS_SURFACE_HOVER
                },
            );
        }
        c.text_trunc(
            &g.name,
            grect.x + 5.0,
            grect.y + 6.0,
            grect.w - if sel_in_g > 0 { 22.0 } else { 8.0 },
            9.2,
            if sel_in_g > 0 {
                FontWeightRole::Semibold
            } else {
                FontWeightRole::Regular
            },
            if sel_in_g > 0 {
                BRIGHT_GOLD
            } else {
                PARCHMENT_SECONDARY
            },
            TextAlign::Left,
        );
        if sel_in_g > 0 {
            c.text_trunc(
                &sel_in_g.to_string(),
                grect.x + grect.w - 18.0,
                grect.y + 6.5,
                14.0,
                8.8,
                FontWeightRole::Bold,
                BRIGHT_GOLD,
                TextAlign::Right,
            );
        }
        c.hit(grect, gtgt);
        gy += 26.0;
    }

    let matching_pins = build_matching_pin_hits(snap, ui);
    let mut offsets: Vec<(f32, f32)> = Vec::with_capacity(rows.len());
    let mut total_h = 0.0f32;
    for r in &rows {
        let rh = match r {
            VirtualPinRow::GroupHeader { .. } => GROUP_ROW_H,
            VirtualPinRow::CategoryPair { right, .. } => {
                if right.is_some() {
                    CAT_ROW_H * 2.0
                } else {
                    CAT_ROW_H
                }
            }
        };
        offsets.push((total_h, rh));
        total_h += rh;
    }
    let pins_block_y = total_h + 6.0;
    if !matching_pins.is_empty() {
        total_h += 28.0 + matching_pins.len() as f32 * 28.0 + 8.0;
    }
    let max_scroll = (total_h - list_h).max(0.0);
    let scroll_y = ui.sidebar_scroll_y.clamp(0.0, max_scroll);
    let clip_top = list_y;
    let clip_bottom = list_y + list_h;
    let card_w = (pane_w - 9.0).max(140.0);
    let card_h = CAT_ROW_H - 4.0;

    let prefetch_bottom = clip_bottom + list_h.max(240.0);
    let mut prefetch_lids: Vec<i32> = Vec::new();
    for (row, &(y_off, rh)) in rows.iter().zip(offsets.iter()) {
        let ry = clip_top + y_off - scroll_y;
        if ry + rh <= clip_top + 1.0 {
            continue;
        }
        if ry >= clip_bottom - 1.0 {
            if has_assets && ry < prefetch_bottom && prefetch_lids.len() < 36
                && let VirtualPinRow::CategoryPair { left, right } = row
            {
                if left.label_id > 0 {
                    prefetch_lids.push(left.label_id as i32);
                }
                if let Some(r_it) = right
                    && r_it.label_id > 0
                {
                    prefetch_lids.push(r_it.label_id as i32);
                }
            }
            continue;
        }
        match row {
            VirtualPinRow::GroupHeader {
                group_id,
                name,
                selected_in_group,
                total_items,
                collapsed,
            } => {
                if ry < clip_top - 4.0 || ry + rh > clip_bottom + 4.0 {
                    continue;
                }
                let rect = LogicalRect::new(pane_x, ry + 2.0, card_w, GROUP_ROW_H - 4.0);
                let target = WorldMapHitTarget::ToggleGroup(*group_id);
                let bg = if c.is_hovered(&target) {
                    OBS_SURFACE_HOVER
                } else {
                    OBS_SURFACE_RAISED
                };
                {
                    let mut pm_mut = c.pm.as_mut();
                    fill_rounded_rect(
                        &mut pm_mut,
                        rect.x * d,
                        rect.y * d,
                        rect.w * d,
                        rect.h * d,
                        6.0 * d,
                        bg,
                    );
                }
                let glyph = if *collapsed { "▸" } else { "▾" };
                c.text_trunc(
                    glyph,
                    rect.x + 6.0,
                    rect.y + 5.0,
                    12.0,
                    10.5,
                    FontWeightRole::Bold,
                    ANTIQUE_GOLD,
                    TextAlign::Left,
                );
                c.text_trunc(
                    name,
                    rect.x + 19.0,
                    rect.y + 5.0,
                    rect.w - 64.0,
                    10.4,
                    FontWeightRole::Semibold,
                    PARCHMENT_INK,
                    TextAlign::Left,
                );
                let badge = format!("{selected_in_group}/{total_items}");
                c.text_trunc(
                    &badge,
                    rect.x + rect.w - 44.0,
                    rect.y + 6.0,
                    38.0,
                    9.4,
                    FontWeightRole::Semibold,
                    if *selected_in_group > 0 {
                        BRIGHT_GOLD
                    } else {
                        MUTED_INK
                    },
                    TextAlign::Right,
                );
                c.hit(rect, target);
            }
            VirtualPinRow::CategoryPair { left, right } => {
                let pair = [(0usize, Some(left)), (1usize, right.as_ref())];
                for (idx_in_pair, item_opt) in pair {
                    let Some(item) = item_opt else {
                        continue;
                    };
                    let item_y = ry + idx_in_pair as f32 * CAT_ROW_H;
                    if item_y < clip_top - 4.0 || item_y + CAT_ROW_H > clip_bottom + 4.0 {
                        continue;
                    }
                    let rect = LogicalRect::new(pane_x, item_y + 2.0, card_w, card_h);
                    let interactive = item.label_id > 0;
                    let target = WorldMapHitTarget::ToggleLabel(item.label_id);
                    let hov = interactive && c.is_hovered(&target);
                    let bg = if item.selected {
                        TAB_ACTIVE_WASH
                    } else if hov {
                        OBS_SURFACE_HOVER
                    } else {
                        OBS_SURFACE_INSET
                    };
                    let border = if item.selected {
                        BRIGHT_GOLD
                    } else if hov {
                        HAIRLINE_GOLD_STRONG
                    } else {
                        HAIRLINE_GOLD
                    };
                    {
                        let mut pm_mut = c.pm.as_mut();
                        fill_rounded_rect(
                            &mut pm_mut,
                            rect.x * d,
                            rect.y * d,
                            rect.w * d,
                            rect.h * d,
                            6.0 * d,
                            bg,
                        );
                        stroke_rounded_rect(
                            &mut pm_mut,
                            [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
                            6.0 * d,
                            1.0 * d,
                            border,
                        );
                    }
                    draw_category_icon_or_monogram(
                        c,
                        snap.viewed_map_id,
                        item.label_id,
                        &item.name,
                        rect.x + 17.0,
                        rect.y + card_h * 0.5,
                        24.0,
                        item.selected,
                        bank,
                        has_assets,
                        missing,
                    );
                    let is_focused = interactive && snap.focused_label_ids.contains(&item.label_id);
                    let star_rect = LogicalRect::new(rect.x + rect.w - 23.0, rect.y + 7.0, 20.0, 20.0);
                    let star_target = WorldMapHitTarget::ToggleFocusLabel(item.label_id);
                    let star_hov = interactive && c.is_hovered(&star_target);
                    let show_star = interactive && item.selected;
                    if show_star {
                        let scx = (star_rect.x + star_rect.w * 0.5) * d;
                        let scy = (star_rect.y + star_rect.h * 0.5) * d;
                        let mut pm_mut = c.pm.as_mut();
                        fill_rounded_rect(
                            &mut pm_mut,
                            (star_rect.x + 1.0) * d,
                            (star_rect.y + 1.0) * d,
                            18.0 * d,
                            18.0 * d,
                            9.0 * d,
                            if is_focused {
                                LOCKED_TARGET_GOLD
                            } else if star_hov {
                                [0x3B, 0x2F, 0x16, 0xF0]
                            } else {
                                [0x14, 0x17, 0x20, 0xD8]
                            },
                        );
                        stroke_rounded_rect(
                            &mut pm_mut,
                            [
                                (star_rect.x + 1.0) * d,
                                (star_rect.y + 1.0) * d,
                                18.0 * d,
                                18.0 * d,
                            ],
                            9.0 * d,
                            1.0 * d,
                            if is_focused || star_hov {
                                BRIGHT_GOLD
                            } else {
                                HAIRLINE_GOLD_STRONG
                            },
                        );
                        draw_five_point_star(
                            &mut pm_mut,
                            scx,
                            scy,
                            if is_focused { 5.4 * d } else { 4.8 * d },
                            if is_focused { 2.4 * d } else { 2.1 * d },
                            if is_focused {
                                DARK_INK
                            } else if star_hov {
                                BRIGHT_GOLD
                            } else {
                                [0xD3, 0xBC, 0x8E, 0xCC]
                            },
                        );
                    }
                    c.text_trunc(
                        &item.name,
                        rect.x + 34.0,
                        rect.y + 4.0,
                        rect.w - if show_star { 60.0 } else { 40.0 },
                        10.0,
                        if item.selected {
                            FontWeightRole::Semibold
                        } else {
                            FontWeightRole::Regular
                        },
                        if item.selected {
                            PARCHMENT_INK
                        } else {
                            PARCHMENT_SECONDARY
                        },
                        TextAlign::Left,
                    );
                    let cnt = format!("{}/{}", item.collected_count, item.total_count);
                    c.text_trunc(
                        &cnt,
                        rect.x + 34.0,
                        rect.y + 19.0,
                        rect.w - if show_star { 60.0 } else { 40.0 },
                        9.0,
                        FontWeightRole::Regular,
                        if item.selected { BRIGHT_GOLD } else { MUTED_INK },
                        TextAlign::Left,
                    );
                    if interactive {
                        c.hit(rect, target);
                    }
                    if show_star {
                        c.hit(star_rect, star_target);
                    }
                }
            }
        }
    }

    if !matching_pins.is_empty() {
        let mut py_off = clip_top + pins_block_y - scroll_y;
        if py_off >= clip_top - 4.0 && py_off + 24.0 <= clip_bottom + 4.0 {
            let hdr = tr_fmt(
                lang,
                "ui.wm.sidebar.matching_pins",
                &[("count", &matching_pins.len().to_string())],
            );
            c.text_trunc(&hdr, pane_x + 4.0, py_off + 5.0, card_w - 8.0, 9.6, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
        }
        py_off += 24.0;
        for (pid, label, marked) in &matching_pins {
            if py_off >= clip_top - 4.0 && py_off + 26.0 <= clip_bottom + 4.0 {
                let pr = LogicalRect::new(pane_x, py_off, card_w, 24.0);
                let ptgt = WorldMapHitTarget::FocusMatchingPin(pid.clone());
                let hov = c.is_hovered(&ptgt);
                {
                    let mut pm_mut = c.pm.as_mut();
                    fill_rounded_rect(
                        &mut pm_mut,
                        pr.x * d,
                        pr.y * d,
                        pr.w * d,
                        pr.h * d,
                        5.0 * d,
                        if hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_INSET },
                    );
                    stroke_rounded_rect(
                        &mut pm_mut,
                        [pr.x * d, pr.y * d, pr.w * d, pr.h * d],
                        5.0 * d,
                        0.8 * d,
                        if *marked { HAIRLINE_GOLD } else { TELEMETRY_CYAN },
                    );
                }
                c.text_trunc(
                    label,
                    pr.x + 8.0,
                    pr.y + 5.0,
                    pr.w - 16.0,
                    9.6,
                    FontWeightRole::Regular,
                    if *marked { MUTED_INK } else { PARCHMENT_INK },
                    TextAlign::Left,
                );
                c.hit(pr, ptgt);
            }
            py_off += 28.0;
        }
    }

    if !prefetch_lids.is_empty()
        && let Some(m) = missing.as_mut()
    {
        let mut to_req = Vec::new();
        {
            let b = bank.lock().unwrap_or_else(|e| e.into_inner());
            for lid in prefetch_lids {
                let k = IconKey::Label(snap.viewed_map_id, lid);
                if !b.icons.contains(&k) {
                    to_req.push(k);
                }
            }
        }
        for k in to_req {
            (m.on_missing_icon)(k);
        }
    }

    {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(sx + sw - 10.0) * d, clip_top * d, 5.0 * d, list_h * d],
            scroll_y * d,
            max_scroll * d,
            list_h * d,
            d,
        );
    }
    if rail_max_scroll > 1.0 {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(rail_sep_x - 3.0) * d, clip_top * d, 3.0 * d, list_h * d],
            rail_scroll * d,
            rail_max_scroll * d,
            list_h * d,
            d,
        );
    }
    (max_scroll, rail_max_scroll)
}

fn render_top_right_pills(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
    ox_l: f32,
    oy_l: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let py = 12.0 - oy_l;
    let ph = 30.0;
    let mut rx = logical_w - 12.0 - ox_l;

    // Close (0 MB)
    let close_lbl = tr(lang, "ui.wm.btn.close");
    let close_w = (c.measure_label_w(&close_lbl, 10.0) + 22.0).clamp(76.0, 128.0);
    rx -= close_w;
    c.pill_button(
        LogicalRect::new(rx, py, close_w, ph),
        &close_lbl,
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::CloseWindow,
        10.0,
    );
    rx -= 5.0;

    // Settings gear pill
    let set_open = matches!(ui.right_drawer, RightDrawerMode::Settings(_));
    let set_lbl = tr(lang, "ui.wm.btn.settings");
    let set_w = (c.measure_label_w(&set_lbl, 10.0) + 34.0).clamp(74.0, 126.0);
    rx -= set_w;
    let set_rect = LogicalRect::new(rx, py, set_w, ph);
    let set_hov = c.is_hovered(&WorldMapHitTarget::ToggleSettingsDrawer);
    let set_bg = if set_open {
        if set_hov { BRIGHT_GOLD } else { ANTIQUE_GOLD }
    } else if set_hov {
        OBS_SURFACE_HOVER
    } else {
        OBS_SURFACE_HEAD
    };
    let set_fg = if set_open { DARK_INK } else { PARCHMENT_INK };
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            set_rect.x * d,
            set_rect.y * d,
            set_rect.w * d,
            set_rect.h * d,
            15.0 * d,
            set_bg,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [set_rect.x * d, set_rect.y * d, set_rect.w * d, set_rect.h * d],
            15.0 * d,
            1.0 * d,
            if set_open {
                BRIGHT_GOLD
            } else if set_hov {
                HAIRLINE_GOLD_STRONG
            } else {
                HAIRLINE_GOLD
            },
        );
        draw_gear_icon(&mut pm_mut, (set_rect.x + 14.0) * d, (set_rect.y + ph * 0.5) * d, 5.8 * d, set_fg, d);
    }
    c.text_trunc(
        &tr(lang, "ui.wm.btn.settings"),
        set_rect.x + 23.0,
        set_rect.y + 8.0,
        set_w - 28.0,
        10.0,
        FontWeightRole::Semibold,
        set_fg,
        TextAlign::Center,
    );
    c.hit(set_rect, WorldMapHitTarget::ToggleSettingsDrawer);
    rx -= 5.0;

    // Routes pill (opens full Native Route Library & Community Downloader drawer)
    let routes_open = matches!(ui.right_drawer, RightDrawerMode::Routes(_));
    let routes_active = snap.active_route_title.is_some() || snap.comm_download_title.is_some();
    let rt_lbl = tr(lang, "ui.wm.btn.routes");
    let rt_w = (c.measure_label_w(&rt_lbl, 10.0) + 30.0).clamp(68.0, 118.0);
    rx -= rt_w;
    let rt_rect = LogicalRect::new(rx, py, rt_w, ph);
    let rt_hov = c.is_hovered(&WorldMapHitTarget::ToggleRoutesDrawer);
    let rt_bg = if routes_open {
        if rt_hov { BRIGHT_GOLD } else { ANTIQUE_GOLD }
    } else if rt_hov {
        OBS_SURFACE_HOVER
    } else {
        OBS_SURFACE_HEAD
    };
    let rt_fg = if routes_open {
        DARK_INK
    } else if routes_active {
        BRIGHT_GOLD
    } else {
        PARCHMENT_INK
    };
    let rt_border = if routes_open || routes_active {
        BRIGHT_GOLD
    } else if rt_hov {
        HAIRLINE_GOLD_STRONG
    } else {
        HAIRLINE_GOLD
    };
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            rt_rect.x * d,
            rt_rect.y * d,
            rt_rect.w * d,
            rt_rect.h * d,
            15.0 * d,
            rt_bg,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [rt_rect.x * d, rt_rect.y * d, rt_rect.w * d, rt_rect.h * d],
            15.0 * d,
            1.0 * d,
            rt_border,
        );
        draw_four_point_star(
            &mut pm_mut,
            (rt_rect.x + 12.0) * d,
            (rt_rect.y + ph * 0.5) * d,
            4.0 * d,
            if routes_open {
                DARK_INK
            } else if routes_active {
                TELEMETRY_CYAN
            } else {
                ANTIQUE_GOLD
            },
        );
    }
    c.text_trunc(
        &tr(lang, "ui.wm.btn.routes"),
        rt_rect.x + 20.0,
        rt_rect.y + 8.0,
        rt_w - 25.0,
        10.0,
        FontWeightRole::Semibold,
        rt_fg,
        TextAlign::Center,
    );
    c.hit(rt_rect, WorldMapHitTarget::ToggleRoutesDrawer);
    rx -= 5.0;

    // Language dropdown button (5 languages)
    let lang_w = 50.0;
    rx -= lang_w;
    let lang_lbl = format!("{} ▾", lang_short_label(lang));
    c.pill_button(
        LogicalRect::new(rx, py, lang_w, ph),
        &lang_lbl,
        ui.lang_menu_open,
        Some(if ui.lang_menu_open { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG }),
        WorldMapHitTarget::ToggleLangMenu,
        9.8,
    );
    rx -= 5.0;

    // Sync status pill (clicking opens Settings -> Routes & Diag)
    let (sync_txt, sync_col) = if snap.sync_mismatch {
        (tr(lang, "ui.wm.sync.mismatch"), AMBER_STANDBY)
    } else if snap.sync_pending_ops > 0 {
        (
            tr_fmt(
                lang,
                "ui.wm.sync.pending",
                &[("count", &snap.sync_pending_ops.to_string())],
            ),
            AMBER_STANDBY,
        )
    } else if snap.pin_source_mode == "browser_live" {
        (tr(lang, "ui.wm.sync.clean"), TELEMETRY_CYAN)
    } else {
        (tr(lang, "ui.wm.sync.offline"), EMERALD_ACTIVE)
    };
    let sync_w = 96.0;
    rx -= sync_w;
    let sync_rect = LogicalRect::new(rx, py, sync_w, ph);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            sync_rect.x * d,
            sync_rect.y * d,
            sync_rect.w * d,
            sync_rect.h * d,
            15.0 * d,
            OBS_SURFACE_HEAD,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [sync_rect.x * d, sync_rect.y * d, sync_rect.w * d, sync_rect.h * d],
            15.0 * d,
            1.0 * d,
            sync_col,
        );
        draw_four_point_star(
            &mut pm_mut,
            (sync_rect.x + 11.0) * d,
            (sync_rect.y + ph * 0.5) * d,
            4.0 * d,
            sync_col,
        );
    }
    c.text_trunc(
        &sync_txt,
        sync_rect.x + 18.0,
        sync_rect.y + 8.0,
        sync_w - 24.0,
        9.8,
        FontWeightRole::Semibold,
        sync_col,
        TextAlign::Center,
    );
    c.hit(sync_rect, WorldMapHitTarget::ToggleSyncDrawer);
    rx -= 5.0;

    // Mode / Power pill (clicking toggles Active <-> Standby)
    let (mode_key, mode_col) = if !snap.engine_active {
        ("ui.cc.mode.standby", AMBER_STANDBY)
    } else if snap.pin_source_mode == "browser_live" {
        ("ui.cc.mode.browser_live", TELEMETRY_CYAN)
    } else {
        ("ui.cc.mode.no_browser", EMERALD_ACTIVE)
    };
    let mode_w = 96.0;
    rx -= mode_w;
    let mode_rect = LogicalRect::new(rx, py, mode_w, ph);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            mode_rect.x * d,
            mode_rect.y * d,
            mode_rect.w * d,
            mode_rect.h * d,
            15.0 * d,
            OBS_SURFACE_HEAD,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [mode_rect.x * d, mode_rect.y * d, mode_rect.w * d, mode_rect.h * d],
            15.0 * d,
            1.0 * d,
            mode_col,
        );
        draw_four_point_star(
            &mut pm_mut,
            (mode_rect.x + 12.0) * d,
            (mode_rect.y + ph * 0.5) * d,
            4.2 * d,
            mode_col,
        );
    }
    c.text_trunc(
        &tr(lang, mode_key),
        mode_rect.x + 20.0,
        mode_rect.y + 8.0,
        mode_w - 28.0,
        10.0,
        FontWeightRole::Semibold,
        mode_col,
        TextAlign::Center,
    );
    c.hit(mode_rect, WorldMapHitTarget::ToggleEngineActive);
}

#[allow(clippy::too_many_arguments)]
fn render_floating_right_controls(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    effective_floors: &[(i32, String)],
    right_edge: f32,
    logical_h: f32,
    ox_l: f32,
    oy_l: f32,
) {
    let d = c.dpi;

    // Vertical zoom stack (+ / % / −) at bottom-right.
    let btn_w = 36.0;
    let zx = right_edge - btn_w - ox_l;
    let mut cy = logical_h - 16.0 - 32.0 - oy_l;
    c.pill_button(
        LogicalRect::new(zx, cy, btn_w, 32.0),
        "−",
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::ZoomOut,
        13.5,
    );
    cy -= 25.0;
    // Zoom % badge is rendered in micro-cached Layer 4a so smooth zoom never redraws controls.
    cy -= 36.0;
    c.pill_button(
        LogicalRect::new(zx, cy, btn_w, 32.0),
        "+",
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::ZoomIn,
        13.5,
    );

    // Follow / Center reticle icon button (`◎`) — ALWAYS works (switches back from other maps or shows toast).
    cy -= 44.0;
    let fol_rect = LogicalRect::new(zx, cy, btn_w, 36.0);
    let fol_hov = c.is_hovered(&WorldMapHitTarget::ToggleFollow);
    let following_here =
        ui.follow_player && snap.viewed_map_id == snap.player_map_id && snap.player_pos.is_some();
    let fol_fg = if following_here {
        DARK_INK
    } else if snap.player_pos.is_some() {
        BRIGHT_GOLD
    } else {
        PARCHMENT_SECONDARY
    };
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            fol_rect.x * d,
            fol_rect.y * d,
            fol_rect.w * d,
            fol_rect.h * d,
            18.0 * d,
            if following_here {
                if fol_hov { BRIGHT_GOLD } else { ANTIQUE_GOLD }
            } else if fol_hov {
                OBS_SURFACE_HOVER
            } else {
                OBS_SURFACE_HEAD
            },
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [fol_rect.x * d, fol_rect.y * d, fol_rect.w * d, fol_rect.h * d],
            18.0 * d,
            1.1 * d,
            if following_here || fol_hov {
                BRIGHT_GOLD
            } else {
                HAIRLINE_GOLD_STRONG
            },
        );
        draw_recenter_icon(
            &mut pm_mut,
            (fol_rect.x + btn_w * 0.5) * d,
            (fol_rect.y + 18.0) * d,
            7.5 * d,
            fol_fg,
            d,
        );
    }
    c.hit(fol_rect, WorldMapHitTarget::ToggleFollow);

    // Dynamic HoYoLAB-style Floor Elevator (only shown when viewing a cave / multi-floor region;
    // never shows a fake dead "Mặt đất" button over open surface).
    if !effective_floors.is_empty() {
        let ew = 44.0;
        let ex = right_edge - ew - ox_l;
        let mut ey = cy - 12.0;
        for (fid, lbl) in effective_floors.iter().take(6).rev() {
            ey -= 26.0;
            let active = ui.selected_floor_id == Some(*fid);
            c.chip(
                LogicalRect::new(ex, ey, ew, 22.0),
                lbl,
                active,
                WorldMapHitTarget::SetFloor(Some(*fid)),
                9.8,
            );
        }
        ey -= 26.0;
        let surf_active = ui.floor_view_mode == FloorViewMode::Surface
            || (ui.floor_view_mode == FloorViewMode::FollowPlayer
                && ui.selected_floor_id.is_none()
                && !ui.view_underground
                && !(snap.viewed_map_id == snap.player_map_id && snap.player_is_underground));
        c.chip(
            LogicalRect::new(ex, ey, ew, 22.0),
            "G",
            surf_active,
            WorldMapHitTarget::SetFloor(None),
            10.2,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_floating_bottom_controls(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    map_left: f32,
    map_right: f32,
    logical_h: f32,
    ox_l: f32,
    oy_l: f32,
) {
    let d = c.dpi;
    let lang = c.lang;

    // Bottom-left Web Map Manual Location Dock (matches `#gh-manual-loc-dock`: Đặt vị trí, Khóa tầng ×, ★ N ×).
    if map_right - map_left >= 220.0 {
        let dock_y = logical_h - 74.0 - oy_l;
        let mut dx = map_left - ox_l;
        let max_dx = map_right - ox_l - 46.0;
        let mp_w = 88.0;
        c.pill_button(
            LogicalRect::new(dx, dock_y, mp_w, 26.0),
            &tr(lang, "ui.wm.manual.pick_btn"),
            ui.manual_pick_mode,
            Some(if ui.manual_pick_mode {
                TELEMETRY_CYAN
            } else {
                HAIRLINE_GOLD_STRONG
            }),
            WorldMapHitTarget::ToggleManualPick,
            9.7,
        );
        dx += mp_w + 5.0;

        let wp_lbl = tr(lang, "ui.wm.waypoints_toggle");
        let wp_w = (18.0 + wp_lbl.chars().count() as f32 * 5.8).clamp(84.0, 132.0);
        if dx + wp_w < max_dx {
            c.pill_button(
                LogicalRect::new(dx, dock_y, wp_w, 26.0),
                &wp_lbl,
                snap.show_waypoints,
                Some(if snap.show_waypoints {
                    EMERALD_ACTIVE
                } else {
                    HAIRLINE_GOLD
                }),
                WorldMapHitTarget::ToggleWaypoints,
                9.5,
            );
            dx += wp_w + 5.0;
        }

        if snap.manual_floor_locked && dx + 92.0 < max_dx {
            let fl_lbl = if snap.manual_floor_label.is_empty() {
                "G".to_owned()
            } else {
                snap.manual_floor_label.clone()
            };
            let badge_txt = tr_fmt(lang, "ui.wm.manual.locked_badge", &[("floor", &fl_lbl)]);
            let bw = 96.0;
            c.pill_button(
                LogicalRect::new(dx, dock_y, bw, 26.0),
                &badge_txt,
                false,
                Some(LOCKED_TARGET_GOLD),
                WorldMapHitTarget::UnlockManualFloor,
                9.7,
            );
            dx += bw + 6.0;
        }

        if !snap.focused_label_ids.is_empty() && dx + 68.0 < max_dx {
            let f_lbl = tr_fmt(
                lang,
                "ui.wm.focus_clear",
                &[("count", &snap.focused_label_ids.len().to_string())],
            );
            c.pill_button(
                LogicalRect::new(dx, dock_y, 70.0, 26.0),
                &f_lbl,
                true,
                Some(LOCKED_TARGET_GOLD),
                WorldMapHitTarget::ClearFocusKeys,
                9.8,
            );
        }
    }

    // Bottom-center Web Map Recenter pill (`#gh-recenter-btn`):
    // Shown whenever player position is known and camera is panned away OR browsing another map!
    let other_map = snap.viewed_map_id != snap.player_map_id;
    let show_recenter =
        snap.player_pos.is_some() && (!ui.follow_player || other_map) && map_right - map_left >= 240.0;
    if show_recenter {
        let label = if other_map && !snap.player_map_name.is_empty() {
            tr_fmt(
                lang,
                "ui.wm.recenter_map",
                &[("map", &snap.player_map_name)],
            )
        } else {
            tr(lang, "ui.wm.btn.recenter")
        };
        let est_w = (46.0 + label.chars().count() as f32 * 6.8).clamp(138.0, 248.0);
        let rw = est_w.min((map_right - map_left - 24.0).max(120.0));
        let rx = (map_left + map_right - rw) * 0.5 - ox_l;
        let ry = logical_h - 110.0 - oy_l;
        let rect = LogicalRect::new(rx, ry, rw, 32.0);
        let hov = c.is_hovered(&WorldMapHitTarget::CenterPlayer);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                rect.x * d,
                rect.y * d,
                rect.w * d,
                rect.h * d,
                16.0 * d,
                if hov {
                    BRIGHT_GOLD
                } else {
                    [0x15, 0x1A, 0x26, 0xF4]
                },
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
                16.0 * d,
                1.3 * d,
                if hov { BRIGHT_GOLD } else { LOCKED_TARGET_GOLD },
            );
            draw_recenter_icon(
                &mut pm_mut,
                (rx + 18.0) * d,
                (ry + 16.0) * d,
                6.5 * d,
                if hov { DARK_INK } else { LOCKED_TARGET_GOLD },
                d,
            );
        }
        c.text_trunc(
            &label,
            rx + 30.0,
            ry + 9.0,
            rw - 40.0,
            10.6,
            FontWeightRole::Semibold,
            if hov { DARK_INK } else { PARCHMENT_INK },
            TextAlign::Center,
        );
        c.hit(rect, WorldMapHitTarget::CenterPlayer);
    }

    // Floating Target Lock Pill (mirrors Web Map #gh-target-lock-pill).
    if let Some(ref tgt) = snap.target
        && tgt.is_locked
        && map_right - map_left >= 280.0
    {
        let pill_w = 264.0f32.min(map_right - map_left - 24.0);
        let pill_h = 30.0;
        let px = (map_left + map_right - pill_w) * 0.5 - ox_l;
        let py = (if show_recenter {
            logical_h - 148.0
        } else {
            logical_h - 110.0
        }) - oy_l;
        let unlock_w = 82.0f32.min((pill_w * 0.36).max(68.0));
        let body_w = (pill_w - unlock_w - 8.0).max(90.0);
        let body_rect = LogicalRect::new(px, py, body_w, pill_h);
        let body_hov = c.is_hovered(&WorldMapHitTarget::FocusLockedTarget);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                px * d,
                py * d,
                pill_w * d,
                pill_h * d,
                15.0 * d,
                if body_hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_HEAD },
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [px * d, py * d, pill_w * d, pill_h * d],
                15.0 * d,
                1.2 * d,
                LOCKED_TARGET_GOLD,
            );
            draw_four_point_star(
                &mut pm_mut,
                (px + 13.0) * d,
                (py + 15.0) * d,
                4.2 * d,
                LOCKED_TARGET_GOLD,
            );
        }
        let disp = snap
            .target_display_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("#{}", tgt.id));
        c.text_trunc(
            &disp,
            px + 23.0,
            py + 8.0,
            body_w - 28.0,
            10.5,
            FontWeightRole::Semibold,
            LOCKED_TARGET_GOLD,
            TextAlign::Left,
        );
        c.hit(body_rect, WorldMapHitTarget::FocusLockedTarget);
        c.pill_button(
            LogicalRect::new(px + body_w + 2.0, py + 4.0, (pill_w - body_w - 6.0).max(68.0), 22.0),
            &tr(lang, "ui.wm.lock_pill.unlock_btn"),
            false,
            Some(CRIMSON_OFFLINE),
            WorldMapHitTarget::UnlockTarget,
            9.8,
        );
    } else if snap.pins.is_empty()
        && snap.target.is_none()
        && ui.empty_guide_dismissed
        && map_right - map_left >= 260.0
    {
        let msg = tr(lang, "ui.wm.empty_map");
        let max_w = (map_right - map_left - 24.0).clamp(200.0, 520.0);
        let pill_w = (c.measure_label_w(&msg, 10.2) + 28.0).clamp(200.0, max_w);
        let pill_h = 28.0;
        let px = (map_left + map_right - pill_w) * 0.5 - ox_l;
        let py = (if show_recenter {
            logical_h - 148.0
        } else {
            logical_h - 110.0
        }) - oy_l;
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                px * d,
                py * d,
                pill_w * d,
                pill_h * d,
                14.0 * d,
                OBS_SURFACE_HEAD,
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [px * d, py * d, pill_w * d, pill_h * d],
                14.0 * d,
                1.0 * d,
                HAIRLINE_GOLD,
            );
        }
        c.text_trunc(
            &msg,
            px + 14.0,
            py + 7.0,
            pill_w - 28.0,
            10.2,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Center,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_telemetry_pill(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    cam: &ViewportCamera,
    tx: f32,
    ty: f32,
    tel_w: f32,
    visible_pins: usize,
    is_loading: bool,
) {
    let d = c.dpi;
    let lang = c.lang;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tel_w * d, 26.0 * d, 13.0 * d, OBS_SURFACE_HEAD);
        stroke_rounded_rect(&mut pm_mut, [tx * d, ty * d, tel_w * d, 26.0 * d], 13.0 * d, 0.9 * d, HAIRLINE_GOLD);
        draw_four_point_star(
            &mut pm_mut,
            (tx + 12.0) * d,
            (ty + 13.0) * d,
            3.8 * d,
            if is_loading {
                TELEMETRY_CYAN
            } else if snap.engine_active {
                EMERALD_ACTIVE
            } else {
                AMBER_STANDBY
            },
        );
    }
    let coords = format!("({:.0}, {:.0})", cam.center_wy, cam.center_wx);
    let stats_txt = tr_fmt(
        lang,
        "ui.wm.footer.stats",
        &[
            ("pins", &visible_pins.to_string()),
            ("ms", &format!("{:.1}", ui.last_paint_ms)),
        ],
    );
    let line = if is_loading {
        format!("{coords} · {stats_txt} · {}", tr(lang, "ui.wm.loading_tiles"))
    } else {
        format!("{coords} · {stats_txt}")
    };
    c.text_trunc(
        &line,
        tx + 21.0,
        ty + 6.0,
        tel_w - 29.0,
        9.8,
        FontWeightRole::Regular,
        if is_loading {
            TELEMETRY_CYAN
        } else {
            PARCHMENT_SECONDARY
        },
        TextAlign::Left,
    );
}

fn render_active_route_bar(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    map_left: f32,
    map_right: f32,
    ox_l: f32,
    oy_l: f32,
) {
    let Some(ref title) = snap.active_route_title else {
        return;
    };
    let avail = map_right - map_left - 16.0;
    if avail < 260.0 {
        return;
    }
    let d = c.dpi;
    let lang = c.lang;
    let compact = avail < 580.0;
    let bw = avail.min(720.0);
    let bh = 32.0;
    let bx = (map_left + map_right - bw) * 0.5 - ox_l;
    let by = 52.0 - oy_l;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, bx * d, by * d, bw * d, bh * d, 16.0 * d, OBS_SURFACE_HEAD);
        stroke_rounded_rect(&mut pm_mut, [bx * d, by * d, bw * d, bh * d], 16.0 * d, 1.1 * d, HAIRLINE_GOLD_STRONG);
        draw_circle(&mut pm_mut, (bx + 13.0) * d, (by + 16.0) * d, 4.4 * d, snap.route_section_color);
    }
    c.hit(LogicalRect::new(bx, by, bw, bh), WorldMapHitTarget::PanelBlocker);

    let sec_lbl = format!(
        "S{}/{} · {}/{} ▾",
        snap.route_section_idx + 1,
        snap.route_section_count.max(1),
        snap.route_section_done,
        snap.route_section_total,
    );
    let sec_w = if compact { 82.0 } else { 96.0 };
    let nav_w = 22.0 + 3.0 + sec_w + 3.0 + 22.0;
    let focus_lbl = tr(lang, "ui.wm.route_bar.focus");
    let recenter_lbl = tr(lang, "ui.wm.btn.recenter");
    let export_lbl = tr(lang, "ui.wm.routes.export_btn");
    let reset_lbl = if snap.route_section_count > 1 {
        format!("{} ▾", tr(lang, "ui.wm.routes.reset_btn"))
    } else {
        tr(lang, "ui.wm.routes.reset_btn")
    };
    let stop_lbl = if ui.clear_route_confirm_armed {
        tr(lang, "ui.cc.route.clear_confirm")
    } else {
        tr(lang, "ui.cc.route.clear")
    };

    let focus_w = if compact { 58.0 } else { (c.measure_label_w(&focus_lbl, 9.3) + 16.0).clamp(64.0, 102.0) };
    let recenter_w = if compact { 0.0 } else { (c.measure_label_w(&recenter_lbl, 9.2) + 16.0).clamp(68.0, 108.0) };
    let export_w = if compact { 0.0 } else { (c.measure_label_w(&export_lbl, 9.2) + 16.0).clamp(44.0, 76.0) };
    let reset_w = if compact { 56.0 } else { (c.measure_label_w(&reset_lbl, 9.2) + 16.0).clamp(66.0, 98.0) };
    let stop_w = if compact { 44.0 } else { (c.measure_label_w(&stop_lbl, 9.3) + 16.0).clamp(46.0, 76.0) };
    let right_controls_w = (nav_w
        + 6.0
        + focus_w
        + if recenter_w > 0.0 { 4.0 + recenter_w } else { 0.0 }
        + if export_w > 0.0 { 4.0 + export_w } else { 0.0 }
        + 4.0
        + reset_w
        + 4.0
        + stop_w
        + 8.0)
        .min(bw - 14.0);

    let title_w = (bw - right_controls_w - 28.0).max(0.0);
    if title_w >= 40.0 {
        c.text_trunc(
            title,
            bx + 23.0,
            by + 8.5,
            title_w,
            10.2,
            FontWeightRole::Semibold,
            PARCHMENT_INK,
            TextAlign::Left,
        );
    }

    let mut cx = bx + bw - right_controls_w;
    c.pill_button(
        LogicalRect::new(cx, by + 5.0, 22.0, 22.0),
        "◀",
        false,
        None,
        WorldMapHitTarget::RoutePrev,
        9.2,
    );
    cx += 25.0;
    let sec_open = matches!(ui.right_drawer, RightDrawerMode::RouteSections);
    c.pill_button(
        LogicalRect::new(cx, by + 5.0, sec_w, 22.0),
        &sec_lbl,
        sec_open,
        Some(if sec_open { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG }),
        WorldMapHitTarget::ToggleRouteSectionsDrawer,
        9.2,
    );
    cx += sec_w + 3.0;
    c.pill_button(
        LogicalRect::new(cx, by + 5.0, 22.0, 22.0),
        "▶",
        false,
        None,
        WorldMapHitTarget::RouteNext,
        9.2,
    );
    cx += 28.0;

    c.pill_button(
        LogicalRect::new(cx, by + 5.0, focus_w, 22.0),
        &focus_lbl,
        true,
        Some(TELEMETRY_CYAN),
        WorldMapHitTarget::FocusActiveRouteSection,
        9.3,
    );
    cx += focus_w + 4.0;
    if recenter_w > 0.0 {
        c.pill_button(
            LogicalRect::new(cx, by + 5.0, recenter_w, 22.0),
            &recenter_lbl,
            !ui.follow_player,
            Some(if !ui.follow_player {
                LOCKED_TARGET_GOLD
            } else {
                HAIRLINE_GOLD
            }),
            WorldMapHitTarget::CenterPlayer,
            9.2,
        );
        cx += recenter_w + 4.0;
    }
    if export_w > 0.0 {
        c.pill_button(
            LogicalRect::new(cx, by + 5.0, export_w, 22.0),
            &export_lbl,
            false,
            None,
            WorldMapHitTarget::ExportActiveRoute { only_enabled: false },
            9.2,
        );
        cx += export_w + 4.0;
    }
    c.pill_button(
        LogicalRect::new(cx, by + 5.0, reset_w, 22.0),
        &reset_lbl,
        ui.route_reset_menu_open,
        Some(if ui.route_reset_menu_open {
            BRIGHT_GOLD
        } else {
            HAIRLINE_GOLD
        }),
        if snap.route_section_count > 1 {
            WorldMapHitTarget::ToggleRouteResetMenu
        } else {
            WorldMapHitTarget::ResetActiveRoute
        },
        9.2,
    );
    cx += reset_w + 4.0;
    c.pill_button(
        LogicalRect::new(cx, by + 5.0, stop_w, 22.0),
        &stop_lbl,
        false,
        Some(if ui.clear_route_confirm_armed {
            CRIMSON_OFFLINE
        } else {
            [0xE0, 0x6C, 0x75, 0xAA]
        }),
        WorldMapHitTarget::RouteClear,
        9.3,
    );
}

fn hash_str_set(set: &std::collections::HashSet<String>, h: &mut DefaultHasher) {
    set.len().hash(h);
    let mut xor_acc = 0u64;
    let mut sum_acc = 0u64;
    for s in set {
        let mut ih = DefaultHasher::new();
        s.hash(&mut ih);
        let v = ih.finish();
        xor_acc ^= v;
        sum_acc = sum_acc.wrapping_add(v);
    }
    xor_acc.hash(h);
    sum_acc.hash(h);
}

fn control_hover_draws_tooltip(snap: &WorldMapSnapshot, ui: &WorldMapUiState) -> bool {
    let Some(ref hov) = ui.hovered_target else {
        return false;
    };
    match hov {
        WorldMapHitTarget::ToggleFollow
        | WorldMapHitTarget::ZoomIn
        | WorldMapHitTarget::ZoomOut
        | WorldMapHitTarget::SetFloor(_)
        | WorldMapHitTarget::ToggleLangMenu
        | WorldMapHitTarget::ToggleSyncDrawer
        | WorldMapHitTarget::ToggleRoutesDrawer
        | WorldMapHitTarget::ToggleSettingsDrawer
        | WorldMapHitTarget::CloseWindow
        | WorldMapHitTarget::RouteClear => true,
        WorldMapHitTarget::ToggleSidebar => !ui.sidebar_collapsed,
        WorldMapHitTarget::RecordHotkey(act) => snap
            .hotkeys
            .iter()
            .any(|r| &r.action == act && !r.conflict_hint.is_empty()),
        _ => false,
    }
}

fn render_control_hover_tooltip(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
    logical_h: f32,
) {
    let Some(ref hov) = ui.hovered_target else {
        return;
    };
    let lang = c.lang;
    let tip_txt = match hov {
        WorldMapHitTarget::ToggleFollow => tr(lang, "ui.wm.tip.recenter"),
        WorldMapHitTarget::ZoomIn => tr(lang, "ui.wm.tip.zoom_in"),
        WorldMapHitTarget::ZoomOut => tr(lang, "ui.wm.tip.zoom_out"),
        WorldMapHitTarget::ToggleSidebar if !ui.sidebar_collapsed => {
            tr(lang, "ui.wm.sidebar.collapse")
        }
        WorldMapHitTarget::SetFloor(None) => tr(lang, "ui.wm.btn.surface"),
        WorldMapHitTarget::SetFloor(Some(_)) => tr(lang, "ui.wm.btn.underground"),
        WorldMapHitTarget::ToggleLangMenu => tr(lang, "ui.wm.tip.lang"),
        WorldMapHitTarget::ToggleSyncDrawer => tr(lang, "ui.wm.tip.sync"),
        WorldMapHitTarget::ToggleRoutesDrawer => tr(lang, "ui.wm.tip.routes"),
        WorldMapHitTarget::ToggleSettingsDrawer => tr(lang, "ui.wm.tip.settings"),
        WorldMapHitTarget::CloseWindow => tr(lang, "ui.wm.tip.close_win"),
        WorldMapHitTarget::RouteClear => tr(lang, "ui.wm.tip.route_stop"),
        WorldMapHitTarget::RecordHotkey(act) => {
            let Some(hk) = snap.hotkeys.iter().find(|r| &r.action == act && !r.conflict_hint.is_empty()) else {
                return;
            };
            format!("{}{}", tr(lang, "ui.wm.hk.conflict_prefix"), hk.conflict_hint)
        }
        _ => return,
    };
    let Some(hr) = c.hits.iter().rev().find(|h| &h.target == hov) else {
        return;
    };
    let rect = hr.rect.clone();
    let d = c.dpi;
    let tw = (18.0 + tip_txt.chars().count() as f32 * 6.4).clamp(72.0, 240.0);
    let th = 24.0;
    let place_left = rect.x > logical_w * 0.5;
    let tx = if place_left {
        (rect.x - tw - 8.0).max(10.0)
    } else {
        (rect.x + rect.w + 8.0).min((logical_w - tw - 10.0).max(10.0))
    };
    let ty = (rect.y + (rect.h - th) * 0.5).clamp(10.0, (logical_h - th - 10.0).max(10.0));
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tw * d, th * d, 7.0 * d, [0x14, 0x18, 0x22, 0xF2]);
        stroke_rounded_rect(&mut pm_mut, [tx * d, ty * d, tw * d, th * d], 7.0 * d, 0.9 * d, HAIRLINE_GOLD_STRONG);
    }
    c.text_trunc(
        &tip_txt,
        tx + 8.0,
        ty + 5.5,
        tw - 16.0,
        9.8,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Center,
    );
}

fn render_map_context_menu(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    cm: &ContextMenuState,
    logical_w: f32,
    logical_h: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let active_floor_txt = match ui.floor_view_mode {
        FloorViewMode::Surface => tr(lang, "ui.wm.drawer.floor_surface"),
        FloorViewMode::Floor(fid) => snap
            .available_floors
            .iter()
            .find(|(id, _)| *id == fid)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| format!("F{fid}")),
        FloorViewMode::FollowPlayer => {
            if !snap.player_floor_short.is_empty() {
                snap.player_floor_short.clone()
            } else if snap.player_is_underground {
                tr(lang, "ui.wm.drawer.floor_underground")
            } else {
                tr(lang, "ui.wm.drawer.floor_surface")
            }
        }
    };
    let mut rows: Vec<(String, WorldMapHitTarget, [u8; 4])> = vec![
        (
            tr(lang, "ui.wm.ctx.set_here"),
            WorldMapHitTarget::CtxSetManual { lock_floor: false },
            PARCHMENT_INK,
        ),
        (
            tr(lang, "ui.wm.ctx.set_here_lock"),
            WorldMapHitTarget::CtxSetManual { lock_floor: true },
            TELEMETRY_CYAN,
        ),
    ];
    if snap.manual_floor_locked {
        rows.push((
            tr(lang, "ui.wm.ctx.unlock_floor"),
            WorldMapHitTarget::CtxUnlockFloor,
            LOCKED_TARGET_GOLD,
        ));
    }
    if snap.player_pos.is_some() {
        rows.push((
            tr(lang, "ui.wm.ctx.recenter"),
            WorldMapHitTarget::CtxRecenter,
            BRIGHT_GOLD,
        ));
    }
    let mw = 216.0;
    let header_h = 22.0;
    let row_h = 28.0;
    let mh = header_h + 8.0 + rows.len() as f32 * row_h;
    let mx = cm.lx.clamp(12.0, (logical_w - mw - 12.0).max(12.0));
    let my = cm.ly.clamp(12.0, (logical_h - mh - 12.0).max(12.0));
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, mx * d, my * d, mw * d, mh * d, 9.0 * d, [0x14, 0x18, 0x22, 0xFA]);
        stroke_rounded_rect(&mut pm_mut, [mx * d, my * d, mw * d, mh * d], 9.0 * d, 1.1 * d, HAIRLINE_GOLD_STRONG);
        draw_line(&mut pm_mut, (mx + 8.0) * d, (my + header_h) * d, (mx + mw - 8.0) * d, (my + header_h) * d, 0.7 * d, HAIRLINE_GOLD);
    }
    c.hit(LogicalRect::new(mx, my, mw, mh), WorldMapHitTarget::PanelBlocker);
    let fl_line = tr_fmt(lang, "ui.wm.ctx.floor_label", &[("floor", &active_floor_txt)]);
    c.text_trunc(&fl_line, mx + 12.0, my + 5.0, mw - 24.0, 9.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    for (i, (label, target, col)) in rows.into_iter().enumerate() {
        let ry = my + header_h + 4.0 + i as f32 * row_h;
        let r = LogicalRect::new(mx + 6.0, ry, mw - 12.0, row_h - 2.0);
        let hov = c.is_hovered(&target);
        if hov {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, r.x * d, r.y * d, r.w * d, r.h * d, 6.0 * d, OBS_SURFACE_HOVER);
        }
        c.text_trunc(
            &label,
            r.x + 8.0,
            r.y + 6.5,
            r.w - 16.0,
            10.2,
            FontWeightRole::Semibold,
            col,
            TextAlign::Left,
        );
        c.hit(r, target);
    }
}

fn render_inline_toast(
    c: &mut UiCtx<'_>,
    text: &str,
    accent: [u8; 4],
    map_left: f32,
    map_right: f32,
    top_y: f32,
) {
    let d = c.dpi;
    let avail = (map_right - map_left - 24.0).max(180.0);
    let tw = (36.0 + text.chars().count() as f32 * 6.4).clamp(160.0, avail.min(440.0));
    let th = 30.0;
    let tx = (map_left + map_right - tw) * 0.5;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, tx * d, top_y * d, tw * d, th * d, 15.0 * d, [0x14, 0x18, 0x22, 0xF5]);
        stroke_rounded_rect(&mut pm_mut, [tx * d, top_y * d, tw * d, th * d], 15.0 * d, 1.1 * d, accent);
        draw_four_point_star(&mut pm_mut, (tx + 14.0) * d, (top_y + 15.0) * d, 4.0 * d, accent);
    }
    c.text_trunc(
        text,
        tx + 24.0,
        top_y + 8.0,
        tw - 34.0,
        10.2,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Left,
    );
}

fn render_manual_pick_banner(
    c: &mut UiCtx<'_>,
    ui: &WorldMapUiState,
    map_left: f32,
    map_right: f32,
    ox_l: f32,
    oy_l: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let avail = (map_right - map_left - 24.0).max(240.0);
    let bw = avail.min(470.0);
    let bh = 36.0;
    let bx = (map_left + map_right - bw) * 0.5 - ox_l;
    let by = 52.0 - oy_l;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, bx * d, by * d, bw * d, bh * d, 18.0 * d, [0x13, 0x26, 0x33, 0xF2]);
        stroke_rounded_rect(&mut pm_mut, [bx * d, by * d, bw * d, bh * d], 18.0 * d, 1.2 * d, TELEMETRY_CYAN);
    }
    c.hit(LogicalRect::new(bx, by, bw, bh), WorldMapHitTarget::PanelBlocker);
    let cancel_w = 26.0;
    let lock_w = 88.0;
    let txt_w = (bw - lock_w - cancel_w - 28.0).max(90.0);
    c.text_trunc(
        &tr(lang, "ui.wm.manual.banner"),
        bx + 14.0,
        by + 10.5,
        txt_w,
        10.2,
        FontWeightRole::Semibold,
        TELEMETRY_CYAN,
        TextAlign::Left,
    );
    c.chip(
        LogicalRect::new(bx + bw - cancel_w - lock_w - 10.0, by + 7.0, lock_w, 22.0),
        &tr(lang, "ui.wm.manual.lock_floor"),
        ui.manual_lock_floor,
        WorldMapHitTarget::ToggleManualLockFloor,
        9.6,
    );
    c.pill_button(
        LogicalRect::new(bx + bw - cancel_w - 6.0, by + 7.0, cancel_w, 22.0),
        "×",
        false,
        None,
        WorldMapHitTarget::ToggleManualPick,
        11.0,
    );
}

fn render_pin_hover_tooltip(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    pin: &RadarPin,
    lx: f32,
    ly: f32,
    logical_w: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let title = if pin.category.is_empty() {
        format!("#{}", pin.id)
    } else {
        format!("{} #{}", pin.category, pin.id)
    };
    let mut sub_parts = Vec::new();
    if let Some((px, py)) = snap.player_pos
        && snap.viewed_map_id == snap.player_map_id
    {
        sub_parts.push(format!("{:.0} m", (pin.lng - px).hypot(pin.lat - py)));
    }
    if pin.is_underground {
        if let Some(ref fid) = pin.floor_id
            && !fid.is_empty()
        {
            sub_parts.push(format!("F{fid}"));
        } else {
            sub_parts.push(tr(lang, "ui.wm.drawer.floor_underground"));
        }
    }
    let tw = 216.0;
    let th = if sub_parts.is_empty() { 42.0 } else { 56.0 };
    let tx = (lx - tw * 0.5).clamp(12.0, (logical_w - tw - 12.0).max(12.0));
    let ty = if ly - th - 20.0 >= 12.0 {
        ly - th - 20.0
    } else {
        ly + 22.0
    };
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tw * d, th * d, 8.0 * d, [0x14, 0x18, 0x22, 0xF0]);
        stroke_rounded_rect(&mut pm_mut, [tx * d, ty * d, tw * d, th * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD_STRONG);
    }
    c.text_trunc(&title, tx + 10.0, ty + 6.0, tw - 20.0, 10.5, FontWeightRole::Semibold, PARCHMENT_INK, TextAlign::Left);
    let mut next_y = ty + 22.0;
    if !sub_parts.is_empty() {
        c.text_trunc(
            &sub_parts.join(" · "),
            tx + 10.0,
            next_y,
            tw - 20.0,
            9.6,
            FontWeightRole::Regular,
            TELEMETRY_CYAN,
            TextAlign::Left,
        );
        next_y += 14.0;
    }
    c.text_trunc(
        &tr(lang, "ui.wm.tooltip.hint"),
        tx + 10.0,
        next_y,
        tw - 20.0,
        9.0,
        FontWeightRole::Regular,
        MUTED_INK,
        TextAlign::Left,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_pin_drawer(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    wm_cache: &mut WorldMapAssetsCache,
    bank: &Mutex<DecodedAssetBank>,
    has_assets: bool,
    missing: &mut Option<MissingAssetCallbacks<'_>>,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, x * d, y * d, w * d, h * d, 10.0 * d, OBS_SURFACE_HEAD);
        draw_double_bevel_sheet(&mut pm_mut, x * d, y * d, w * d, h * d, d);
    }
    c.hit(LogicalRect::new(x, y, w, h), WorldMapHitTarget::PanelBlocker);

    let detail: Option<&WorldMapPinDetail> = snap.selected_pin_detail.as_ref();
    let pad = x + 18.0;
    let inner_w = w - 36.0;
    c.pill_button(
        LogicalRect::new(x + w - 42.0, y + 14.0, 26.0, 24.0),
        &tr(lang, "ui.wm.drawer.close"),
        false,
        None,
        WorldMapHitTarget::DrawerClose,
        11.0,
    );

    let Some(det) = detail else {
        c.text_trunc(
            &tr(lang, "ui.wm.drawer.guide_loading"),
            pad,
            y + 20.0,
            inner_w - 30.0,
            12.0,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Left,
        );
        return 0.0;
    };

    draw_category_icon_or_monogram(
        c,
        det.map_id,
        det.label_id.max(0) as u32,
        &det.category,
        pad + 18.0,
        y + 34.0,
        34.0,
        true,
        bank,
        has_assets,
        missing,
    );
    c.text_trunc(
        &det.category,
        pad + 42.0,
        y + 17.0,
        inner_w - 72.0,
        10.4,
        FontWeightRole::Semibold,
        ANTIQUE_GOLD,
        TextAlign::Left,
    );
    c.text_trunc(
        &det.title,
        pad + 42.0,
        y + 33.0,
        inner_w - 72.0,
        13.2,
        FontWeightRole::Bold,
        PARCHMENT_INK,
        TextAlign::Left,
    );

    let floor_txt = if !det.floor_name.is_empty() {
        det.floor_name.clone()
    } else if det.is_underground {
        tr(lang, "ui.wm.drawer.floor_underground")
    } else {
        tr(lang, "ui.wm.drawer.floor_surface")
    };
    let meta_coords = format!("({:.0}, {:.0}) · {floor_txt}", det.lat, det.lng);
    c.text_trunc(&meta_coords, pad, y + 60.0, inner_w, 10.6, FontWeightRole::Regular, TELEMETRY_CYAN, TextAlign::Left);
    let (live_mid, live_pos) = if let Some(ref lp) = ui.live_pose_override {
        (lp.map_id, lp.pos)
    } else {
        (snap.player_map_id, snap.player_pos)
    };
    if let Some((px, py)) = live_pos
        && snap.viewed_map_id == live_mid
    {
        let dist = (det.lng - px).hypot(det.lat - py);
        let dist_txt = tr_fmt(lang, "ui.wm.drawer.distance", &[("dist", &format!("{dist:.0} m"))]);
        c.text_trunc(&dist_txt, pad, y + 77.0, inner_w, 10.6, FontWeightRole::Regular, MUTED_INK, TextAlign::Left);
    }

    let btn_y = y + 100.0;
    let btn_w = (inner_w - 8.0) * 0.5;
    let mark_lbl = if det.marked {
        tr(lang, "ui.wm.drawer.unmark")
    } else {
        tr(lang, "ui.wm.drawer.mark")
    };
    c.pill_button(
        LogicalRect::new(pad, btn_y, btn_w, 28.0),
        &mark_lbl,
        !det.marked,
        None,
        WorldMapHitTarget::DrawerToggleMark(det.pin_id.clone()),
        11.2,
    );
    let lock_lbl = if det.locked {
        tr(lang, "ui.wm.drawer.unlock")
    } else {
        tr(lang, "ui.wm.drawer.lock")
    };
    c.pill_button(
        LogicalRect::new(pad + btn_w + 8.0, btn_y, btn_w, 28.0),
        &lock_lbl,
        det.locked,
        Some(if det.locked {
            LOCKED_TARGET_GOLD
        } else {
            HAIRLINE_GOLD
        }),
        WorldMapHitTarget::DrawerToggleLock(det.pin_id.clone()),
        11.2,
    );

    // Clipped scrollable Pin Detail body (guide image + full wrapped description).
    let body_top = btn_y + 42.0;
    let footer_reserve = 52.0;
    let body_h = (y + h - footer_reserve - body_top).max(60.0);
    let guide_pm: Option<Arc<Pixmap>> = if let Some(ref img_bytes) = det.guide_image_bytes {
        let img_key_len = img_bytes.len();
        let from_bank = {
            let b = bank.lock().unwrap_or_else(|e| e.into_inner());
            b.guide_image
                .as_ref()
                .filter(|(id, len, _)| id == &det.pin_id && *len == img_key_len)
                .map(|(_, _, p)| Arc::clone(p))
        };
        if let Some(p) = from_bank {
            wm_cache.guide_img_cache = Some((det.pin_id.clone(), img_key_len, Arc::clone(&p)));
            Some(p)
        } else if !has_assets {
            // Virtual/unit-test synchronous decode only (never stalls live Win32 UI thread).
            let cached_ok = wm_cache
                .guide_img_cache
                .as_ref()
                .filter(|(id, len, _)| id == &det.pin_id && *len == img_key_len)
                .map(|(_, _, p)| Arc::clone(p));
            if let Some(p) = cached_ok {
                Some(p)
            } else if let Some(dyn_img) = decode_bounded_image(img_bytes, 2048, 16 * 1024 * 1024)
                && let Some(pm_img) = rgba_image_to_pixmap(&dyn_img.to_rgba8())
            {
                let arc = Arc::new(pm_img);
                wm_cache.guide_img_cache = Some((det.pin_id.clone(), img_key_len, Arc::clone(&arc)));
                Some(arc)
            } else {
                wm_cache.guide_img_cache = None;
                None
            }
        } else {
            // Clear stale image from previous pin while background decoder runs.
            wm_cache.guide_img_cache = None;
            None
        }
    } else {
        wm_cache.guide_img_cache = None;
        None
    };
    let body_text = if det.guide_loading {
        tr(lang, "ui.wm.drawer.guide_loading")
    } else if det.guide_text.trim().is_empty() {
        tr(lang, "ui.wm.drawer.guide_empty")
    } else {
        det.guide_text.clone()
    };
    let show_img_skeleton = guide_pm.is_none() && (det.guide_loading || det.guide_image_bytes.is_some());
    let img_block_h = if guide_pm.is_some() || show_img_skeleton { 188.0 } else { 0.0 };
    let mut style = TextStyle::new(
        11.2 * d,
        FontWeightRole::Regular,
        if det.guide_text.trim().is_empty() {
            MUTED_INK
        } else {
            PARCHMENT_SECONDARY
        },
    )
    .with_line_height(15.5 * d);
    if lang == "zh-hans"
        && let Some(fam) = c.tr.sc_sans_family()
    {
        style = style.with_family(fam);
    }
    let measured_h_logical = c
        .tr
        .measure_text(&body_text, style, Some(inner_w * d), Wrap::Word, Ellipsize::None)
        .height
        / d;
    let content_h = img_block_h + measured_h_logical.max(32.0) + 22.0;
    let max_scroll = (content_h - body_h).max(0.0);
    let scroll_y = ui.drawer_scroll_y.clamp(0.0, max_scroll);
    let text_w = if max_scroll > 1.0 { inner_w - 10.0 } else { inner_w };

    if let Some(mut sub_pm) = reuse_pixmap(
        &mut wm_cache.drawer_sub_pixmap,
        (w * d).ceil().max(1.0) as u32,
        (body_h * d).ceil().max(1.0) as u32,
    ) {
        let mut sy = -scroll_y;
        let lx_in = 18.0;
        if let Some(gp) = guide_pm {
            let max_ih = 176.0;
            let iw = gp.width().max(1) as f32;
            let ih = gp.height().max(1) as f32;
            let fit = ((text_w * d) / iw).min((max_ih * d) / ih);
            let dw = iw * fit;
            let dh = ih * fit;
            let gx = lx_in * d + (text_w * d - dw) * 0.5;
            let gy = sy * d;
            {
                let mut sm = sub_pm.as_mut();
                fill_rounded_rect(&mut sm, lx_in * d, gy, text_w * d, max_ih * d, 8.0 * d, OBS_SURFACE_INSET);
                stroke_rounded_rect(&mut sm, [lx_in * d, gy, text_w * d, max_ih * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD);
            }
            let paint = PixmapPaint {
                opacity: 1.0,
                quality: FilterQuality::Bilinear,
                ..PixmapPaint::default()
            };
            let tf = Transform::from_scale(dw / iw, dh / ih).post_translate(gx, gy + (max_ih * d - dh) * 0.5);
            sub_pm.draw_pixmap(0, 0, (*gp).as_ref(), &paint, tf, None);
            sy += max_ih + 12.0;
        } else if show_img_skeleton {
            let max_ih = 176.0;
            let gy = sy * d;
            {
                let mut sm = sub_pm.as_mut();
                fill_rounded_rect(&mut sm, lx_in * d, gy, text_w * d, max_ih * d, 8.0 * d, OBS_SURFACE_INSET);
                stroke_rounded_rect(&mut sm, [lx_in * d, gy, text_w * d, max_ih * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD);
            }
            sy += max_ih + 12.0;
        }
        let mut sm = sub_pm.as_mut();
        let _ = c.tr.draw_text(
            &mut sm,
            &body_text,
            lx_in * d,
            sy * d,
            Some(text_w * d),
            TextAlign::Left,
            Wrap::Word,
            Ellipsize::None,
            style,
            TextEffect::None,
        );
        c.pm.draw_pixmap(
            (x * d).round() as i32,
            (body_top * d).round() as i32,
            sub_pm.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        wm_cache.drawer_sub_pixmap = Some(sub_pm);
    }
    if max_scroll > 1.0 {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(x + w - 10.0) * d, body_top * d, 5.0 * d, body_h * d],
            scroll_y * d,
            max_scroll * d,
            body_h * d,
            d,
        );
    }

    let foot_y = y + h - 44.0;
    let mut fx = pad;
    if let Some((idx, total)) = det.guide_suggestion
        && total > 1
    {
        let lbl = format!("{} ({idx}/{total})", tr(lang, "ui.wm.drawer.next_tip"));
        let w_tip = if det.guide_video_url.is_some() {
            btn_w
        } else {
            inner_w
        };
        c.pill_button(
            LogicalRect::new(fx, foot_y, w_tip, 26.0),
            &lbl,
            false,
            None,
            WorldMapHitTarget::DrawerNextTip(det.pin_id.clone()),
            10.5,
        );
        fx += w_tip + 8.0;
    }
    if let Some(ref url) = det.guide_video_url {
        let w_vid = if det.guide_suggestion.is_some_and(|(_, t)| t > 1) {
            btn_w
        } else {
            inner_w
        };
        c.pill_button(
            LogicalRect::new(fx, foot_y, w_vid, 26.0),
            &tr(lang, "ui.wm.drawer.open_video"),
            false,
            Some(TELEMETRY_CYAN),
            WorldMapHitTarget::DrawerOpenVideo(url.clone()),
            10.5,
        );
    }
    max_scroll
}

#[allow(clippy::too_many_arguments)]
fn render_settings_drawer(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    tab: SettingsTab,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    drawer_sub_pixmap: &mut Option<Pixmap>,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, x * d, y * d, w * d, h * d, 10.0 * d, OBS_SURFACE_HEAD);
        draw_double_bevel_sheet(&mut pm_mut, x * d, y * d, w * d, h * d, d);
    }
    c.hit(LogicalRect::new(x, y, w, h), WorldMapHitTarget::PanelBlocker);

    let pad = x + 14.0;
    let inner_w = w - 28.0;

    // Drawer Header + Close ×
    {
        let mut pm_mut = c.pm.as_mut();
        draw_gear_icon(&mut pm_mut, (pad + 9.0) * d, (y + 24.0) * d, 6.8 * d, ANTIQUE_GOLD, d);
    }
    c.text_trunc(
        &tr(lang, "ui.wm.drawer.settings_title"),
        pad + 22.0,
        y + 15.0,
        inner_w - 56.0,
        13.0,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Left,
    );
    c.pill_button(
        LogicalRect::new(x + w - 40.0, y + 12.0, 26.0, 24.0),
        &tr(lang, "ui.wm.drawer.close"),
        false,
        None,
        WorldMapHitTarget::DrawerClose,
        11.0,
    );

    // Compact Power & Actions Bar (Active | Standby | Quit ; Web Map | To Game).
    let py = y + 44.0;
    let p_w = (inner_w - 8.0) / 3.0;
    c.pill_button(
        LogicalRect::new(pad, py, p_w, 22.0),
        &tr(lang, "ui.cc.power.active"),
        snap.engine_active,
        None,
        WorldMapHitTarget::PowerActive,
        10.2,
    );
    c.pill_button(
        LogicalRect::new(pad + p_w + 4.0, py, p_w, 22.0),
        &tr(lang, "ui.cc.power.standby"),
        !snap.engine_active,
        None,
        WorldMapHitTarget::PowerStandby,
        10.2,
    );
    let quit_lbl = if ui.quit_confirm_armed {
        tr(lang, "ui.cc.power.quit_confirm")
    } else {
        tr(lang, "ui.cc.power.quit")
    };
    c.pill_button(
        LogicalRect::new(pad + (p_w + 4.0) * 2.0, py, p_w, 22.0),
        &quit_lbl,
        false,
        Some(if ui.quit_confirm_armed {
            CRIMSON_OFFLINE
        } else {
            HAIRLINE_GOLD
        }),
        WorldMapHitTarget::PowerQuit,
        10.2,
    );

    let ay = py + 26.0;
    let a_w = (inner_w - 6.0) * 0.5;
    c.pill_button(
        LogicalRect::new(pad, ay, a_w, 22.0),
        &tr(lang, "ui.cc.btn.open_web_map"),
        false,
        None,
        WorldMapHitTarget::OpenWebMap,
        10.2,
    );
    c.pill_button(
        LogicalRect::new(pad + a_w + 6.0, ay, a_w, 22.0),
        &tr(lang, "ui.cc.btn.switch_game"),
        true,
        None,
        WorldMapHitTarget::SwitchGame,
        10.2,
    );

    // Flush 3-Tab Bar (`Control` | `Hotkeys` | `Routes & Diag`).
    let ty = ay + 30.0;
    let tabs_h = 30.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_line(&mut pm_mut, (x + 2.0) * d, ty * d, (x + w - 2.0) * d, ty * d, 0.8 * d, HAIRLINE_GOLD);
        draw_line(&mut pm_mut, (x + 2.0) * d, (ty + tabs_h) * d, (x + w - 2.0) * d, (ty + tabs_h) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    let tab_defs = [
        (SettingsTab::Control, "ui.cc.tab.control"),
        (SettingsTab::Hotkeys, "ui.cc.tab.hotkeys"),
        (SettingsTab::RoutesDiag, "ui.cc.tab.routes_diag"),
    ];
    let tab_w = (w - 8.0) / 3.0;
    for (i, (t_id, key)) in tab_defs.iter().enumerate() {
        let tx = x + 4.0 + i as f32 * tab_w;
        let rect = LogicalRect::new(tx, ty, tab_w, tabs_h);
        let active = tab == *t_id;
        let target = WorldMapHitTarget::SettingsTab(*t_id);
        if active {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tab_w * d, tabs_h * d, 0.0, TAB_ACTIVE_WASH);
            draw_line(&mut pm_mut, (tx + 6.0) * d, (ty + tabs_h - 1.5) * d, (tx + tab_w - 6.0) * d, (ty + tabs_h - 1.5) * d, 2.0 * d, BRIGHT_GOLD);
        } else if c.is_hovered(&target) {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tab_w * d, tabs_h * d, 0.0, [0xFF, 0xFF, 0xFF, 0x0C]);
        }
        c.text_trunc(
            &tr(lang, key),
            tx + 4.0,
            ty + 8.0,
            tab_w - 8.0,
            10.5,
            FontWeightRole::Semibold,
            if active { PARCHMENT_INK } else { MUTED_INK },
            TextAlign::Center,
        );
        c.hit(rect, target);
    }

    // Inner scrollable tab viewport rendered via clipped sub-surface so scroll never bleeds.
    let body_y = ty + tabs_h + 6.0;
    let body_h = (y + h - body_y - 8.0).max(80.0);
    let content_h = match tab {
        SettingsTab::Control => (if snap.uipi_mismatch { 36.0 } else { 0.0 }) + 808.0,
        SettingsTab::Hotkeys => {
            let rows = snap.hotkeys.len().max(1).div_ceil(2);
            78.0 + rows as f32 * 56.0
        }
        SettingsTab::RoutesDiag => 500.0,
    };
    let max_scroll = (content_h - body_h).max(0.0);
    let scroll_y = ui.drawer_scroll_y.clamp(0.0, max_scroll);
    let inner_body_w = if max_scroll > 1.0 {
        inner_w - 10.0
    } else {
        inner_w
    };

    let sub_pw = (w * d).round().max(1.0) as u32;
    let sub_ph = (body_h * d).round().max(1.0) as u32;
    let Some(mut sub_pm) = reuse_pixmap(drawer_sub_pixmap, sub_pw, sub_ph) else {
        return max_scroll;
    };
    let mut sub_ctx = UiCtx {
        pm: &mut sub_pm,
        tr: c.tr,
        dpi: d,
        lang,
        hits: Vec::with_capacity(48),
        hovered: c.hovered,
        slider_track: None,
        ime_anchor: c.ime_anchor,
    };
    let local_x = 14.0;
    let sy = 4.0 - scroll_y;
    match tab {
        SettingsTab::Control => {
            render_control_tab(&mut sub_ctx, snap, local_x, inner_body_w, sy);
        }
        SettingsTab::Hotkeys => {
            render_hotkeys_tab(&mut sub_ctx, snap, ui, local_x, inner_body_w, sy);
        }
        SettingsTab::RoutesDiag => {
            render_routes_diag_tab(&mut sub_ctx, snap, ui, local_x, inner_body_w, sy);
        }
    }

    let sub_hits = sub_ctx.hits;
    let sub_slider = sub_ctx.slider_track;
    let sub_ime = sub_ctx.ime_anchor;

    c.pm.draw_pixmap(
        (x * d).round() as i32,
        (body_y * d).round() as i32,
        sub_pm.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    *drawer_sub_pixmap = Some(sub_pm);

    // Remap sub-surface hit regions clamped vertically to visible scroll viewport.
    for mut hr in sub_hits {
        let cy0 = hr.rect.y.max(0.0);
        let cy1 = (hr.rect.y + hr.rect.h).min(body_h);
        if cy1 <= cy0 + 1.0 {
            continue;
        }
        hr.rect.x += x;
        hr.rect.y = body_y + cy0;
        hr.rect.h = cy1 - cy0;
        c.hits.push(hr);
    }
    if let Some((slx, slw)) = sub_slider {
        c.slider_track = Some((slx + x, slw));
    }
    if ui.focused_input == Some(InputField::DiagNote) {
        c.ime_anchor = (sub_ime.0 + x, sub_ime.1 + body_y);
    }
    if max_scroll > 1.0 {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(x + w - 10.0) * d, body_y * d, 5.0 * d, body_h * d],
            scroll_y * d,
            max_scroll * d,
            body_h * d,
            d,
        );
    }
    max_scroll
}

fn render_switch_row(
    c: &mut UiCtx<'_>,
    x: f32,
    y: f32,
    w: f32,
    label: &str,
    on: bool,
    target: WorldMapHitTarget,
) {
    let d = c.dpi;
    let rect = LogicalRect::new(x, y, w, 28.0);
    let hov = c.is_hovered(&target);
    if hov {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, rect.x * d, rect.y * d, rect.w * d, rect.h * d, 6.0 * d, [0xFF, 0xFF, 0xFF, 0x0A]);
    }
    c.text_trunc(label, x + 6.0, y + 6.0, w - 52.0, 10.6, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    {
        let mut pm_mut = c.pm.as_mut();
        draw_concentric_switch(&mut pm_mut, [(x + w - 42.0) * d, (y + 4.0) * d, 36.0 * d, 19.0 * d], on, hov, d);
    }
    c.hit(rect, target);
}

fn render_control_tab(c: &mut UiCtx<'_>, snap: &WorldMapSnapshot, x: f32, w: f32, mut body_y: f32) {
    let d = c.dpi;
    let lang = c.lang;

    // Optional UIPI elevation warning banner
    if snap.uipi_mismatch {
        let br = LogicalRect::new(x, body_y, w, 28.0);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, br.x * d, br.y * d, br.w * d, br.h * d, 7.0 * d, [0x3D, 0x22, 0x16, 0xF0]);
            stroke_rounded_rect(&mut pm_mut, [br.x * d, br.y * d, br.w * d, br.h * d], 7.0 * d, 1.0 * d, AMBER_STANDBY);
        }
        c.text_trunc(
            &tr(lang, "ui.wm.ctrl.uipi_warning"),
            br.x + 10.0,
            br.y + 7.5,
            br.w - 20.0,
            9.4,
            FontWeightRole::Semibold,
            AMBER_STANDBY,
            TextAlign::Left,
        );
        body_y += 36.0;
    }

    // Sheet 1: Tracking & Overlays
    let s1_h = 528.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, body_y * d, w * d, s1_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (body_y + 28.0) * d, (x + w - 10.0) * d, (body_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.ctrl.section_tracking"), x + 12.0, body_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);

    let rx = x + 10.0;
    let row_w = w - 20.0;
    let mut ry = body_y + 34.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.no_browser_fallback"), snap.no_browser_fallback_enabled, WorldMapHitTarget::ToggleNoBrowserFallback);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.auto_sync"), snap.auto_sync_m, WorldMapHitTarget::ToggleAutoSync);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.minimap_360"), snap.minimap_tracking_enabled, WorldMapHitTarget::ToggleMinimap360);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.mini_hud"), snap.nav_hud_enabled, WorldMapHitTarget::ToggleMiniHud);
    ry += 32.0;
    c.text_trunc(&tr(lang, "ui.cc.ctrl.hud_pos"), rx + 6.0, ry + 6.0, row_w - 134.0, 10.2, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 126.0, ry + 2.0, 122.0, 22.0),
        &hud_pos_label(lang, &snap.nav_hud_position),
        false,
        None,
        WorldMapHitTarget::CycleHudPos,
        9.6,
    );
    ry += 28.0;
    let half_w = (row_w - 8.0) * 0.5;
    c.pill_button(
        LogicalRect::new(rx + 2.0, ry + 2.0, half_w, 22.0),
        &tr(lang, "ui.wm.ctrl.edit_layout"),
        false,
        None,
        WorldMapHitTarget::EditHudLayout,
        9.4,
    );
    c.pill_button(
        LogicalRect::new(rx + 6.0 + half_w, ry + 2.0, half_w - 2.0, 22.0),
        &tr(lang, "ui.cc.ctrl.reset_layout"),
        false,
        None,
        WorldMapHitTarget::ResetLayout,
        9.4,
    );
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.guide_card"), snap.guide_enabled, WorldMapHitTarget::ToggleGuideCard);
    ry += 30.0;
    c.text_trunc(&tr(lang, "ui.wm.ctrl.guide_zoom"), rx + 6.0, ry + 6.0, row_w - 126.0, 10.2, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 118.0, ry + 2.0, 114.0, 22.0),
        &guide_zoom_label(lang, &snap.guide_zoom_mode),
        false,
        None,
        WorldMapHitTarget::CycleGuideZoom,
        9.6,
    );
    ry += 28.0;
    c.text_trunc(&tr(lang, "ui.wm.ctrl.guide_source"), rx + 6.0, ry + 6.0, row_w - 126.0, 10.2, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 118.0, ry + 2.0, 114.0, 22.0),
        &guide_source_label(lang, &snap.guide_source),
        false,
        None,
        WorldMapHitTarget::CycleGuideSource,
        9.6,
    );
    ry += 28.0;
    c.text_trunc(&tr(lang, "ui.wm.ctrl.mmap_mode"), rx + 6.0, ry + 6.0, row_w - 126.0, 10.2, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 118.0, ry + 2.0, 114.0, 22.0),
        &mmap_mode_label(lang, &snap.mmap_overlay_mode),
        false,
        None,
        WorldMapHitTarget::CycleMmapMode,
        9.6,
    );
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.capture_visible"), snap.capture_visible, WorldMapHitTarget::ToggleCaptureVisible);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.combat_auto_fade"), snap.combat_auto_fade, WorldMapHitTarget::ToggleCombatAutoFade);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.video_follow"), snap.video_follow_enabled, WorldMapHitTarget::ToggleVideoFollow);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.live_radar"), snap.radar_enabled, WorldMapHitTarget::ToggleLiveRadar);
    ry += 30.0;
    // Radar Zoom & Opacity steppers
    c.text_trunc(&tr(lang, "ui.wm.ctrl.radar_zoom"), rx + 6.0, ry + 5.0, row_w - 116.0, 9.8, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(LogicalRect::new(rx + row_w - 108.0, ry + 2.0, 26.0, 21.0), "−", false, None, WorldMapHitTarget::RadarZoomStep(-1), 11.0);
    c.text_trunc(&format!("{:.2}", snap.radar_zoom), rx + row_w - 79.0, ry + 5.0, 48.0, 9.6, FontWeightRole::Semibold, BRIGHT_GOLD, TextAlign::Center);
    c.pill_button(LogicalRect::new(rx + row_w - 29.0, ry + 2.0, 26.0, 21.0), "+", false, None, WorldMapHitTarget::RadarZoomStep(1), 11.0);
    ry += 28.0;
    c.text_trunc(&tr(lang, "ui.wm.ctrl.radar_opacity"), rx + 6.0, ry + 5.0, row_w - 116.0, 9.8, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(LogicalRect::new(rx + row_w - 108.0, ry + 2.0, 26.0, 21.0), "−", false, None, WorldMapHitTarget::RadarOpacityStep(-1), 11.0);
    c.text_trunc(&format!("{}%", snap.radar_opacity.clamp(20, 100)), rx + row_w - 79.0, ry + 5.0, 48.0, 9.6, FontWeightRole::Semibold, BRIGHT_GOLD, TextAlign::Center);
    c.pill_button(LogicalRect::new(rx + row_w - 29.0, ry + 2.0, 26.0, 21.0), "+", false, None, WorldMapHitTarget::RadarOpacityStep(1), 11.0);

    // Sheet 2: Liyue Audio Cues
    let s2_y = body_y + s1_h + 10.0;
    let s2_h = 152.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, s2_y * d, w * d, s2_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (s2_y + 28.0) * d, (x + w - 10.0) * d, (s2_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.ctrl.section_audio"), x + 12.0, s2_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);

    render_switch_row(c, rx, s2_y + 34.0, row_w, &tr(lang, "ui.cc.ctrl.audio_master"), snap.audio_enabled, WorldMapHitTarget::ToggleAudioMaster);
    let vy = s2_y + 68.0;
    c.text_trunc(&tr(lang, "ui.cc.ctrl.audio_volume"), rx + 6.0, vy + 4.0, 56.0, 10.4, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    let sl_x = rx + 64.0;
    let sl_w = row_w - 166.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_slider(&mut pm_mut, sl_x * d, vy * d, sl_w * d, 22.0 * d, snap.audio_volume.clamp(0, 100) as f32 / 100.0, d);
    }
    c.slider_track = Some((sl_x, sl_w));
    c.hit(LogicalRect::new(sl_x - 6.0, vy, sl_w + 12.0, 22.0), WorldMapHitTarget::VolumeSlider);
    c.text_trunc(&format!("{}%", snap.audio_volume.clamp(0, 100)), sl_x + sl_w + 6.0, vy + 4.0, 34.0, 10.4, FontWeightRole::Semibold, BRIGHT_GOLD, TextAlign::Right);
    c.pill_button(
        LogicalRect::new(rx + row_w - 56.0, vy + 1.0, 54.0, 20.0),
        &tr(lang, "ui.cc.ctrl.test_sound"),
        false,
        None,
        WorldMapHitTarget::TestSound,
        10.0,
    );

    let cy = s2_y + 106.0;
    let cw = (row_w - 15.0) / 4.0;
    let cues = [
        ("ui.cc.ctrl.cue_success", snap.cue_success, "success"),
        ("ui.cc.ctrl.cue_info", snap.cue_info, "info"),
        ("ui.cc.ctrl.cue_warning", snap.cue_warning, "warning"),
        ("ui.cc.ctrl.cue_arrive", snap.cue_arrive, "arrive"),
    ];
    for (i, (key, on, cue_id)) in cues.iter().enumerate() {
        c.chip(
            LogicalRect::new(rx + i as f32 * (cw + 5.0), cy, cw, 26.0),
            &tr(lang, key),
            *on,
            WorldMapHitTarget::ToggleCue(cue_id),
            9.8,
        );
    }

    // Sheet 3: System & Companion (Borderless, App Update, Sync Map Data, Autostart, LAN Companion)
    let s3_y = s2_y + s2_h + 10.0;
    let s3_h = 164.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, s3_y * d, w * d, s3_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (s3_y + 28.0) * d, (x + w - 10.0) * d, (s3_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.wm.ctrl.section_tools"), x + 12.0, s3_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);

    let t_btn_y = s3_y + 36.0;
    let tw3 = (row_w - 10.0) / 3.0;
    c.pill_button(
        LogicalRect::new(rx, t_btn_y, tw3, 24.0),
        &tr(lang, "ui.wm.ctrl.launch_borderless"),
        false,
        None,
        WorldMapHitTarget::LaunchBorderless,
        9.0,
    );
    let upd_lbl = snap
        .app_update_label
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| tr(lang, "ui.wm.ctrl.check_update"));
    c.pill_button(
        LogicalRect::new(rx + tw3 + 5.0, t_btn_y, tw3, 24.0),
        &upd_lbl,
        snap.app_update_available,
        Some(if snap.app_update_available { EMERALD_ACTIVE } else { HAIRLINE_GOLD }),
        WorldMapHitTarget::CheckAppUpdate,
        9.0,
    );
    c.pill_button(
        LogicalRect::new(rx + (tw3 + 5.0) * 2.0, t_btn_y, tw3, 24.0),
        &tr(lang, "ui.wm.ctrl.sync_map_data"),
        false,
        None,
        WorldMapHitTarget::SyncMapData,
        9.0,
    );

    let auto_y = t_btn_y + 32.0;
    if snap.autostart_supported {
        render_switch_row(
            c,
            rx,
            auto_y,
            row_w,
            &tr(lang, "ui.wm.ctrl.autostart"),
            snap.autostart_enabled,
            WorldMapHitTarget::ToggleAutostart,
        );
    } else {
        let rect = LogicalRect::new(rx, auto_y, row_w, 28.0);
        let hov = c.is_hovered(&WorldMapHitTarget::ToggleAutostart);
        if hov {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, rect.x * d, rect.y * d, rect.w * d, rect.h * d, 6.0 * d, [0xFF, 0xFF, 0xFF, 0x06]);
        }
        c.text_trunc(&tr(lang, "ui.wm.ctrl.autostart"), rx + 6.0, auto_y + 6.0, row_w - 52.0, 10.6, FontWeightRole::Regular, MUTED_INK, TextAlign::Left);
        {
            let mut pm_mut = c.pm.as_mut();
            draw_concentric_switch(&mut pm_mut, [(rx + row_w - 42.0) * d, (auto_y + 4.0) * d, 36.0 * d, 19.0 * d], false, false, d);
        }
        c.hit(rect, WorldMapHitTarget::ToggleAutostart);
    }

    let lan_y = auto_y + 34.0;
    let lan_btn_lbl = if snap.lan_running {
        tr(lang, "ui.wm.ctrl.lan_stop")
    } else {
        tr(lang, "ui.wm.ctrl.lan_start")
    };
    c.text_trunc(&tr(lang, "ui.wm.ctrl.lan_title"), rx + 6.0, lan_y + 4.0, row_w - 110.0, 10.2, FontWeightRole::Semibold, PARCHMENT_INK, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 76.0, lan_y, 74.0, 22.0),
        &lan_btn_lbl,
        snap.lan_running,
        Some(if snap.lan_running { EMERALD_ACTIVE } else { HAIRLINE_GOLD }),
        WorldMapHitTarget::ToggleLanCompanion,
        9.4,
    );
    if snap.lan_running {
        let info = if !snap.lan_url.is_empty() {
            format!(
                "{} · PIN {} · {}",
                snap.lan_url,
                snap.lan_pin,
                tr_fmt(lang, "ui.wm.ctrl.lan_clients", &[("count", &snap.lan_clients.to_string())])
            )
        } else {
            tr_fmt(lang, "ui.wm.ctrl.lan_clients", &[("count", &snap.lan_clients.to_string())])
        };
        c.text_trunc(&info, rx + 6.0, lan_y + 28.0, row_w - 12.0, 9.0, FontWeightRole::Regular, TELEMETRY_CYAN, TextAlign::Left);
    }
}

fn render_hotkeys_tab(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    x: f32,
    w: f32,
    body_y: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let rows_cnt = snap.hotkeys.len().max(1).div_ceil(2);
    let sheet_h = 70.0 + rows_cnt as f32 * 56.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, body_y * d, w * d, sheet_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (body_y + 50.0) * d, (x + w - 10.0) * d, (body_y + 50.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.hk.title"), x + 12.0, body_y + 10.0, w - 122.0, 11.5, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    c.text_trunc(&tr(lang, "ui.cc.hk.hint"), x + 12.0, body_y + 28.0, w - 122.0, 9.6, FontWeightRole::Regular, MUTED_INK, TextAlign::Left);
    let reset_lbl = if ui.reset_hk_confirm_armed {
        tr(lang, "ui.cc.hk.reset_confirm")
    } else {
        tr(lang, "ui.cc.hk.reset_defaults")
    };
    c.pill_button(
        LogicalRect::new(x + w - 106.0, body_y + 12.0, 94.0, 24.0),
        &reset_lbl,
        false,
        Some(if ui.reset_hk_confirm_armed {
            CRIMSON_OFFLINE
        } else {
            HAIRLINE_GOLD
        }),
        WorldMapHitTarget::ResetHotkeys,
        10.0,
    );

    let cols = 2usize;
    let gap_x = 8.0;
    let cell_w = (w - 20.0 - gap_x) / cols as f32;
    let cell_h = 48.0;
    let gap_y = 8.0;
    for (idx, hk) in snap.hotkeys.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let cx = x + 10.0 + col as f32 * (cell_w + gap_x);
        let cy = body_y + 62.0 + row as f32 * (cell_h + gap_y);
        let rect = LogicalRect::new(cx, cy, cell_w, cell_h);
        let recording = ui.recording_hotkey.as_deref() == Some(hk.action.as_str());
        let target = WorldMapHitTarget::RecordHotkey(hk.action.clone());
        let hov = c.is_hovered(&target);
        let border = if recording || hk.severity == "error" {
            CRIMSON_OFFLINE
        } else if hk.severity == "warn" {
            AMBER_STANDBY
        } else if hov {
            HAIRLINE_GOLD_STRONG
        } else {
            HAIRLINE_GOLD
        };
        let dot_col = match hk.severity.as_str() {
            "error" => CRIMSON_OFFLINE,
            "warn" => AMBER_STANDBY,
            "info" => TELEMETRY_CYAN,
            _ => EMERALD_ACTIVE,
        };
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                cx * d,
                cy * d,
                cell_w * d,
                cell_h * d,
                7.0 * d,
                if recording {
                    TAB_ACTIVE_WASH
                } else if hov {
                    OBS_SURFACE_HOVER
                } else {
                    OBS_SURFACE_INSET
                },
            );
            stroke_rounded_rect(&mut pm_mut, [cx * d, cy * d, cell_w * d, cell_h * d], 7.0 * d, 1.0 * d, border);
            stroke_circle(&mut pm_mut, (cx + 10.0) * d, (cy + 14.0) * d, 3.0 * d, 1.3 * d, dot_col);
        }
        c.text_trunc(&hk.label, cx + 19.0, cy + 7.0, cell_w - 25.0, 9.8, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
        let key_txt = if recording {
            tr(lang, "ui.cc.hk.recording")
        } else if hk.binding.is_empty() {
            "—".to_owned()
        } else {
            hk.binding.clone()
        };
        c.text_trunc(
            &key_txt,
            cx + 10.0,
            cy + 25.0,
            cell_w - 20.0,
            10.8,
            FontWeightRole::Semibold,
            if recording { CRIMSON_OFFLINE } else { BRIGHT_GOLD },
            TextAlign::Left,
        );
        c.hit(rect, target);
    }
}

fn render_routes_diag_tab(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    x: f32,
    w: f32,
    body_y: f32,
) {
    let d = c.dpi;
    let lang = c.lang;

    // Sheet 1: Active Route + Saved Routes
    let s1_h = 148.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, body_y * d, w * d, s1_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (body_y + 28.0) * d, (x + w - 10.0) * d, (body_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.route.section_title"), x + 12.0, body_y + 8.0, w - 134.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(x + w - 118.0, body_y + 4.0, 108.0, 21.0),
        &tr(lang, "ui.wm.routes.open_hub"),
        true,
        None,
        WorldMapHitTarget::OpenRoutesCommunity,
        9.4,
    );
    let r_line = if let Some(ref title) = snap.active_route_title {
        let prog = tr_fmt(
            lang,
            "ui.cc.route.progress",
            &[
                ("section", &(snap.route_section_idx + 1).to_string()),
                ("sections", &snap.route_section_count.max(1).to_string()),
                ("done", &snap.route_done.to_string()),
                ("total", &snap.route_total.to_string()),
            ],
        );
        format!("{title} — {prog}")
    } else {
        tr(lang, "ui.cc.route.none_active")
    };
    c.text_trunc(&r_line, x + 12.0, body_y + 38.0, w - 24.0, 10.6, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    let mut saved_y = body_y + 66.0;
    if snap.active_route_title.is_some() {
        let rb_w = (w - 36.0) / 3.0;
        c.pill_button(LogicalRect::new(x + 12.0, body_y + 62.0, rb_w, 23.0), &tr(lang, "ui.cc.route.prev"), false, None, WorldMapHitTarget::RoutePrev, 10.2);
        c.pill_button(LogicalRect::new(x + 18.0 + rb_w, body_y + 62.0, rb_w, 23.0), &tr(lang, "ui.cc.route.next"), false, None, WorldMapHitTarget::RouteNext, 10.2);
        let clr_r_lbl = if ui.clear_route_confirm_armed {
            tr(lang, "ui.cc.route.clear_confirm")
        } else {
            tr(lang, "ui.cc.route.clear")
        };
        c.pill_button(
            LogicalRect::new(x + 24.0 + rb_w * 2.0, body_y + 62.0, rb_w, 23.0),
            &clr_r_lbl,
            false,
            Some(if ui.clear_route_confirm_armed {
                CRIMSON_OFFLINE
            } else {
                HAIRLINE_GOLD
            }),
            WorldMapHitTarget::RouteClear,
            10.2,
        );
        saved_y = body_y + 98.0;
    }
    let mut rx = x + 12.0;
    for (rid, title) in snap.saved_routes.iter().take(3) {
        let cw = (w - 34.0) / 3.0;
        if rx + cw > x + w - 8.0 {
            break;
        }
        c.chip(LogicalRect::new(rx, saved_y, cw, 28.0), title, false, WorldMapHitTarget::LoadSavedRoute(rid.clone()), 9.8);
        rx += cw + 5.0;
    }

    // Sheet 2: Zero-Login Sync Journal
    let s2_y = body_y + s1_h + 10.0;
    let s2_h = 136.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, s2_y * d, w * d, s2_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (s2_y + 28.0) * d, (x + w - 10.0) * d, (s2_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.sync.section_title"), x + 12.0, s2_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    let line = tr_fmt(
        lang,
        "ui.cc.sync.provider_line",
        &[
            ("provider", &snap.sync_account_badge),
            ("baseline", &snap.sync_baseline_count.to_string()),
            ("pending", &snap.sync_pending_ops.to_string()),
        ],
    );
    c.text_trunc(&line, x + 12.0, s2_y + 38.0, w - 24.0, 10.4, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    let sync_hint_key = if snap.sync_mismatch {
        "ui.wm.sync.hint_mismatch"
    } else if snap.sync_pending_ops > 0 {
        "ui.wm.sync.hint_pending"
    } else if snap.pin_source_mode == "browser_live" {
        "ui.wm.sync.hint_live"
    } else {
        "ui.wm.sync.hint_offline"
    };
    {
        let mut hint_st = TextStyle::new(9.5 * d, FontWeightRole::Regular, PARCHMENT_SECONDARY)
            .with_line_height(13.0 * d);
        if lang == "zh-hans"
            && let Some(fam) = c.tr.sc_sans_family()
        {
            hint_st = hint_st.with_family(fam);
        }
        let mut pm_mut = c.pm.as_mut();
        let _ = c.tr.draw_text(
            &mut pm_mut,
            &tr(lang, sync_hint_key),
            (x + 12.0) * d,
            (s2_y + 56.0) * d,
            Some((w - 24.0) * d),
            TextAlign::Left,
            Wrap::Word,
            Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(2)),
            hint_st,
            TextEffect::None,
        );
    }
    if snap.sync_pending_ops > 0 {
        let clr_p_lbl = if ui.clear_pending_confirm_armed {
            tr(lang, "ui.cc.sync.clear_confirm")
        } else {
            tr(lang, "ui.cc.sync.clear_pending")
        };
        c.pill_button(
            LogicalRect::new(x + 12.0, s2_y + 96.0, 146.0, 24.0),
            &clr_p_lbl,
            false,
            Some(if ui.clear_pending_confirm_armed || snap.sync_mismatch {
                AMBER_STANDBY
            } else {
                HAIRLINE_GOLD
            }),
            WorldMapHitTarget::ClearPendingSync,
            10.2,
        );
    } else {
        c.text_trunc(
            &tr(lang, "ui.wm.sync.synced_empty"),
            x + 12.0,
            s2_y + 100.0,
            w - 24.0,
            10.0,
            FontWeightRole::Semibold,
            EMERALD_ACTIVE,
            TextAlign::Left,
        );
    }

    // Sheet 3: Diagnostics v3
    let s3_y = s2_y + s2_h + 10.0;
    let s3_h = 188.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_double_bevel_sheet(&mut pm_mut, x * d, s3_y * d, w * d, s3_h * d, d);
        draw_line(&mut pm_mut, (x + 10.0) * d, (s3_y + 28.0) * d, (x + w - 10.0) * d, (s3_y + 28.0) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&tr(lang, "ui.cc.diag.section_title"), x + 12.0, s3_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);

    let note_rect = LogicalRect::new(x + 12.0, s3_y + 38.0, w - 24.0, 74.0);
    let note_focused = ui.focused_input == Some(InputField::DiagNote);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, note_rect.x * d, note_rect.y * d, note_rect.w * d, note_rect.h * d, 8.0 * d, OBS_SURFACE_INSET);
        stroke_rounded_rect(
            &mut pm_mut,
            [note_rect.x * d, note_rect.y * d, note_rect.w * d, note_rect.h * d],
            8.0 * d,
            1.1 * d,
            if note_focused {
                BRIGHT_GOLD
            } else {
                HAIRLINE_GOLD
            },
        );
    }
    let note_display = if ui.diag_note.is_empty() && ui.ime_composition.is_empty() {
        tr(lang, "ui.cc.diag.note_placeholder")
    } else {
        format!(
            "{}{}",
            ui.diag_note,
            if note_focused {
                ui.ime_composition.as_str()
            } else {
                ""
            }
        )
    };
    let mut note_style = TextStyle::new(
        10.6 * d,
        FontWeightRole::Regular,
        if ui.diag_note.is_empty() && ui.ime_composition.is_empty() {
            MUTED_INK
        } else {
            PARCHMENT_INK
        },
    )
    .with_line_height(14.5 * d);
    if lang == "zh-hans"
        && let Some(fam) = c.tr.sc_sans_family()
    {
        note_style = note_style.with_family(fam);
    }
    {
        let mut pm_mut = c.pm.as_mut();
        let _ = c.tr.draw_text(
            &mut pm_mut,
            &note_display,
            (note_rect.x + 10.0) * d,
            (note_rect.y + 8.0) * d,
            Some((note_rect.w - 20.0) * d),
            TextAlign::Left,
            Wrap::WordOrGlyph,
            Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(4)),
            note_style,
            TextEffect::None,
        );
    }
    if note_focused {
        c.ime_anchor = (note_rect.x + 10.0, note_rect.y + 26.0);
    }
    c.hit(note_rect, WorldMapHitTarget::FocusDiagNote);

    let by = s3_y + 124.0;
    let db_w = (w - 36.0) / 3.0;
    c.pill_button(LogicalRect::new(x + 12.0, by, db_w, 25.0), &tr(lang, "ui.cc.diag.capture_btn"), false, None, WorldMapHitTarget::DiagCapture, 10.0);
    c.pill_button(LogicalRect::new(x + 18.0 + db_w, by, db_w, 25.0), &tr(lang, "ui.cc.diag.save_zip_btn"), true, None, WorldMapHitTarget::DiagSaveZip, 10.0);
    c.pill_button(LogicalRect::new(x + 24.0 + db_w * 2.0, by, db_w, 25.0), &tr(lang, "ui.cc.diag.open_folder_btn"), false, None, WorldMapHitTarget::DiagOpenFolder, 10.0);

    if let Some(ref folder) = snap.last_diag_folder {
        let saved = tr_fmt(lang, "ui.cc.diag.saved_status", &[("folder", folder)]);
        c.text_trunc(&saved, x + 12.0, s3_y + 158.0, w - 24.0, 9.8, FontWeightRole::Semibold, EMERALD_ACTIVE, TextAlign::Left);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_routes_drawer(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    tab: RoutesDrawerTab,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    drawer_sub_pixmap: &mut Option<Pixmap>,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, x * d, y * d, w * d, h * d, 10.0 * d, OBS_SURFACE_HEAD);
        draw_double_bevel_sheet(&mut pm_mut, x * d, y * d, w * d, h * d, d);
    }
    c.hit(LogicalRect::new(x, y, w, h), WorldMapHitTarget::PanelBlocker);

    let pad = x + 12.0;
    let inner_w = w - 24.0;

    // Header: Title + Folder + Refresh + Close ×
    {
        let mut pm_mut = c.pm.as_mut();
        draw_four_point_star(&mut pm_mut, (pad + 7.0) * d, (y + 24.0) * d, 5.2 * d, BRIGHT_GOLD);
    }
    c.text_trunc(
        &tr(lang, "ui.wm.routes.title"),
        pad + 18.0,
        y + 15.0,
        inner_w - 156.0,
        12.8,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Left,
    );
    c.pill_button(
        LogicalRect::new(x + w - 154.0, y + 12.0, 54.0, 24.0),
        &tr(lang, "ui.wm.routes.open_folder"),
        false,
        None,
        WorldMapHitTarget::OpenRoutesFolder,
        9.4,
    );
    c.pill_button(
        LogicalRect::new(x + w - 96.0, y + 12.0, 52.0, 24.0),
        &tr(lang, "ui.wm.routes.refresh"),
        false,
        None,
        WorldMapHitTarget::RefreshRoutes,
        9.4,
    );
    c.pill_button(
        LogicalRect::new(x + w - 40.0, y + 12.0, 26.0, 24.0),
        &tr(lang, "ui.wm.drawer.close"),
        false,
        None,
        WorldMapHitTarget::DrawerClose,
        11.0,
    );

    // Compact Active Route Strip (when active) + Auto-Pass / Auto-Detour switches
    let mut cur_y = y + 42.0;
    if let Some(ref title) = snap.active_route_title {
        let strip_h = 54.0;
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                pad * d,
                cur_y * d,
                inner_w * d,
                strip_h * d,
                7.0 * d,
                OBS_SURFACE_RAISED,
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [pad * d, cur_y * d, inner_w * d, strip_h * d],
                7.0 * d,
                1.0 * d,
                BRIGHT_GOLD,
            );
        }
        let prog = tr_fmt(
            lang,
            "ui.cc.route.progress",
            &[
                ("section", &(snap.route_section_idx + 1).to_string()),
                ("sections", &snap.route_section_count.max(1).to_string()),
                ("done", &snap.route_done.to_string()),
                ("total", &snap.route_total.to_string()),
            ],
        );
        c.text_trunc(
            &format!("{title} · {prog}"),
            pad + 8.0,
            cur_y + 6.0,
            inner_w - 16.0,
            10.2,
            FontWeightRole::Semibold,
            BRIGHT_GOLD,
            TextAlign::Left,
        );
        let btn_y = cur_y + 26.0;
        let b_w = (inner_w - 37.0) / 6.0;
        c.pill_button(LogicalRect::new(pad + 6.0, btn_y, b_w, 22.0), &tr(lang, "ui.cc.route.prev"), false, None, WorldMapHitTarget::RoutePrev, 8.6);
        c.pill_button(LogicalRect::new(pad + 11.0 + b_w, btn_y, b_w, 22.0), &tr(lang, "ui.cc.route.next"), false, None, WorldMapHitTarget::RouteNext, 8.6);
        c.pill_button(LogicalRect::new(pad + 16.0 + b_w * 2.0, btn_y, b_w, 22.0), &tr(lang, "ui.wm.routes.save_active"), false, None, WorldMapHitTarget::SaveActiveRoute, 8.6);
        c.pill_button(LogicalRect::new(pad + 21.0 + b_w * 3.0, btn_y, b_w, 22.0), &tr(lang, "ui.wm.routes.export_btn"), false, None, WorldMapHitTarget::ExportActiveRoute { only_enabled: false }, 8.6);
        c.pill_button(LogicalRect::new(pad + 26.0 + b_w * 4.0, btn_y, b_w, 22.0), &tr(lang, "ui.wm.routes.reset_btn"), false, None, WorldMapHitTarget::ResetActiveRoute, 8.6);
        let clr_lbl = if ui.clear_route_confirm_armed {
            tr(lang, "ui.cc.route.clear_confirm")
        } else {
            tr(lang, "ui.cc.route.clear")
        };
        c.pill_button(
            LogicalRect::new(pad + 31.0 + b_w * 5.0, btn_y, b_w, 22.0),
            &clr_lbl,
            false,
            Some(if ui.clear_route_confirm_armed {
                CRIMSON_OFFLINE
            } else {
                HAIRLINE_GOLD
            }),
            WorldMapHitTarget::RouteClear,
            8.6,
        );
        cur_y += strip_h + 6.0;
    }

    // Auto-pass & Auto-detour switches
    render_switch_row(
        c,
        pad,
        cur_y,
        inner_w,
        &tr(lang, "ui.wm.routes.auto_pass"),
        snap.route_auto_pass_farm,
        WorldMapHitTarget::ToggleRouteAutoPass,
    );
    cur_y += 28.0;
    render_switch_row(
        c,
        pad,
        cur_y,
        inner_w,
        &tr(lang, "ui.wm.routes.auto_detour"),
        snap.route_auto_detour_nearby,
        WorldMapHitTarget::ToggleRouteAutoDetour,
    );
    cur_y += 30.0;

    // 3 Flush Tabs: Library | Import & Link | Community
    let tabs_h = 28.0;
    {
        let mut pm_mut = c.pm.as_mut();
        draw_line(&mut pm_mut, (x + 2.0) * d, cur_y * d, (x + w - 2.0) * d, cur_y * d, 0.8 * d, HAIRLINE_GOLD);
        draw_line(&mut pm_mut, (x + 2.0) * d, (cur_y + tabs_h) * d, (x + w - 2.0) * d, (cur_y + tabs_h) * d, 1.0 * d, HAIRLINE_GOLD);
    }
    let lib_lbl = if snap.saved_route_rows.is_empty() {
        tr(lang, "ui.wm.routes.tab_library")
    } else {
        format!("{} ({})", tr(lang, "ui.wm.routes.tab_library"), snap.saved_route_rows.len())
    };
    let imp_lbl = tr(lang, "ui.wm.routes.tab_import");
    let comm_lbl = tr(lang, "ui.wm.routes.tab_community");
    let tab_w = (w - 8.0) / 3.0;
    for (i, (t_id, lbl)) in [
        (RoutesDrawerTab::Library, lib_lbl.as_str()),
        (RoutesDrawerTab::Import, imp_lbl.as_str()),
        (RoutesDrawerTab::Community, comm_lbl.as_str()),
    ]
    .iter()
    .enumerate()
    {
        let tx = x + 4.0 + i as f32 * tab_w;
        let rect = LogicalRect::new(tx, cur_y, tab_w, tabs_h);
        let active = tab == *t_id;
        let target = WorldMapHitTarget::RoutesTab(*t_id);
        if active {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, tx * d, cur_y * d, tab_w * d, tabs_h * d, 0.0, TAB_ACTIVE_WASH);
            fill_rounded_rect(&mut pm_mut, tx * d, (cur_y + tabs_h - 2.2) * d, tab_w * d, 2.2 * d, 0.0, BRIGHT_GOLD);
        } else if c.is_hovered(&target) {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, tx * d, cur_y * d, tab_w * d, tabs_h * d, 0.0, [0xFF, 0xFF, 0xFF, 0x0B]);
        }
        c.text_trunc(
            lbl,
            tx + 4.0,
            cur_y + 7.5,
            tab_w - 8.0,
            9.8,
            FontWeightRole::Semibold,
            if active { BRIGHT_GOLD } else { PARCHMENT_SECONDARY },
            TextAlign::Center,
        );
        c.hit(rect, target);
    }

    // Scrollable clipped body sub-pixmap (zero overflow into header/tabs)
    let body_y = cur_y + tabs_h + 6.0;
    let body_h = (y + h - body_y - 10.0).max(80.0);

    let in_preview = tab == RoutesDrawerTab::Community
        && (snap.comm_preview_loading
            || snap.comm_preview.is_some()
            || snap.comm_preview_error.is_some());

    let filtered_saved: Vec<&super::layout::SavedRouteRow> = if tab == RoutesDrawerTab::Library {
        let q = fold_search_text(ui.effective_route_search_text().trim());
        snap.saved_route_rows
            .iter()
            .filter(|r| {
                q.is_empty()
                    || fold_search_text(&r.title).contains(&q)
                    || fold_search_text(&r.filename).contains(&q)
            })
            .collect()
    } else {
        Vec::new()
    };

    let content_h: f32 = match tab {
        RoutesDrawerTab::Library => {
            let mut ch = 36.0;
            if !snap.pins.is_empty() {
                ch += 34.0;
            }
            if snap.comm_download_title.is_some() || snap.comm_download_error.is_some() {
                ch += 32.0;
            }
            if filtered_saved.is_empty() {
                ch += 70.0;
            } else {
                ch += filtered_saved.len() as f32 * 68.0 + 12.0;
            }
            ch
        }
        RoutesDrawerTab::Import => 280.0,
        RoutesDrawerTab::Community => {
            if in_preview {
                let mut ch = 104.0;
                if let Some(ref prev) = snap.comm_preview {
                    for br in &prev.branches {
                        ch += 26.0 + br.segments.len() as f32 * 30.0 + 6.0;
                    }
                    ch += 42.0;
                } else {
                    ch += 60.0;
                }
                ch
            } else {
                let mut ch = 36.0 + 104.0 + 30.0 + 28.0;
                if snap.comm_download_title.is_some() || snap.comm_download_error.is_some() {
                    ch += 32.0;
                }
                if snap.comm_error.is_some() || snap.comm_search_hint.is_some() {
                    ch += 24.0;
                }
                if snap.comm_packs.is_empty() {
                    ch += 64.0;
                } else {
                    ch += snap.comm_packs.len() as f32 * 78.0 + 12.0;
                    if snap.comm_has_more {
                        ch += 34.0;
                    }
                }
                ch
            }
        }
    };

    let max_scroll = (content_h - body_h).max(0.0);
    let scroll_y = ui.drawer_scroll_y.clamp(0.0, max_scroll);
    let clip_w = (w * d).ceil().max(1.0) as u32;
    let clip_h = (body_h * d).ceil().max(1.0) as u32;
    if let Some(mut sub_pm) = reuse_pixmap(drawer_sub_pixmap, clip_w, clip_h) {
        let mut sub_ctx = UiCtx {
            pm: &mut sub_pm,
            tr: c.tr,
            dpi: d,
            lang,
            hits: Vec::with_capacity(48),
            hovered: c.hovered,
            slider_track: None,
            ime_anchor: (18.0, 22.0),
        };
        let sub_pad = 12.0;
        let sub_w = w - 28.0;
        let mut sy = 2.0 - scroll_y;

        // Shared download progress / error banner
        if let Some(ref dl_title) = snap.comm_download_title {
            let txt = tr_fmt(
                lang,
                "ui.wm.routes.downloading",
                &[
                    ("title", dl_title),
                    ("done", &snap.comm_download_done.to_string()),
                    ("total", &snap.comm_download_total.max(1).to_string()),
                ],
            );
            let br = LogicalRect::new(sub_pad, sy, sub_w, 24.0);
            {
                let mut pm_mut = sub_ctx.pm.as_mut();
                fill_rounded_rect(&mut pm_mut, br.x * d, br.y * d, br.w * d, br.h * d, 6.0 * d, [0x19, 0x2F, 0x3A, 0xEB]);
                stroke_rounded_rect(&mut pm_mut, [br.x * d, br.y * d, br.w * d, br.h * d], 6.0 * d, 0.9 * d, TELEMETRY_CYAN);
            }
            sub_ctx.text_trunc(&txt, br.x + 8.0, br.y + 5.0, br.w - 16.0, 9.6, FontWeightRole::Semibold, TELEMETRY_CYAN, TextAlign::Left);
            sy += 30.0;
        } else if let Some(ref err) = snap.comm_download_error {
            let br = LogicalRect::new(sub_pad, sy, sub_w, 24.0);
            {
                let mut pm_mut = sub_ctx.pm.as_mut();
                fill_rounded_rect(&mut pm_mut, br.x * d, br.y * d, br.w * d, br.h * d, 6.0 * d, [0x3A, 0x19, 0x1E, 0xEB]);
                stroke_rounded_rect(&mut pm_mut, [br.x * d, br.y * d, br.w * d, br.h * d], 6.0 * d, 0.9 * d, CRIMSON_OFFLINE);
            }
            sub_ctx.text_trunc(err, br.x + 8.0, br.y + 5.0, br.w - 16.0, 9.4, FontWeightRole::Semibold, CRIMSON_OFFLINE, TextAlign::Left);
            sy += 30.0;
        }

        match tab {
            RoutesDrawerTab::Library => {
                sy = render_route_search_bar(&mut sub_ctx, ui, sub_pad, sy, sub_w, false);

                if !snap.pins.is_empty() {
                    let tsp_lbl = tr_fmt(
                        lang,
                        "ui.wm.routes.build_tsp",
                        &[("count", &snap.pins.len().to_string())],
                    );
                    sub_ctx.pill_button(
                        LogicalRect::new(sub_pad, sy, sub_w, 26.0),
                        &tsp_lbl,
                        true,
                        None,
                        WorldMapHitTarget::BuildTspFromVisiblePins,
                        10.0,
                    );
                    sy += 34.0;
                }

                if filtered_saved.is_empty() {
                    let mut st = TextStyle::new(10.6 * d, FontWeightRole::Regular, MUTED_INK)
                        .with_line_height(15.0 * d);
                    if lang == "zh-hans"
                        && let Some(fam) = sub_ctx.tr.sc_sans_family()
                    {
                        st = st.with_family(fam);
                    }
                    let msg = tr(lang, "ui.wm.routes.empty_library");
                    let mut pm_mut = sub_ctx.pm.as_mut();
                    let _ = sub_ctx.tr.draw_text(
                        &mut pm_mut,
                        &msg,
                        (sub_pad + 8.0) * d,
                        (sy + 14.0) * d,
                        Some((sub_w - 16.0) * d),
                        TextAlign::Center,
                        Wrap::Word,
                        Ellipsize::None,
                        st,
                        TextEffect::None,
                    );
                } else {
                    for row in &filtered_saved {
                        let card_h = 62.0;
                        if sy + card_h >= -4.0 && sy <= body_h + 4.0 {
                            let cr = LogicalRect::new(sub_pad, sy, sub_w, card_h);
                            {
                                let mut pm_mut = sub_ctx.pm.as_mut();
                                fill_rounded_rect(
                                    &mut pm_mut,
                                    cr.x * d,
                                    cr.y * d,
                                    cr.w * d,
                                    cr.h * d,
                                    7.0 * d,
                                    if row.is_active { TAB_ACTIVE_WASH } else { OBS_SURFACE_INSET },
                                );
                                stroke_rounded_rect(
                                    &mut pm_mut,
                                    [cr.x * d, cr.y * d, cr.w * d, cr.h * d],
                                    7.0 * d,
                                    1.0 * d,
                                    if row.is_active { BRIGHT_GOLD } else { HAIRLINE_GOLD },
                                );
                            }
                            sub_ctx.text_trunc(
                                &row.title,
                                cr.x + 8.0,
                                cr.y + 6.0,
                                cr.w - 16.0,
                                10.6,
                                FontWeightRole::Semibold,
                                if row.is_active { BRIGHT_GOLD } else { PARCHMENT_INK },
                                TextAlign::Left,
                            );
                            let map_lbl = snap
                                .maps
                                .iter()
                                .find(|m| m.map_id == row.map_id)
                                .map(|m| m.label.as_str())
                                .unwrap_or("Teyvat");
                            let meta_txt = format!(
                                "{} · {} · {}/{}",
                                map_lbl, row.section_count, row.done_count, row.collectible_count
                            );
                            sub_ctx.text_trunc(
                                &meta_txt,
                                cr.x + 8.0,
                                cr.y + 22.0,
                                cr.w - 16.0,
                                9.2,
                                FontWeightRole::Regular,
                                MUTED_INK,
                                TextAlign::Left,
                            );
                            let by = cr.y + 36.0;
                            let run_lbl = if row.is_active {
                                tr(lang, "ui.wm.routes.active_badge")
                            } else {
                                tr(lang, "ui.wm.routes.load_btn")
                            };
                            sub_ctx.pill_button(
                                LogicalRect::new(cr.x + 8.0, by, 96.0, 21.0),
                                &run_lbl,
                                !row.is_active,
                                Some(if row.is_active { EMERALD_ACTIVE } else { BRIGHT_GOLD }),
                                WorldMapHitTarget::LoadSavedRoute(row.filename.clone()),
                                9.6,
                            );
                            sub_ctx.pill_button(
                                LogicalRect::new(cr.x + 110.0, by, 64.0, 21.0),
                                &tr(lang, "ui.wm.routes.reset_btn"),
                                false,
                                None,
                                WorldMapHitTarget::ResetSavedRoute(row.filename.clone()),
                                9.4,
                            );
                            let del_armed = ui.delete_route_confirm.as_deref() == Some(row.filename.as_str());
                            let del_lbl = if del_armed {
                                tr(lang, "ui.wm.routes.del_confirm")
                            } else {
                                tr(lang, "ui.wm.routes.del_btn")
                            };
                            sub_ctx.pill_button(
                                LogicalRect::new(cr.x + cr.w - 64.0, by, 56.0, 21.0),
                                &del_lbl,
                                false,
                                Some(if del_armed { CRIMSON_OFFLINE } else { HAIRLINE_GOLD }),
                                WorldMapHitTarget::DeleteSavedRoute(row.filename.clone()),
                                9.4,
                            );
                        }
                        sy += card_h + 6.0;
                    }
                }
            }
            RoutesDrawerTab::Import => {
                // Multi-file import card
                let c1 = LogicalRect::new(sub_pad, sy, sub_w, 86.0);
                {
                    let mut pm_mut = sub_ctx.pm.as_mut();
                    fill_rounded_rect(&mut pm_mut, c1.x * d, c1.y * d, c1.w * d, c1.h * d, 8.0 * d, OBS_SURFACE_INSET);
                    stroke_rounded_rect(&mut pm_mut, [c1.x * d, c1.y * d, c1.w * d, c1.h * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD);
                }
                sub_ctx.text_trunc(
                    &tr(lang, "ui.wm.routes.import_files_title"),
                    c1.x + 10.0,
                    c1.y + 8.0,
                    c1.w - 20.0,
                    10.8,
                    FontWeightRole::Semibold,
                    BRIGHT_GOLD,
                    TextAlign::Left,
                );
                sub_ctx.text_trunc(
                    &tr(lang, "ui.wm.routes.import_files_desc"),
                    c1.x + 10.0,
                    c1.y + 26.0,
                    c1.w - 20.0,
                    9.4,
                    FontWeightRole::Regular,
                    PARCHMENT_SECONDARY,
                    TextAlign::Left,
                );
                sub_ctx.pill_button(
                    LogicalRect::new(c1.x + 10.0, c1.y + 48.0, c1.w - 20.0, 28.0),
                    &tr(lang, "ui.wm.routes.import_files_btn"),
                    true,
                    Some(BRIGHT_GOLD),
                    WorldMapHitTarget::ImportRouteFiles,
                    10.0,
                );
                sy += 96.0;

                // HoYoLAB share URL card
                let c2 = LogicalRect::new(sub_pad, sy, sub_w, 108.0);
                {
                    let mut pm_mut = sub_ctx.pm.as_mut();
                    fill_rounded_rect(&mut pm_mut, c2.x * d, c2.y * d, c2.w * d, c2.h * d, 8.0 * d, OBS_SURFACE_INSET);
                    stroke_rounded_rect(&mut pm_mut, [c2.x * d, c2.y * d, c2.w * d, c2.h * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD);
                }
                sub_ctx.text_trunc(
                    &tr(lang, "ui.wm.routes.import_url_title"),
                    c2.x + 10.0,
                    c2.y + 8.0,
                    c2.w - 20.0,
                    10.8,
                    FontWeightRole::Semibold,
                    BRIGHT_GOLD,
                    TextAlign::Left,
                );
                let url_rect = LogicalRect::new(c2.x + 10.0, c2.y + 30.0, c2.w - 20.0, 28.0);
                let url_focused = ui.focused_input == Some(InputField::RouteShareUrl);
                {
                    let mut pm_mut = sub_ctx.pm.as_mut();
                    fill_rounded_rect(&mut pm_mut, url_rect.x * d, url_rect.y * d, url_rect.w * d, url_rect.h * d, 6.0 * d, [0x0F, 0x12, 0x18, 0xF5]);
                    stroke_rounded_rect(
                        &mut pm_mut,
                        [url_rect.x * d, url_rect.y * d, url_rect.w * d, url_rect.h * d],
                        6.0 * d,
                        1.0 * d,
                        if url_focused { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG },
                    );
                }
                let eff_url = ui.effective_route_share_url_text();
                let disp_url = if eff_url.is_empty() && !url_focused {
                    tr(lang, "ui.wm.routes.import_url_placeholder")
                } else {
                    format_input_display(
                        &ui.route_share_url_query,
                        if url_focused { ui.ime_composition.as_str() } else { "" },
                        url_focused,
                        ui.input_caret,
                        38,
                    )
                };
                sub_ctx.text_trunc(
                    &disp_url,
                    url_rect.x + 8.0,
                    url_rect.y + 7.0,
                    url_rect.w - if eff_url.is_empty() { 16.0 } else { 30.0 },
                    9.6,
                    FontWeightRole::Regular,
                    if eff_url.is_empty() { MUTED_INK } else { PARCHMENT_INK },
                    TextAlign::Left,
                );
                if url_focused {
                    sub_ctx.ime_anchor = (url_rect.x + 12.0, url_rect.y + 24.0);
                }
                sub_ctx.hit(url_rect.clone(), WorldMapHitTarget::FocusRouteShareUrl);
                if !eff_url.is_empty() {
                    sub_ctx.pill_button(
                        LogicalRect::new(url_rect.x + url_rect.w - 22.0, url_rect.y + 5.0, 18.0, 18.0),
                        "×",
                        false,
                        None,
                        WorldMapHitTarget::ClearRouteShareUrl,
                        9.6,
                    );
                }
                sub_ctx.pill_button(
                    LogicalRect::new(c2.x + 10.0, c2.y + 68.0, c2.w - 20.0, 28.0),
                    &tr(lang, "ui.wm.routes.import_url_btn"),
                    !eff_url.trim().is_empty(),
                    Some(if !eff_url.trim().is_empty() { TELEMETRY_CYAN } else { HAIRLINE_GOLD }),
                    WorldMapHitTarget::ImportRouteShareUrl,
                    10.0,
                );
                sy += 118.0;

                if let Some(ref exp_msg) = snap.route_export_status {
                    sub_ctx.text_trunc(
                        exp_msg,
                        sub_pad + 4.0,
                        sy,
                        sub_w - 8.0,
                        9.4,
                        FontWeightRole::Semibold,
                        EMERALD_ACTIVE,
                        TextAlign::Left,
                    );
                }
            }
            RoutesDrawerTab::Community if in_preview => {
                sub_ctx.pill_button(
                    LogicalRect::new(sub_pad, sy, 86.0, 24.0),
                    &tr(lang, "ui.wm.routes.preview_back"),
                    false,
                    None,
                    WorldMapHitTarget::CommPreviewBack,
                    9.8,
                );
                if let Some(ref prev) = snap.comm_preview {
                    sub_ctx.text_trunc(
                        &prev.title,
                        sub_pad + 94.0,
                        sy + 5.0,
                        sub_w - 94.0,
                        10.8,
                        FontWeightRole::Semibold,
                        BRIGHT_GOLD,
                        TextAlign::Left,
                    );
                }
                sy += 30.0;

                if snap.comm_preview_loading {
                    sub_ctx.text_trunc(
                        &tr(lang, "ui.wm.routes.loading"),
                        sub_pad,
                        sy + 10.0,
                        sub_w,
                        10.6,
                        FontWeightRole::Regular,
                        TELEMETRY_CYAN,
                        TextAlign::Center,
                    );
                } else if let Some(ref err) = snap.comm_preview_error {
                    sub_ctx.text_trunc(err, sub_pad, sy + 10.0, sub_w, 10.0, FontWeightRole::Semibold, CRIMSON_OFFLINE, TextAlign::Left);
                } else if let Some(ref prev) = snap.comm_preview {
                    let pack_key = format!("{}:{}", prev.source, prev.pack_id);
                    let sel_paths = ui.collect_preview_selected_paths(prev);
                    let pw = (sub_w - 10.0) / 3.0;
                    sub_ctx.chip(LogicalRect::new(sub_pad, sy, pw, 22.0), &tr(lang, "ui.wm.routes.pick_rec"), false, WorldMapHitTarget::CommPreviewPreset(0), 9.4);
                    sub_ctx.chip(LogicalRect::new(sub_pad + pw + 5.0, sy, pw, 22.0), &tr(lang, "ui.wm.routes.pick_all"), false, WorldMapHitTarget::CommPreviewPreset(1), 9.4);
                    sub_ctx.chip(LogicalRect::new(sub_pad + (pw + 5.0) * 2.0, sy, pw, 22.0), &tr(lang, "ui.wm.routes.pick_none"), false, WorldMapHitTarget::CommPreviewPreset(2), 9.4);
                    sy += 28.0;

                    let dl_lbl = tr_fmt(
                        lang,
                        "ui.wm.routes.download_selected",
                        &[("count", &sel_paths.len().to_string())],
                    );
                    sub_ctx.pill_button(
                        LogicalRect::new(sub_pad, sy, sub_w, 26.0),
                        &dl_lbl,
                        !sel_paths.is_empty(),
                        None,
                        WorldMapHitTarget::CommPreviewDownloadSelected,
                        10.2,
                    );
                    sy += 34.0;

                    for br in &prev.branches {
                        if sy + 24.0 >= -4.0 && sy <= body_h + 4.0 {
                            sub_ctx.text_trunc(
                                &br.label,
                                sub_pad + 4.0,
                                sy + 4.0,
                                sub_w - 8.0,
                                10.2,
                                FontWeightRole::Semibold,
                                ANTIQUE_GOLD,
                                TextAlign::Left,
                            );
                        }
                        sy += 24.0;
                        for seg in &br.segments {
                            let row_h = 26.0;
                            if sy + row_h >= -4.0 && sy <= body_h + 4.0 {
                                let checked = ui.preview_segment_selected(&pack_key, &seg.rel_path, seg.default_selected);
                                let sr = LogicalRect::new(sub_pad, sy, sub_w, row_h);
                                let tgt = WorldMapHitTarget::CommPreviewTogglePath(seg.rel_path.clone());
                                let hov = sub_ctx.is_hovered(&tgt);
                                {
                                    let mut pm_mut = sub_ctx.pm.as_mut();
                                    fill_rounded_rect(
                                        &mut pm_mut,
                                        sr.x * d,
                                        sr.y * d,
                                        sr.w * d,
                                        sr.h * d,
                                        5.0 * d,
                                        if checked {
                                            TAB_ACTIVE_WASH
                                        } else if hov {
                                            OBS_SURFACE_HOVER
                                        } else {
                                            OBS_SURFACE_INSET
                                        },
                                    );
                                    stroke_rounded_rect(
                                        &mut pm_mut,
                                        [sr.x * d, sr.y * d, sr.w * d, sr.h * d],
                                        5.0 * d,
                                        0.9 * d,
                                        if checked { BRIGHT_GOLD } else { HAIRLINE_GOLD },
                                    );
                                }
                                let mark = if checked { "✓" } else { "○" };
                                sub_ctx.text_trunc(
                                    mark,
                                    sr.x + 7.0,
                                    sr.y + 5.0,
                                    14.0,
                                    10.2,
                                    FontWeightRole::Bold,
                                    if checked { BRIGHT_GOLD } else { MUTED_INK },
                                    TextAlign::Left,
                                );
                                let seg_txt = if seg.spot_count_hint > 0 {
                                    format!("{} ({})", seg.label, seg.spot_count_hint)
                                } else {
                                    seg.label.clone()
                                };
                                sub_ctx.text_trunc(
                                    &seg_txt,
                                    sr.x + 22.0,
                                    sr.y + 6.0,
                                    sr.w - 28.0,
                                    9.8,
                                    FontWeightRole::Regular,
                                    if checked { PARCHMENT_INK } else { PARCHMENT_SECONDARY },
                                    TextAlign::Left,
                                );
                                sub_ctx.hit(sr, tgt);
                            }
                            sy += row_h + 4.0;
                        }
                        sy += 4.0;
                    }
                }
            }
            RoutesDrawerTab::Community => {
                sy = render_route_search_bar(&mut sub_ctx, ui, sub_pad, sy, sub_w, true);

                let cats = [
                    ("all", "ui.wm.routes.cat_all"),
                    ("oculi", "ui.wm.routes.cat_oculi"),
                    ("artifacts", "ui.wm.routes.cat_artifacts"),
                    ("mora", "ui.wm.routes.cat_mora"),
                    ("specialties", "ui.wm.routes.cat_specialties"),
                    ("monsters", "ui.wm.routes.cat_monsters"),
                    ("minerals", "ui.wm.routes.cat_minerals"),
                    ("ingredients", "ui.wm.routes.cat_ingredients"),
                    ("hoyolab", "ui.wm.routes.cat_hoyolab"),
                    ("other", "ui.wm.routes.cat_other"),
                ];
                let cw = (sub_w - 8.0) / 3.0;
                for (i, (cid, key)) in cats.iter().enumerate() {
                    let col = i % 3;
                    let row = i / 3;
                    let cx = sub_pad + col as f32 * (cw + 4.0);
                    let cy = sy + row as f32 * 25.0;
                    sub_ctx.chip(
                        LogicalRect::new(cx, cy, cw, 22.0),
                        &tr(lang, key),
                        ui.comm_category == *cid,
                        WorldMapHitTarget::SetCommCategory((*cid).to_owned()),
                        9.4,
                    );
                }
                sy += 104.0;
                render_switch_row(
                    &mut sub_ctx,
                    sub_pad,
                    sy,
                    sub_w,
                    &tr(lang, "ui.wm.routes.skip_marked"),
                    snap.comm_skip_marked,
                    WorldMapHitTarget::ToggleCommSkipMarked,
                );
                sy += 30.0;

                let map_lbl = if ui.comm_current_map_only {
                    tr_fmt(lang, "ui.wm.routes.map_current", &[("map", &snap.current_map_name)])
                } else {
                    tr(lang, "ui.wm.routes.map_all")
                };
                sub_ctx.chip(
                    LogicalRect::new(sub_pad, sy, 132.0, 22.0),
                    &map_lbl,
                    ui.comm_current_map_only,
                    WorldMapHitTarget::ToggleCommCurrentMapOnly,
                    9.4,
                );
                let cnt_txt = if snap.comm_total_count > 0 {
                    format!("{}/{}", snap.comm_packs.len(), snap.comm_total_count)
                } else {
                    String::new()
                };
                sub_ctx.text_trunc(&cnt_txt, sub_pad + 138.0, sy + 4.0, sub_w - 140.0, 9.4, FontWeightRole::Regular, MUTED_INK, TextAlign::Right);
                sy += 28.0;

                if let Some(ref err) = snap.comm_error {
                    sub_ctx.text_trunc(err, sub_pad, sy, sub_w, 9.4, FontWeightRole::Semibold, AMBER_STANDBY, TextAlign::Left);
                    sy += 20.0;
                } else if let Some(ref hint) = snap.comm_search_hint {
                    sub_ctx.text_trunc(hint, sub_pad, sy, sub_w, 9.2, FontWeightRole::Regular, TELEMETRY_CYAN, TextAlign::Left);
                    sy += 20.0;
                }

                if snap.comm_loading && snap.comm_packs.is_empty() {
                    sub_ctx.text_trunc(
                        &tr(lang, "ui.wm.routes.loading"),
                        sub_pad,
                        sy + 14.0,
                        sub_w,
                        10.6,
                        FontWeightRole::Regular,
                        TELEMETRY_CYAN,
                        TextAlign::Center,
                    );
                } else if snap.comm_packs.is_empty() {
                    sub_ctx.text_trunc(
                        &tr(lang, "ui.wm.routes.empty_comm"),
                        sub_pad,
                        sy + 14.0,
                        sub_w,
                        10.6,
                        FontWeightRole::Regular,
                        MUTED_INK,
                        TextAlign::Center,
                    );
                } else {
                    for (idx, pack) in snap.comm_packs.iter().enumerate() {
                        let card_h = 72.0;
                        if sy + card_h >= -4.0 && sy <= body_h + 4.0 {
                            let cr = LogicalRect::new(sub_pad, sy, sub_w, card_h);
                            {
                                let mut pm_mut = sub_ctx.pm.as_mut();
                                fill_rounded_rect(&mut pm_mut, cr.x * d, cr.y * d, cr.w * d, cr.h * d, 7.0 * d, OBS_SURFACE_INSET);
                                stroke_rounded_rect(
                                    &mut pm_mut,
                                    [cr.x * d, cr.y * d, cr.w * d, cr.h * d],
                                    7.0 * d,
                                    0.9 * d,
                                    if pack.cached { EMERALD_ACTIVE } else { HAIRLINE_GOLD },
                                );
                            }
                            sub_ctx.text_trunc(
                                &pack.title,
                                cr.x + 8.0,
                                cr.y + 6.0,
                                cr.w - 64.0,
                                10.4,
                                FontWeightRole::Semibold,
                                PARCHMENT_INK,
                                TextAlign::Left,
                            );
                            let src_badge = if pack.source == "hoyolab" { "HoYo" } else { "BGI" };
                            sub_ctx.text_trunc(
                                src_badge,
                                cr.x + cr.w - 52.0,
                                cr.y + 7.0,
                                44.0,
                                9.0,
                                FontWeightRole::Semibold,
                                if pack.source == "hoyolab" { TELEMETRY_CYAN } else { ANTIQUE_GOLD },
                                TextAlign::Right,
                            );
                            let sub_line = if !pack.subtitle.is_empty() {
                                pack.subtitle.clone()
                            } else {
                                format!("{} · {}", pack.category, pack.section_hint.max(1))
                            };
                            sub_ctx.text_trunc(
                                &sub_line,
                                cr.x + 8.0,
                                cr.y + 23.0,
                                cr.w - 16.0,
                                9.1,
                                FontWeightRole::Regular,
                                MUTED_INK,
                                TextAlign::Left,
                            );
                            let by = cr.y + 44.0;
                            let show_preview = pack.has_branches || pack.section_hint > 1;
                            if show_preview {
                                let bw = (cr.w - 22.0) * 0.5;
                                sub_ctx.pill_button(
                                    LogicalRect::new(cr.x + 8.0, by, bw, 22.0),
                                    &tr(lang, "ui.wm.routes.download_btn"),
                                    true,
                                    None,
                                    WorldMapHitTarget::CommDownloadPack(idx),
                                    9.6,
                                );
                                sub_ctx.pill_button(
                                    LogicalRect::new(cr.x + 14.0 + bw, by, bw, 22.0),
                                    &tr(lang, "ui.wm.routes.preview_btn"),
                                    false,
                                    None,
                                    WorldMapHitTarget::CommPreviewPack(idx),
                                    9.6,
                                );
                            } else {
                                sub_ctx.pill_button(
                                    LogicalRect::new(cr.x + 8.0, by, cr.w - 16.0, 22.0),
                                    &tr(lang, "ui.wm.routes.download_btn"),
                                    true,
                                    None,
                                    WorldMapHitTarget::CommDownloadPack(idx),
                                    9.6,
                                );
                            }
                        }
                        sy += card_h + 6.0;
                    }
                    if snap.comm_has_more {
                        let more_lbl = tr_fmt(
                            lang,
                            "ui.wm.routes.load_more",
                            &[
                                ("shown", &snap.comm_packs.len().to_string()),
                                ("total", &snap.comm_total_count.max(snap.comm_packs.len()).to_string()),
                            ],
                        );
                        sub_ctx.pill_button(
                            LogicalRect::new(sub_pad, sy + 2.0, sub_w, 26.0),
                            &more_lbl,
                            false,
                            Some(HAIRLINE_GOLD_STRONG),
                            WorldMapHitTarget::CommLoadMore,
                            10.0,
                        );
                    }
                }
            }
        }

        let sub_hits = sub_ctx.hits;
        let sub_ime = sub_ctx.ime_anchor;
        let paint = PixmapPaint {
            opacity: 1.0,
            quality: FilterQuality::Nearest,
            ..PixmapPaint::default()
        };
        c.pm.draw_pixmap(
            (x * d).round() as i32,
            (body_y * d).round() as i32,
            sub_pm.as_ref(),
            &paint,
            Transform::identity(),
            None,
        );
        *drawer_sub_pixmap = Some(sub_pm);
        for mut hr in sub_hits {
            let cy0 = hr.rect.y.max(0.0);
            let cy1 = (hr.rect.y + hr.rect.h).min(body_h);
            if cy1 > cy0 + 1.0 {
                hr.rect.x += x;
                hr.rect.y = body_y + cy0;
                hr.rect.h = cy1 - cy0;
                c.hits.push(hr);
            }
        }
        if ui.focused_input == Some(InputField::RouteSearch) {
            c.ime_anchor = (sub_ime.0 + x, sub_ime.1 + body_y);
        }
    }

    if max_scroll > 1.0 {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(x + w - 9.0) * d, body_y * d, 5.0 * d, body_h * d],
            scroll_y * d,
            max_scroll * d,
            body_h * d,
            d,
        );
    }
    max_scroll
}

fn render_route_search_bar(
    c: &mut UiCtx<'_>,
    ui: &WorldMapUiState,
    x: f32,
    y: f32,
    w: f32,
    show_go_btn: bool,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    let focused = ui.focused_input == Some(InputField::RouteSearch);
    let go_w = if show_go_btn { 44.0 } else { 0.0 };
    let input_w = if show_go_btn { w - go_w - 5.0 } else { w };
    let rect = LogicalRect::new(x, y, input_w, 28.0);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, rect.x * d, rect.y * d, rect.w * d, rect.h * d, 7.0 * d, OBS_SURFACE_INSET);
        stroke_rounded_rect(
            &mut pm_mut,
            [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
            7.0 * d,
            1.1 * d,
            if focused { BRIGHT_GOLD } else { HAIRLINE_GOLD },
        );
    }
    let eff = ui.effective_route_search_text();
    let display = if eff.is_empty() && !focused {
        tr(lang, "ui.wm.routes.search_placeholder")
    } else {
        format_input_display(
            &ui.route_search_query,
            if focused { ui.ime_composition.as_str() } else { "" },
            focused,
            ui.input_caret,
            32,
        )
    };
    c.text_trunc(
        &display,
        rect.x + 8.0,
        rect.y + 7.0,
        rect.w - if eff.is_empty() { 16.0 } else { 32.0 },
        10.2,
        FontWeightRole::Regular,
        if eff.is_empty() { MUTED_INK } else { PARCHMENT_INK },
        TextAlign::Left,
    );
    if focused {
        c.ime_anchor = (rect.x + 12.0, rect.y + 24.0);
    }
    c.hit(rect, WorldMapHitTarget::FocusRouteSearch);
    if !eff.is_empty() {
        c.pill_button(
            LogicalRect::new(x + input_w - 22.0, y + 4.0, 18.0, 20.0),
            "×",
            false,
            None,
            WorldMapHitTarget::ClearRouteSearch,
            10.0,
        );
    }
    if show_go_btn {
        c.pill_button(
            LogicalRect::new(x + input_w + 5.0, y, go_w, 28.0),
            &tr(lang, "ui.wm.routes.search_btn"),
            true,
            None,
            WorldMapHitTarget::SubmitRouteSearch,
            9.8,
        );
    }
    y + 34.0
}

#[allow(clippy::too_many_arguments)]
pub fn render_world_map_png(
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
    logical_h: f32,
    dpi_scale: f32,
    assets: Option<&dyn RadarAssetSource>,
) -> HudResult<Vec<u8>> {
    let mut fonts = HudFonts::new();
    let mut theme = ThemeAssets::new();
    let mut cache = WorldMapAssetsCache::new();
    let bank = Mutex::new(DecodedAssetBank::with_limits(
        384,
        112 * 1024 * 1024,
        512,
        16 * 1024 * 1024,
        4,
        32 * 1024 * 1024,
    ));
    let out = render_world_map(
        snap,
        ui,
        logical_w,
        logical_h,
        dpi_scale,
        assets,
        &bank,
        &mut cache,
        &mut theme,
        &mut fonts,
        None,
    )?;
    out.pixmap
        .encode_png()
        .map_err(|e| crate::HudError::PngEncode(e.to_string()))
}

/// Renders HoYoLAB-style outer vertical Active-Categories Cart Rail with prominent `★`/`☆` Focus Stars.
#[allow(clippy::too_many_arguments)]
fn render_active_categories_rail(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_h: f32,
    bank: &Mutex<DecodedAssetBank>,
    has_assets: bool,
    missing: &mut Option<MissingAssetCallbacks<'_>>,
    ox_l: f32,
    oy_l: f32,
) -> f32 {
    let selected_items: Vec<&super::layout::PinCategoryItem> = snap
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .filter(|it| it.selected && it.label_id > 0)
        .collect();
    if selected_items.is_empty() {
        return 0.0;
    }
    let d = c.dpi;
    let rx = (if ui.sidebar_collapsed {
        SIDEBAR_MARGIN
    } else {
        SIDEBAR_MARGIN + SIDEBAR_W + 6.0
    }) - ox_l;
    let ry = (SIDEBAR_MARGIN + 52.0) - oy_l;
    let max_rail_h = (logical_h - (SIDEBAR_MARGIN + 52.0) - 18.0).max(60.0);
    let item_step = 42.0;
    let content_h = selected_items.len() as f32 * item_step + 10.0;
    let rh = content_h.min(max_rail_h);
    let max_scroll = (content_h - rh).max(0.0);
    let scroll_y = ui.active_rail_scroll_y.clamp(0.0, max_scroll);

    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, rx * d, ry * d, ACTIVE_RAIL_W * d, rh * d, 10.0 * d, OBS_SURFACE_HEAD);
        stroke_rounded_rect(
            &mut pm_mut,
            [rx * d, ry * d, ACTIVE_RAIL_W * d, rh * d],
            10.0 * d,
            1.0 * d,
            HAIRLINE_GOLD_STRONG,
        );
    }
    c.hit(LogicalRect::new(rx, ry, ACTIVE_RAIL_W, rh), WorldMapHitTarget::PanelBlocker);

    for (i, item) in selected_items.iter().enumerate() {
        let iy = ry + 6.0 + i as f32 * item_step - scroll_y;
        if iy < ry - 2.0 || iy + 36.0 > ry + rh + 2.0 {
            continue;
        }
        let icon_cx = rx + ACTIVE_RAIL_W * 0.5;
        let icon_cy = iy + 18.0;
        let is_focused = snap.focused_label_ids.contains(&item.label_id);
        let tile_rect = LogicalRect::new(rx + 4.0, iy, ACTIVE_RAIL_W - 8.0, 36.0);
        if is_focused {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                tile_rect.x * d,
                tile_rect.y * d,
                tile_rect.w * d,
                tile_rect.h * d,
                7.0 * d,
                [0x3B, 0x2F, 0x16, 0xD8],
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [tile_rect.x * d, tile_rect.y * d, tile_rect.w * d, tile_rect.h * d],
                7.0 * d,
                1.0 * d,
                LOCKED_TARGET_GOLD,
            );
        }
        draw_category_icon_or_monogram(
            c,
            snap.viewed_map_id,
            item.label_id,
            &item.name,
            icon_cx,
            icon_cy,
            28.0,
            true,
            bank,
            has_assets,
            missing,
        );
        c.hit(tile_rect, WorldMapHitTarget::ToggleLabel(item.label_id));

        // Prominent corner 5-point Focus Star badge (`★` / `☆`).
        let star_rect = LogicalRect::new(rx + ACTIVE_RAIL_W - 19.0, iy - 1.0, 18.0, 18.0);
        let star_tgt = WorldMapHitTarget::ToggleFocusLabel(item.label_id);
        let star_hov = c.is_hovered(&star_tgt);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                star_rect.x * d,
                star_rect.y * d,
                star_rect.w * d,
                star_rect.h * d,
                9.0 * d,
                if is_focused {
                    LOCKED_TARGET_GOLD
                } else if star_hov {
                    [0x3B, 0x2F, 0x16, 0xF4]
                } else {
                    [0x11, 0x15, 0x1F, 0xEC]
                },
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [star_rect.x * d, star_rect.y * d, star_rect.w * d, star_rect.h * d],
                9.0 * d,
                1.0 * d,
                if is_focused || star_hov {
                    BRIGHT_GOLD
                } else {
                    HAIRLINE_GOLD_STRONG
                },
            );
            draw_five_point_star(
                &mut pm_mut,
                (star_rect.x + 9.0) * d,
                (star_rect.y + 9.0) * d,
                if is_focused { 5.2 * d } else { 4.4 * d },
                if is_focused { 2.3 * d } else { 1.9 * d },
                if is_focused {
                    DARK_INK
                } else if star_hov {
                    BRIGHT_GOLD
                } else {
                    [0xD3, 0xBC, 0x8E, 0xD8]
                },
            );
        }
        c.hit(star_rect, star_tgt);
    }
    if max_scroll > 1.0 {
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(rx + ACTIVE_RAIL_W - 4.0) * d, (ry + 4.0) * d, 3.0 * d, (rh - 8.0) * d],
            scroll_y * d,
            max_scroll * d,
            (rh - 8.0) * d,
            d,
        );
    }
    max_scroll
}

/// Renders the 5-language dropdown menu beneath the top-right Language pill.
fn render_language_menu_popup(c: &mut UiCtx<'_>, snap: &WorldMapSnapshot, logical_w: f32) {
    let d = c.dpi;
    let langs = [
        ("en", "English"),
        ("vi", "Tiếng Việt"),
        ("ja", "日本語"),
        ("ru", "Русский"),
        ("zh-hans", "简体中文"),
    ];
    let mw = 136.0;
    let row_h = 26.0;
    let mh = 10.0 + langs.len() as f32 * row_h;
    let mx = (logical_w - 300.0).clamp(12.0, (logical_w - mw - 12.0).max(12.0));
    let my = 46.0;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, mx * d, my * d, mw * d, mh * d, 9.0 * d, [0x14, 0x18, 0x22, 0xFA]);
        draw_double_bevel_sheet(&mut pm_mut, mx * d, my * d, mw * d, mh * d, d);
    }
    c.hit(LogicalRect::new(mx, my, mw, mh), WorldMapHitTarget::PanelBlocker);
    for (i, (code, label)) in langs.iter().enumerate() {
        let r = LogicalRect::new(mx + 6.0, my + 5.0 + i as f32 * row_h, mw - 12.0, row_h - 2.0);
        let active = snap.lang == *code;
        let tgt = WorldMapHitTarget::SelectLanguage((*code).to_owned());
        let hov = c.is_hovered(&tgt);
        if active || hov {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                r.x * d,
                r.y * d,
                r.w * d,
                r.h * d,
                6.0 * d,
                if active { TAB_ACTIVE_WASH } else { OBS_SURFACE_HOVER },
            );
        }
        let prev_lang = c.lang;
        if *code == "zh-hans" {
            c.tr.ensure_sc_fonts_for_lang("zh-hans");
            c.lang = "zh-hans";
        }
        c.text_trunc(
            label,
            r.x + 10.0,
            r.y + 5.0,
            r.w - 20.0,
            10.2,
            if active { FontWeightRole::Semibold } else { FontWeightRole::Regular },
            if active { BRIGHT_GOLD } else { PARCHMENT_INK },
            TextAlign::Left,
        );
        c.lang = prev_lang;
        c.hit(r, tgt);
    }
}

/// Renders HoYoLAB-style Region / Nation Switcher popup (`Tất cả Teyvat` + nations + 6 sub-maps).
fn render_region_picker_popup(c: &mut UiCtx<'_>, snap: &WorldMapSnapshot, logical_h: f32) {
    let d = c.dpi;
    let lang = c.lang;
    let px = SIDEBAR_MARGIN + 10.0;
    let py = SIDEBAR_MARGIN + 52.0;
    let pw = 320.0;
    let inner_x = px + 10.0;
    let inner_w = pw - 20.0;

    let mut teyvat_entries: Vec<(i32, String)> = vec![(0, tr(lang, "ui.wm.region.all_teyvat"))];
    for a in &snap.areas {
        if a.area_id > 0 {
            teyvat_entries.push((a.area_id, a.label.clone()));
        }
    }
    let submaps: Vec<&super::layout::MapChoice> = snap.maps.iter().filter(|m| m.map_id != 2).collect();
    let t_rows = teyvat_entries.len().div_ceil(2);
    let s_rows = submaps.len().div_ceil(2);
    let row_step = 27.0;
    let ph = (30.0 + t_rows as f32 * row_step + 24.0 + s_rows as f32 * row_step + 12.0)
        .min((logical_h - py - 16.0).max(180.0));

    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, px * d, py * d, pw * d, ph * d, 10.0 * d, [0x14, 0x18, 0x22, 0xF8]);
        draw_double_bevel_sheet(&mut pm_mut, px * d, py * d, pw * d, ph * d, d);
    }
    c.hit(LogicalRect::new(px, py, pw, ph), WorldMapHitTarget::PanelBlocker);

    let mut cy = py + 10.0;
    c.text_trunc(
        &tr(lang, "ui.wm.region.nations_heading"),
        inner_x,
        cy,
        inner_w,
        9.8,
        FontWeightRole::Semibold,
        BRIGHT_GOLD,
        TextAlign::Left,
    );
    cy += 18.0;

    let max_y = py + ph - 6.0;
    let col_w = (inner_w - 6.0) * 0.5;
    for (i, (aid, label)) in teyvat_entries.iter().enumerate() {
        let cx = inner_x + (i % 2) as f32 * (col_w + 6.0);
        let ry = cy + (i / 2) as f32 * row_step;
        if ry + 24.0 > max_y {
            break;
        }
        let active = snap.viewed_map_id == 2 && snap.viewed_area_id == *aid;
        c.pill_button(
            LogicalRect::new(cx, ry, col_w, 24.0),
            label,
            active,
            Some(if active { BRIGHT_GOLD } else { HAIRLINE_GOLD }),
            WorldMapHitTarget::SelectArea(*aid),
            10.0,
        );
    }
    cy += t_rows as f32 * row_step + 6.0;
    if cy + 20.0 <= max_y {
        {
            let mut pm_mut = c.pm.as_mut();
            draw_line(&mut pm_mut, inner_x * d, cy * d, (inner_x + inner_w) * d, cy * d, 0.8 * d, HAIRLINE_GOLD);
        }
        cy += 6.0;
        c.text_trunc(
            &tr(lang, "ui.wm.region.submaps_heading"),
            inner_x,
            cy,
            inner_w,
            9.8,
            FontWeightRole::Semibold,
            BRIGHT_GOLD,
            TextAlign::Left,
        );
        cy += 18.0;
        for (i, m) in submaps.iter().enumerate() {
            let cx = inner_x + (i % 2) as f32 * (col_w + 6.0);
            let ry = cy + (i / 2) as f32 * row_step;
            if ry + 24.0 > max_y {
                break;
            }
            let active = snap.viewed_map_id == m.map_id;
            c.pill_button(
                LogicalRect::new(cx, ry, col_w, 24.0),
                &m.label,
                active,
                Some(if active { BRIGHT_GOLD } else { HAIRLINE_GOLD }),
                WorldMapHitTarget::SelectMap(m.map_id),
                9.8,
            );
            if m.cached {
                let mut pm_mut = c.pm.as_mut();
                draw_four_point_star(
                    &mut pm_mut,
                    (cx + col_w - 8.0) * d,
                    (ry + 7.0) * d,
                    2.5 * d,
                    if active { DARK_INK } else { EMERALD_ACTIVE },
                );
            }
        }
    }
}

/// Renders the Web Map-identical `Đặt lại ▾` dropdown menu beneath the Route Bar.
fn render_route_reset_menu(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    map_left: f32,
    map_right: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let mw = 210.0;
    let mh = 66.0;
    let avail = map_right - map_left - 16.0;
    let bw = avail.min(720.0);
    let bar_right = (map_left + map_right - bw) * 0.5 + bw;
    let mx = (bar_right - mw - 42.0).max(map_left + 8.0);
    let my = 88.0;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, mx * d, my * d, mw * d, mh * d, 8.0 * d, [0x14, 0x18, 0x22, 0xFA]);
        draw_double_bevel_sheet(&mut pm_mut, mx * d, my * d, mw * d, mh * d, d);
    }
    c.hit(LogicalRect::new(mx, my, mw, mh), WorldMapHitTarget::PanelBlocker);

    let sec_lbl = tr_fmt(
        lang,
        "ui.wm.route_bar.reset_section",
        &[("sec", &(snap.route_section_idx + 1).to_string())],
    );
    let all_lbl = tr_fmt(
        lang,
        "ui.wm.route_bar.reset_all",
        &[("count", &snap.route_section_count.to_string())],
    );
    c.pill_button(
        LogicalRect::new(mx + 6.0, my + 6.0, mw - 12.0, 24.0),
        &sec_lbl,
        false,
        Some(HAIRLINE_GOLD),
        WorldMapHitTarget::ResetRouteSection(snap.route_section_idx),
        9.6,
    );
    c.pill_button(
        LogicalRect::new(mx + 6.0, my + 35.0, mw - 12.0, 24.0),
        &all_lbl,
        false,
        Some(CRIMSON_OFFLINE),
        WorldMapHitTarget::ResetActiveRoute,
        9.6,
    );
}

/// Renders the Web Map-identical Route Section Picker Drawer (`#gh-route-drawer`, opened via `S5/30 ▾`).
#[allow(clippy::too_many_arguments)]
fn render_route_sections_drawer(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    drawer_sub_pixmap: &mut Option<Pixmap>,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, x * d, y * d, w * d, h * d, 10.0 * d, OBS_SURFACE_HEAD);
        draw_double_bevel_sheet(&mut pm_mut, x * d, y * d, w * d, h * d, d);
    }
    c.hit(LogicalRect::new(x, y, w, h), WorldMapHitTarget::PanelBlocker);

    let pad = x + 12.0;
    let inner_w = w - 24.0;
    let total_sec = snap.route_sections.len().max(snap.route_section_count);
    let enabled_count = snap.route_sections.iter().filter(|s| s.enabled).count();

    {
        let mut pm_mut = c.pm.as_mut();
        draw_four_point_star(&mut pm_mut, (pad + 7.0) * d, (y + 24.0) * d, 5.0 * d, BRIGHT_GOLD);
    }
    let hdr = tr_fmt(
        lang,
        "ui.wm.route_sec.header",
        &[
            ("enabled", &enabled_count.to_string()),
            ("total", &total_sec.to_string()),
        ],
    );
    c.text_trunc(&hdr, pad + 18.0, y + 15.0, inner_w - 50.0, 12.0, FontWeightRole::Semibold, PARCHMENT_INK, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(x + w - 38.0, y + 12.0, 26.0, 24.0),
        &tr(lang, "ui.wm.drawer.close"),
        false,
        None,
        WorldMapHitTarget::DrawerClose,
        11.0,
    );

    // Search input
    let srect = LogicalRect::new(pad, y + 44.0, inner_w, 28.0);
    let sfocus = ui.focused_input == Some(InputField::RouteSectionSearch);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, srect.x * d, srect.y * d, srect.w * d, srect.h * d, 6.0 * d, OBS_SURFACE_INSET);
        stroke_rounded_rect(
            &mut pm_mut,
            [srect.x * d, srect.y * d, srect.w * d, srect.h * d],
            6.0 * d,
            1.0 * d,
            if sfocus { BRIGHT_GOLD } else { HAIRLINE_GOLD },
        );
    }
    let eff = ui.effective_route_sec_search_text();
    let disp = if eff.is_empty() && !sfocus {
        tr(lang, "ui.wm.route_sec.search_placeholder")
    } else {
        format_input_display(
            &ui.route_sec_search_query,
            if sfocus { ui.ime_composition.as_str() } else { "" },
            sfocus,
            ui.input_caret,
            32,
        )
    };
    c.text_trunc(
        &disp,
        srect.x + 8.0,
        srect.y + 7.0,
        srect.w - if eff.is_empty() { 16.0 } else { 30.0 },
        9.8,
        FontWeightRole::Regular,
        if eff.is_empty() { MUTED_INK } else { PARCHMENT_INK },
        TextAlign::Left,
    );
    if sfocus {
        c.ime_anchor = (srect.x + 12.0, srect.y + 24.0);
    }
    c.hit(srect.clone(), WorldMapHitTarget::FocusRouteSectionSearch);
    if !eff.is_empty() {
        c.pill_button(
            LogicalRect::new(srect.x + srect.w - 22.0, srect.y + 5.0, 18.0, 18.0),
            "×",
            false,
            None,
            WorldMapHitTarget::ClearRouteSectionSearch,
            9.6,
        );
    }

    // 4 quick action chips matching `#gh-route-drawer`
    let chip_y = y + 78.0;
    let cw = (inner_w - 12.0) / 4.0;
    c.chip(LogicalRect::new(pad, chip_y, cw, 22.0), &tr(lang, "ui.wm.route_sec.fit_all"), false, WorldMapHitTarget::FocusAllRouteSections, 8.8);
    c.chip(LogicalRect::new(pad + cw + 4.0, chip_y, cw, 22.0), &tr(lang, "ui.wm.route_sec.select_all"), false, WorldMapHitTarget::RouteSectionsEnableAll, 8.8);
    c.chip(LogicalRect::new(pad + (cw + 4.0) * 2.0, chip_y, cw, 22.0), &tr(lang, "ui.wm.route_sec.only_active"), false, WorldMapHitTarget::RouteSectionsOnlyActive, 8.8);
    c.chip(LogicalRect::new(pad + (cw + 4.0) * 3.0, chip_y, cw, 22.0), &tr(lang, "ui.wm.route_sec.hide_done"), ui.route_sec_hide_done, WorldMapHitTarget::ToggleRouteSectionsHideDone, 8.8);

    // Clipped scrollable section list
    let list_y = chip_y + 30.0;
    let foot_h = 40.0;
    let list_h = (y + h - list_y - foot_h - 8.0).max(80.0);
    let q = fold_search_text(eff.trim());
    let rows: Vec<&super::layout::RouteSectionRow> = snap
        .route_sections
        .iter()
        .filter(|s| {
            let is_done = s.total > 0 && s.done >= s.total;
            if ui.route_sec_hide_done && is_done && s.index != snap.route_section_idx {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            fold_search_text(&s.name).contains(&q) || format!("s{}", s.index + 1).contains(&q)
        })
        .collect();
    let row_h = 34.0;
    let content_h = rows.len() as f32 * row_h + 6.0;
    let max_scroll = (content_h - list_h).max(0.0);
    let scroll_y = ui.drawer_scroll_y.clamp(0.0, max_scroll);

    let clip_w = (w * d).ceil().max(1.0) as u32;
    let clip_h = (list_h * d).ceil().max(1.0) as u32;
    if let Some(mut sub_pm) = reuse_pixmap(drawer_sub_pixmap, clip_w, clip_h) {
        let mut sub_ctx = UiCtx {
            pm: &mut sub_pm,
            tr: c.tr,
            dpi: d,
            lang,
            hits: Vec::with_capacity(rows.len() * 3),
            hovered: c.hovered,
            slider_track: None,
            ime_anchor: (18.0, 22.0),
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|x| x.as_millis() as u64)
            .unwrap_or(0);
        for (i, sec) in rows.iter().enumerate() {
            let sy = 2.0 + i as f32 * row_h - scroll_y;
            if sy + row_h < 0.0 || sy > list_h {
                continue;
            }
            let is_active = sec.index == snap.route_section_idx;
            let is_done = sec.total > 0 && sec.done >= sec.total;
            let rr = LogicalRect::new(12.0, sy, inner_w - 6.0, row_h - 4.0);
            let row_hov = sub_ctx.is_hovered(&WorldMapHitTarget::SelectRouteSection(sec.index));
            {
                let mut pm_mut = sub_ctx.pm.as_mut();
                fill_rounded_rect(
                    &mut pm_mut,
                    rr.x * d,
                    rr.y * d,
                    rr.w * d,
                    rr.h * d,
                    6.0 * d,
                    if is_active {
                        TAB_ACTIVE_WASH
                    } else if row_hov {
                        OBS_SURFACE_HOVER
                    } else {
                        OBS_SURFACE_INSET
                    },
                );
                stroke_rounded_rect(
                    &mut pm_mut,
                    [rr.x * d, rr.y * d, rr.w * d, rr.h * d],
                    6.0 * d,
                    1.0 * d,
                    if is_active {
                        BRIGHT_GOLD
                    } else if row_hov {
                        HAIRLINE_GOLD_STRONG
                    } else {
                        HAIRLINE_GOLD
                    },
                );
                // Checkbox
                let chk_r = LogicalRect::new(rr.x + 6.0, rr.y + 7.0, 16.0, 16.0);
                fill_rounded_rect(
                    &mut pm_mut,
                    chk_r.x * d,
                    chk_r.y * d,
                    chk_r.w * d,
                    chk_r.h * d,
                    4.0 * d,
                    if sec.enabled { BRIGHT_GOLD } else { [0x14, 0x18, 0x22, 0xF0] },
                );
                stroke_rounded_rect(
                    &mut pm_mut,
                    [chk_r.x * d, chk_r.y * d, chk_r.w * d, chk_r.h * d],
                    4.0 * d,
                    0.9 * d,
                    if sec.enabled { BRIGHT_GOLD } else { HAIRLINE_GOLD_STRONG },
                );
                draw_circle(&mut pm_mut, (rr.x + 30.0) * d, (rr.y + 15.0) * d, 4.0 * d, sec.color_rgba);
            }
            if sec.enabled {
                sub_ctx.text_trunc("✓", rr.x + 6.0, rr.y + 7.0, 16.0, 10.0, FontWeightRole::Bold, DARK_INK, TextAlign::Center);
            }
            sub_ctx.hit(
                LogicalRect::new(rr.x + 3.0, rr.y + 3.0, 22.0, 24.0),
                WorldMapHitTarget::ToggleRouteSectionEnabled(sec.index),
            );
            let s_badge = format!("S{}", sec.index + 1);
            sub_ctx.text_trunc(&s_badge, rr.x + 38.0, rr.y + 8.0, 28.0, 9.6, FontWeightRole::Bold, BRIGHT_GOLD, TextAlign::Left);
            let right_w = if sec.done > 0 { 68.0 } else { 44.0 };
            sub_ctx.text_trunc(
                &sec.name,
                rr.x + 66.0,
                rr.y + 8.0,
                rr.w - 68.0 - right_w,
                9.8,
                if is_active { FontWeightRole::Semibold } else { FontWeightRole::Regular },
                if !sec.enabled { MUTED_INK } else { PARCHMENT_INK },
                TextAlign::Left,
            );
            let prog = if !sec.enabled {
                tr(lang, "ui.wm.route_sec.disabled_tag")
            } else if sec.is_respawned {
                tr(lang, "ui.wm.route_sec.respawn_ready")
            } else if is_done && sec.last_completed_at_ms > 0 {
                let age = format_short_age(now_ms, sec.last_completed_at_ms);
                tr_fmt(lang, "ui.wm.route_sec.done_ago", &[("age", &age)])
            } else if is_done {
                format!("{}/{} ✓", sec.done, sec.total)
            } else {
                format!("{}/{}", sec.done, sec.total)
            };
            sub_ctx.text_trunc(
                &prog,
                rr.x + rr.w - right_w,
                rr.y + 8.0,
                40.0,
                9.2,
                FontWeightRole::Semibold,
                if is_done { EMERALD_ACTIVE } else if sec.enabled { PARCHMENT_SECONDARY } else { MUTED_INK },
                TextAlign::Right,
            );
            if sec.done > 0 {
                let rst_rect = LogicalRect::new(rr.x + rr.w - 24.0, rr.y + 5.0, 20.0, 20.0);
                let rst_tgt = WorldMapHitTarget::ResetRouteSection(sec.index);
                let rst_hov = sub_ctx.is_hovered(&rst_tgt);
                {
                    let mut pm_mut = sub_ctx.pm.as_mut();
                    fill_rounded_rect(
                        &mut pm_mut,
                        rst_rect.x * d,
                        rst_rect.y * d,
                        rst_rect.w * d,
                        rst_rect.h * d,
                        10.0 * d,
                        if rst_hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_RAISED },
                    );
                    stroke_rounded_rect(
                        &mut pm_mut,
                        [rst_rect.x * d, rst_rect.y * d, rst_rect.w * d, rst_rect.h * d],
                        10.0 * d,
                        1.0 * d,
                        if rst_hov { HAIRLINE_GOLD_STRONG } else { HAIRLINE_GOLD },
                    );
                }
                sub_ctx.text_trunc(
                    "↺",
                    rst_rect.x,
                    rst_rect.y + 3.0,
                    rst_rect.w,
                    11.0,
                    FontWeightRole::Bold,
                    PARCHMENT_INK,
                    TextAlign::Center,
                );
                sub_ctx.hit(rst_rect, rst_tgt);
            }
            sub_ctx.hit(
                LogicalRect::new(rr.x + 26.0, rr.y, rr.w - 26.0 - if sec.done > 0 { 26.0 } else { 0.0 }, rr.h),
                WorldMapHitTarget::SelectRouteSection(sec.index),
            );
        }
        let sub_hits = sub_ctx.hits;
        blit_premul_over(c.pm, &sub_pm, (x * d).round() as i32, (list_y * d).round() as i32, 255);
        *drawer_sub_pixmap = Some(sub_pm);
        for mut hr in sub_hits {
            let cy0 = hr.rect.y.max(0.0);
            let cy1 = (hr.rect.y + hr.rect.h).min(list_h);
            if cy1 <= cy0 + 1.0 {
                continue;
            }
            hr.rect.x += x;
            hr.rect.y = list_y + cy0;
            hr.rect.h = cy1 - cy0;
            c.hits.push(hr);
        }
        let mut pm_mut = c.pm.as_mut();
        draw_scrollbar(
            &mut pm_mut,
            [(x + w - 9.0) * d, list_y * d, 5.0 * d, list_h * d],
            scroll_y * d,
            max_scroll * d,
            list_h * d,
            d,
        );
    }

    // Footer: Export enabled sections
    let exp_lbl = tr_fmt(lang, "ui.wm.route_sec.export_enabled", &[("count", &enabled_count.to_string())]);
    c.pill_button(
        LogicalRect::new(pad, y + h - foot_h + 2.0, inner_w, 28.0),
        &exp_lbl,
        enabled_count > 0,
        Some(if enabled_count > 0 { BRIGHT_GOLD } else { HAIRLINE_GOLD }),
        WorldMapHitTarget::ExportActiveRoute { only_enabled: true },
        10.0,
    );
    max_scroll
}

/// Draws Web Map-identical route overlays: dashed amber curved teleport line, clickable `S{n}`
/// overview section badges, and crisp numbered active stop circles (`1, 2, 3`).
#[allow(clippy::too_many_arguments)]
fn draw_world_map_route_overlay(
    pm: &mut Pixmap,
    cam: &ViewportCamera,
    snap: &WorldMapSnapshot,
    fonts: &mut HudFonts,
    dpi: f32,
    dpi_q: u16,
    wm_cache: &mut WorldMapAssetsCache,
    pin_hits: &mut Vec<WorldMapHitRegion>,
) {
    let wf = cam.width as f32;
    let hf = cam.height as f32;

    // 1. Curved dashed amber teleport anchor leg (`#f59e0b` with dark `#0f172a` casing).
    if let Some(((ax, ay), (bx, by))) = snap.route_teleport_leg {
        let (x0, y0) = cam.world_to_px(ax, ay);
        let (x1, y1) = cam.world_to_px(bx, by);
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = dx.hypot(dy);
        if len >= 2.0 {
            let bow = (len * 0.14).min(36.0 * dpi);
            let cx = (x0 + x1) * 0.5 + (-dy / len) * bow;
            let cy = (y0 + y1) * 0.5 + (dx / len) * bow;
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.quad_to(cx, cy, x1, y1);
            if let Some(path) = pb.finish() {
                let mut casing = Paint { anti_alias: true, ..Default::default() };
                casing.set_color_rgba8(15, 23, 42, 200);
                let st_c = tiny_skia::Stroke {
                    width: 5.2 * dpi,
                    line_cap: tiny_skia::LineCap::Round,
                    dash: tiny_skia::StrokeDash::new(vec![8.0 * dpi, 6.0 * dpi], 0.0),
                    ..tiny_skia::Stroke::default()
                };
                pm.stroke_path(&path, &casing, &st_c, Transform::identity(), None);
                let mut line = Paint { anti_alias: true, ..Default::default() };
                line.set_color_rgba8(245, 158, 11, 240);
                let st_l = tiny_skia::Stroke {
                    width: 2.6 * dpi,
                    line_cap: tiny_skia::LineCap::Round,
                    dash: tiny_skia::StrokeDash::new(vec![8.0 * dpi, 6.0 * dpi], 0.0),
                    ..tiny_skia::Stroke::default()
                };
                pm.stroke_path(&path, &line, &st_l, Transform::identity(), None);
            }
            if x1 >= -20.0 && x1 <= wf + 20.0 && y1 >= -20.0 && y1 <= hf + 20.0 {
                let mut pm_mut = pm.as_mut();
                draw_circle(&mut pm_mut, x1, y1, 7.0 * dpi, [245, 158, 11, 64]);
                stroke_circle(&mut pm_mut, x1, y1, 7.0 * dpi, 2.0 * dpi, [245, 158, 11, 245]);
            }
        }
    }

    // 2. Clickable overview section badges (`S1`, `S2`, ..., `S30`) baked once per label/style.
    for badge in &snap.route_overview_badges {
        let (sx, sy) = cam.world_to_px(badge.lng, badge.lat);
        if sx < -20.0 || sx > wf + 20.0 || sy < -20.0 || sy > hf + 20.0 {
            continue;
        }
        let lbl = format!("S{}", badge.section_index + 1);
        let bkey = (
            lbl.clone(),
            badge.enabled,
            false,
            dpi_q,
            u32::from_ne_bytes(badge.color_rgba),
        );
        let sp = if let Some(cached) = wm_cache.baked_route_badges.get(&bkey) {
            Arc::clone(cached)
        } else {
            let r = 9.5 * dpi;
            let sz = ((r + 3.0 * dpi).ceil() * 2.0).max(16.0) as u32;
            let half = sz as f32 * 0.5;
            let mut spr = Pixmap::new(sz, sz).expect("route badge pixmap");
            let col = if badge.enabled {
                badge.color_rgba
            } else {
                [badge.color_rgba[0], badge.color_rgba[1], badge.color_rgba[2], 105]
            };
            {
                let mut sm = spr.as_mut();
                draw_circle(&mut sm, half, half, r, [0x14, 0x18, 0x22, if badge.enabled { 242 } else { 150 }]);
                stroke_circle(&mut sm, half, half, r, 1.9 * dpi, col);
            }
            let style = TextStyle::new(8.2 * dpi, FontWeightRole::Bold, if badge.enabled { [0xF2, 0xEC, 0xE0, 0xFF] } else { [0x9A, 0xA0, 0xAE, 0xB8] });
            let mut cm = spr.as_mut();
            let _ = fonts.draw_text(&mut cm, &lbl, 0.0, half - 5.0 * dpi, Some(sz as f32), TextAlign::Center, Wrap::None, Ellipsize::None, style, TextEffect::None);
            let arc = Arc::new(spr);
            if wm_cache.baked_route_badges.len() >= MAX_BAKED_ROUTE_BADGES {
                wm_cache.baked_route_badges.clear();
            }
            wm_cache.baked_route_badges.insert(bkey, Arc::clone(&arc));
            arc
        };
        let half_i = sp.width() as i32 / 2;
        blit_premul_over(pm, &sp, sx.round() as i32 - half_i, sy.round() as i32 - half_i, 255);
        let lx = sx / dpi;
        let ly = sy / dpi;
        pin_hits.push(WorldMapHitRegion {
            rect: LogicalRect::new(lx - 11.0, ly - 11.0, 22.0, 22.0),
            target: WorldMapHitTarget::SelectRouteSection(badge.section_index),
        });
    }

    // 3. Numbered active stop circles (`1, 2, 3`) baked once per step/state.
    let first_undone = snap.route_active_stops.iter().find(|s| !s.done).map(|s| s.step);
    for stop in &snap.route_active_stops {
        let (sx, sy) = cam.world_to_px(stop.lng, stop.lat);
        if sx < -24.0 || sx > wf + 24.0 || sy < -24.0 || sy > hf + 24.0 {
            continue;
        }
        let is_first = first_undone == Some(stop.step);
        let num_str = stop.step.to_string();
        let skey = (num_str.clone(), !stop.done, is_first, dpi_q, 0u32);
        let sp = if let Some(cached) = wm_cache.baked_route_badges.get(&skey) {
            Arc::clone(cached)
        } else {
            let (r, fill, stroke, fg) = if stop.done {
                (8.5 * dpi, [6, 78, 59, 130], [34, 197, 94, 165], [226, 232, 240, 190])
            } else if is_first {
                (11.5 * dpi, [6, 78, 59, 250], [34, 197, 94, 255], [255, 255, 255, 255])
            } else {
                (10.0 * dpi, [15, 23, 42, 248], [56, 189, 248, 255], [255, 255, 255, 255])
            };
            let sz = ((r + 3.0 * dpi).ceil() * 2.0).max(20.0) as u32;
            let half = sz as f32 * 0.5;
            let mut spr = Pixmap::new(sz, sz).expect("route stop pixmap");
            {
                let mut sm = spr.as_mut();
                draw_circle(&mut sm, half, half, r, fill);
                stroke_circle(&mut sm, half, half, r, 2.0 * dpi, stroke);
            }
            let style = TextStyle::new((if is_first { 10.2 } else { 9.2 }) * dpi, FontWeightRole::Bold, fg);
            let mut cm = spr.as_mut();
            let _ = fonts.draw_text(&mut cm, &num_str, 0.0, half - (if is_first { 6.0 } else { 5.4 }) * dpi, Some(sz as f32), TextAlign::Center, Wrap::None, Ellipsize::None, style, TextEffect::None);
            let arc = Arc::new(spr);
            if wm_cache.baked_route_badges.len() >= MAX_BAKED_ROUTE_BADGES {
                wm_cache.baked_route_badges.clear();
            }
            wm_cache.baked_route_badges.insert(skey, Arc::clone(&arc));
            arc
        };
        let half_i = sp.width() as i32 / 2;
        blit_premul_over(pm, &sp, sx.round() as i32 - half_i, sy.round() as i32 - half_i, 255);
        let lx = sx / dpi;
        let ly = sy / dpi;
        pin_hits.push(WorldMapHitRegion {
            rect: LogicalRect::new(lx - 13.0, ly - 13.0, 26.0, 26.0),
            target: WorldMapHitTarget::PinHit(stop.pin_id.clone()),
        });
    }
}
