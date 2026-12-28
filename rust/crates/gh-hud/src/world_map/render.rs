//! Unified HoYoLAB-style pure-Rust Native World Map renderer (`tiny-skia` + `cosmic-text`,
//! zero GPU/VRAM, zero WebView2). Combines full-bleed map canvas (`crate::map_viewport`),
//! collapsible left pin-filter sidebar with real circular HoYoLAB category icons, floating
//! top-right status/control pills, floor elevator, and mutually exclusive right drawer
//! (`PinDetail` or 3-tab `Settings`).

use super::layout::{
    DRAWER_MARGIN, DRAWER_TOP, DRAWER_W, InputField, LogicalRect, MAX_WORLD_MAP_VISIBLE_PINS,
    RightDrawerMode, SIDEBAR_MARGIN, SIDEBAR_W, SettingsTab, VirtualPinRow, WorldMapHitRegion,
    WorldMapHitTarget, WorldMapPinDetail, WorldMapSnapshot, WorldMapUiState,
    build_visible_pin_rows,
};
use crate::HudResult;
use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use crate::map_viewport::{
    CachedMapMeta, DecodedAssetBank, IconKey, MarkerUiKind, ViewportCamera,
    build_floor_vertical_meta, build_rounded_rect_path, decode_bounded_image, draw_hoyolab_marker,
    draw_map_tiles, draw_player_fov_and_arrow, draw_route_continuity_threads, draw_route_legs,
    draw_target_beacon_ring, draw_underground_overlay, is_pin_same_floor, resolve_floor_overlay,
    resolve_floor_vertical_rel, rgba_image_to_pixmap,
};
use crate::nav_hud::LOCKED_TARGET_GOLD;
use crate::radar_map::{DEFAULT_RADAR_ROUTE_COLOR, RadarAssetSource, RadarPin, RadarTargetHint};
use crate::ui_theme::{
    AMBER_STANDBY, ANTIQUE_GOLD, BRIGHT_GOLD, CRIMSON_OFFLINE, DARK_INK, EMERALD_ACTIVE,
    HAIRLINE_GOLD, HAIRLINE_GOLD_STRONG, MUTED_INK, OBS_GROUND, OBS_SURFACE_HEAD,
    OBS_SURFACE_HOVER, OBS_SURFACE_INSET, OBS_SURFACE_RAISED, OBS_SURFACE_SOLID, PARCHMENT_INK, PARCHMENT_SECONDARY,
    TAB_ACTIVE_WASH, TELEMETRY_CYAN, ThemeAssets, draw_circle, draw_concentric_switch,
    draw_double_bevel_sheet, draw_filigree_frame, draw_four_point_star, draw_gear_icon, draw_line,
    draw_recenter_icon, draw_rosette_watermark, draw_scrollbar, draw_slider, fill_rounded_rect,
    stroke_circle, stroke_rounded_rect,
};
use cosmic_text::{Ellipsize, Wrap};
use gh_core::i18n::t_lang;
use gh_core::multimap::MultimapDb;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tiny_skia::{
    Color, FillRule, FilterQuality, Mask, Paint, PathBuilder, Pixmap, PixmapPaint, Transform,
};

const MAP_OCEAN_RGBA: [u8; 4] = [0x14, 0x1A, 0x26, 0xFF];
const WM_PIN_SCALE: f32 = 0.78;
const WM_WAYPOINT_SCALE: f32 = 0.68;
const GROUP_ROW_H: f32 = 30.0;
const PAIR_ROW_H: f32 = 48.0;

pub struct WorldMapRenderOutput {
    pub pixmap: Pixmap,
    pub hits: Vec<WorldMapHitRegion>,
    pub visible_pins: usize,
    pub sidebar_max_scroll_y: f32,
    pub drawer_max_scroll_y: f32,
    pub slider_track_logical: Option<(f32, f32)>,
    pub ime_anchor_logical: (f32, f32),
    pub paint_ms: f32,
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
        "ja" => "日本語",
        "ru" => "RU",
        "zh-hans" => "简",
        _ => "EN",
    }
}

pub struct WorldMapAssetsCache {
    pub(crate) cached_map_meta: Option<Arc<CachedMapMeta>>,
    pub fallback_mask: Option<Mask>,
    pub fallback_mask_size: (u32, u32),
    pub canvas_pixmap: Option<Pixmap>,
    pub guide_img_cache: Option<(String, usize, Arc<Pixmap>)>,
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
            fallback_mask: None,
            fallback_mask_size: (0, 0),
            canvas_pixmap: None,
            guide_img_cache: None,
        }
    }

    pub fn clear(&mut self) {
        self.cached_map_meta = None;
        self.fallback_mask = None;
        self.fallback_mask_size = (0, 0);
        self.canvas_pixmap = None;
        self.guide_img_cache = None;
    }

    pub fn approx_bytes(&self) -> usize {
        let fb = self.fallback_mask.as_ref().map_or(0, |m| m.data().len());
        let cv = self.canvas_pixmap.as_ref().map_or(0, |p| p.data().len());
        let gi = self
            .guide_img_cache
            .as_ref()
            .map_or(0, |(_, _, p)| p.data().len());
        fb + cv + gi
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
        let fitted = self.tr.truncate_line(text, style, max_w * d);
        let tx = match align {
            TextAlign::Left => lx * d,
            TextAlign::Center => (lx + max_w * 0.5) * d,
            TextAlign::Right => (lx + max_w) * d,
        };
        let mut pm_mut = self.pm.as_mut();
        let _ = self.tr.draw_text(
            &mut pm_mut,
            &fitted,
            tx,
            ly * d,
            None,
            align,
            Wrap::None,
            Ellipsize::None,
            style,
            TextEffect::None,
        );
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
    let pw = (logical_w * dpi).round().clamp(320.0, 3840.0) as u32;
    let ph = (logical_h * dpi).round().clamp(240.0, 2160.0) as u32;
    let lang = if snap.lang.is_empty() {
        "en"
    } else {
        snap.lang.as_str()
    };
    fonts.ensure_sc_fonts_for_lang(lang);

    let mut pm = Pixmap::new(pw, ph)
        .ok_or_else(|| crate::HudError::Render("world_map pixmap allocation failed".to_owned()))?;
    pm.fill(Color::from_rgba8(
        OBS_GROUND[0],
        OBS_GROUND[1],
        OBS_GROUND[2],
        255,
    ));

    let cam = ViewportCamera::new(
        ui.camera.center_wx,
        ui.camera.center_wy,
        ui.camera.zoom,
        pw,
        ph,
        dpi,
    );

    let sidebar_open = !ui.sidebar_collapsed;
    let drawer_open = !matches!(ui.right_drawer, RightDrawerMode::None);
    let map_left = if sidebar_open {
        SIDEBAR_MARGIN + SIDEBAR_W + 10.0
    } else {
        12.0
    };
    let map_right = if drawer_open {
        (logical_w - DRAWER_W - DRAWER_MARGIN - 10.0).max(map_left + 120.0)
    } else {
        logical_w - 12.0
    };

    // Layer 1: Full-bleed Map Canvas (tiles, underground overlay, routes, waypoints, pins, player).
    if wm_cache
        .canvas_pixmap
        .as_ref()
        .is_none_or(|p| p.width() != pw || p.height() != ph)
    {
        wm_cache.canvas_pixmap = Pixmap::new(pw, ph);
    }
    let mut visible_pins_count = 0usize;
    let mut pin_hits: Vec<WorldMapHitRegion> = Vec::new();
    if let Some(mut cpm) = wm_cache.canvas_pixmap.take() {
        cpm.fill(Color::from_rgba8(
            MAP_OCEAN_RGBA[0],
            MAP_OCEAN_RGBA[1],
            MAP_OCEAN_RGBA[2],
            MAP_OCEAN_RGBA[3],
        ));
        let mut fallback_mask = wm_cache.fallback_mask.take();
        let mut fallback_mask_size = wm_cache.fallback_mask_size;
        let mut floor_meta_owned = std::collections::HashMap::new();

        if let Some(src) = assets {
            for &kind in MarkerUiKind::ALL {
                let need = {
                    let b = bank.lock().unwrap_or_else(|e| e.into_inner());
                    !b.ui_sprites.contains_key(&kind)
                };
                if need
                    && let Some(ref mut m) = missing
                {
                    (m.on_missing_ui)(kind);
                }
            }
            let db = src.maps_db();
            let meta = wm_cache.ensure_map_meta(snap.viewed_map_id, &db);
            floor_meta_owned = meta.floor_meta.clone();
            if let Some(mdata) = db.map(snap.viewed_map_id)
                && let Some(ref d2) = mdata.detail_v2
                && !d2.map_version.trim().is_empty()
            {
                draw_map_tiles(
                    &mut cpm,
                    &cam,
                    snap.viewed_map_id,
                    d2,
                    bank,
                    &mut fallback_mask,
                    &mut fallback_mask_size,
                    None,
                    |tz, tx, ty| {
                        if let Some(ref mut m) = missing {
                            (m.on_missing_tile)(tz, tx, ty);
                        }
                    },
                );
            }

            let show_ug = ui.view_underground
                || ui.selected_floor_id.is_some()
                || (snap.viewed_map_id == snap.player_map_id && snap.player_is_underground);
            if show_ug {
                let mut dim_p = Paint::default();
                dim_p.set_color_rgba8(10, 12, 18, 128);
                if let Some(rect_path) =
                    build_rounded_rect_path(0.0, 0.0, pw as f32, ph as f32, 0.0)
                {
                    cpm.fill_path(&rect_path, &dim_p, FillRule::Winding, Transform::identity(), None);
                }
                let eff_fid = ui.selected_floor_id.or_else(|| {
                    (snap.viewed_map_id == snap.player_map_id)
                        .then_some(snap.player_floor_id)
                        .flatten()
                });
                if let Some(rec) = resolve_floor_overlay(
                    &meta.floor_overlays,
                    None,
                    eff_fid,
                    cam.center_wx,
                    cam.center_wy,
                ) {
                    let ug_pm = {
                        let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                        b.ug.get(&(rec.map_id, rec.group_id, rec.floor_id))
                    };
                    if let Some(ug_img) = ug_pm {
                        draw_underground_overlay(&mut cpm, &cam, rec, &ug_img, None);
                    } else if let Some(ref mut m) = missing {
                        (m.on_missing_ug)(rec.map_id, rec.group_id, rec.floor_id);
                    }
                }
            }

            draw_subtle_map_grid(&mut cpm, &cam);
            draw_route_legs(&mut cpm, &cam, &snap.route_legs, None);

            let ui_sprites = bank
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ui_sprites
                .clone();
            if let Some(mdata) = db.map(snap.viewed_map_id) {
                for wp in &mdata.waypoints {
                    if !wp.is_primary || wp.label_id <= 0 {
                        continue;
                    }
                    let (sx, sy) = cam.world_to_px(wp.x_pos, wp.y_pos);
                    if sx < -24.0 || sx > pw as f32 + 24.0 || sy < -24.0 || sy > ph as f32 + 24.0 {
                        continue;
                    }
                    let wp_key = IconKey::Label(snap.viewed_map_id, wp.label_id);
                    let wp_icon = {
                        let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                        b.icons.get(&wp_key)
                    };
                    if wp_icon.is_none()
                        && let Some(ref mut m) = missing
                    {
                        (m.on_missing_icon)(wp_key);
                    }
                    draw_hoyolab_marker(
                        &mut cpm,
                        sx,
                        sy,
                        WM_WAYPOINT_SCALE * dpi,
                        wp_icon.as_deref(),
                        &ui_sprites,
                        false,
                        false,
                        wp.icon_sign,
                        wp.z_level,
                        None,
                        0.92,
                        None,
                    );
                }
            }
        } else {
            draw_subtle_map_grid(&mut cpm, &cam);
            draw_route_legs(&mut cpm, &cam, &snap.route_legs, None);
        }

        wm_cache.fallback_mask = fallback_mask;
        wm_cache.fallback_mask_size = fallback_mask_size;

        let ui_sprites = bank
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ui_sprites
            .clone();
        let has_focus = !snap.focus_keys.is_empty();
        let target_id = snap.target.as_ref().map(|t| t.id.as_str());
        let selected_id = ui.selected_pin_id.as_deref();
        let player_fid_str = snap.player_floor_id.map(|f| f.to_string());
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
            let same_floor = if let Some(sel_fid) = ui.selected_floor_id {
                is_pin_same_floor(pin, true, Some(&sel_fid.to_string()))
            } else if snap.viewed_map_id == snap.player_map_id {
                is_pin_same_floor(pin, snap.player_is_underground, player_fid_str.as_deref())
            } else {
                true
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

        let dense_dot_mode = cam.zoom < -2.2 && visible.len() > 400;
        let target_accent = snap
            .target
            .as_ref()
            .and_then(|t| t.accent)
            .unwrap_or(DEFAULT_RADAR_ROUTE_COLOR);
        for (pin, sx, sy, same_floor, focused, is_target, is_selected) in &visible {
            let is_locked = *is_target && snap.target.as_ref().is_some_and(|t| t.is_locked);
            let op = if *is_selected || *is_target {
                1.0
            } else if pin.marked {
                0.42
            } else if *same_floor && *focused {
                1.0
            } else {
                0.46
            };
            if dense_dot_mode && !*is_selected && !*is_target {
                let col = if pin.marked {
                    [150, 160, 175, 160]
                } else {
                    [211, 188, 142, (230.0 * op) as u8]
                };
                if let Some(c) = PathBuilder::from_circle(*sx, *sy, 4.0 * dpi) {
                    let mut p = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    p.set_color_rgba8(col[0], col[1], col[2], col[3]);
                    cpm.fill_path(&c, &p, FillRule::Winding, Transform::identity(), None);
                }
                continue;
            }

            let icon_pm = if assets.is_some() && pin.label_id > 0 {
                let key = IconKey::Label(snap.viewed_map_id, pin.label_id);
                let cached = {
                    let mut b = bank.lock().unwrap_or_else(|e| e.into_inner());
                    b.icons.get(&key)
                };
                if cached.is_none()
                    && let Some(ref mut m) = missing
                {
                    (m.on_missing_icon)(key);
                }
                cached
            } else {
                None
            };
            if *is_selected {
                draw_target_beacon_ring(&mut cpm, *sx, *sy, 19.0 * dpi, BRIGHT_GOLD, dpi, None);
            } else if is_locked {
                draw_target_beacon_ring(
                    &mut cpm,
                    *sx,
                    *sy,
                    18.0 * dpi,
                    LOCKED_TARGET_GOLD,
                    dpi,
                    None,
                );
            } else if *is_target && snap.target.as_ref().is_some_and(|t| t.is_route_stop) {
                draw_target_beacon_ring(&mut cpm, *sx, *sy, 18.0 * dpi, target_accent, dpi, None);
            }
            let floor_rel = if snap.viewed_map_id == snap.player_map_id {
                resolve_floor_vertical_rel(
                    snap.player_is_underground,
                    snap.player_floor_id,
                    pin.is_underground,
                    pin.floor_id.as_deref(),
                    &floor_meta_owned,
                )
            } else {
                None
            };
            draw_hoyolab_marker(
                &mut cpm,
                *sx,
                *sy,
                if *is_selected || *is_target {
                    WM_PIN_SCALE * 1.16 * dpi
                } else {
                    WM_PIN_SCALE * dpi
                },
                icon_pm.as_deref(),
                &ui_sprites,
                *is_selected || *is_target,
                is_locked,
                pin.icon_sign,
                pin.z_level,
                floor_rel,
                op,
                None,
            );
            let lx = *sx / dpi;
            let ly = *sy / dpi;
            pin_hits.push(WorldMapHitRegion {
                rect: LogicalRect::new(lx - 15.0, ly - 15.0, 30.0, 30.0),
                target: WorldMapHitTarget::PinHit(pin.id.clone()),
            });
        }

        draw_route_continuity_threads(&mut cpm, &cam, &snap.route_legs, None);

        if let Some(ref anc) = snap.route_anchor {
            draw_hint_beacon(&mut cpm, &cam, anc, 15.0);
        }

        if snap.viewed_map_id == snap.player_map_id
            && let Some((pwx, pwy)) = snap.player_pos
        {
            let (px, py) = cam.world_to_px(pwx, pwy);
            let body = snap.player_body_deg.or(snap.player_cam_deg).unwrap_or(0.0);
            let cam_d = snap.player_cam_deg.unwrap_or(body);
            draw_player_fov_and_arrow(&mut cpm, px, py, cam_d, body, dpi, None);
        }

        if visible_pins_count == 0 && snap.pins.is_empty() {
            let mut style = TextStyle::new(12.5 * dpi, FontWeightRole::Semibold, PARCHMENT_SECONDARY)
                .with_line_height(17.5 * dpi);
            if lang == "zh-hans"
                && let Some(fam) = fonts.sc_sans_family()
            {
                style = style.with_family(fam);
            }
            let msg = tr(lang, "ui.wm.empty_map");
            let center_x = ((map_left + map_right) * 0.5) * dpi;
            let box_w = ((map_right - map_left) - 40.0).max(160.0) * dpi;
            let mut cm = cpm.as_mut();
            let _ = fonts.draw_text(
                &mut cm,
                &msg,
                center_x,
                (logical_h * 0.5 - 10.0) * dpi,
                Some(box_w),
                TextAlign::Center,
                Wrap::Word,
                Ellipsize::None,
                style,
                TextEffect::Shadow {
                    offset_x: 0,
                    offset_y: 1,
                    color: [0, 0, 0, 200],
                },
            );
        }

        let paint = PixmapPaint {
            opacity: 1.0,
            quality: FilterQuality::Nearest,
            ..PixmapPaint::default()
        };
        pm.draw_pixmap(0, 0, cpm.as_ref(), &paint, Transform::identity(), None);
        wm_cache.canvas_pixmap = Some(cpm);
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

    // Layer 2: Collapsible Left HoYoLAB-style Pin Filter Sidebar.
    let sidebar_max_scroll_y = render_left_sidebar(
        &mut ctx,
        snap,
        ui,
        logical_h,
        theme,
        bank,
        assets.is_some(),
        &mut missing,
    );

    // Layer 3: Top-right floating pill cluster.
    render_top_right_pills(&mut ctx, snap, ui, logical_w);

    // Layer 4: Floating map controls (floor elevator, follow reticle, zoom stack, recenter, telemetry).
    render_floating_map_controls(
        &mut ctx,
        snap,
        ui,
        map_left,
        map_right,
        logical_w,
        logical_h,
        drawer_open,
        visible_pins_count,
    );

    // Layer 5: Mutually exclusive Right Slide-Over Drawer (PinDetail OR 3-tab Settings).
    let mut drawer_max_scroll_y = 0.0f32;
    match &ui.right_drawer {
        RightDrawerMode::None => {}
        RightDrawerMode::PinDetail(_) => {
            let dx = (logical_w - DRAWER_W - DRAWER_MARGIN).max(SIDEBAR_MARGIN);
            let dh = (logical_h - DRAWER_TOP - DRAWER_MARGIN).max(200.0);
            render_pin_drawer(
                &mut ctx,
                snap,
                dx,
                DRAWER_TOP,
                DRAWER_W,
                dh,
                wm_cache,
                bank,
                assets.is_some(),
                &mut missing,
            );
        }
        RightDrawerMode::Settings(tab) => {
            let dx = (logical_w - DRAWER_W - DRAWER_MARGIN).max(SIDEBAR_MARGIN);
            let dh = (logical_h - DRAWER_TOP - DRAWER_MARGIN).max(200.0);
            drawer_max_scroll_y = render_settings_drawer(&mut ctx, snap, ui, *tab, dx, DRAWER_TOP, DRAWER_W, dh);
        }
    }

    // Layer 6: Outer double antique-gold filigree border + corner L-brackets.
    {
        let mut pm_mut = ctx.pm.as_mut();
        draw_filigree_frame(&mut pm_mut, pw as f32, ph as f32, dpi);
    }

    let hits = ctx.hits;
    let slider_track_logical = ctx.slider_track;
    let ime_anchor_logical = ctx.ime_anchor;
    let paint_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(WorldMapRenderOutput {
        pixmap: pm,
        hits,
        visible_pins: visible_pins_count,
        sidebar_max_scroll_y,
        drawer_max_scroll_y,
        slider_track_logical,
        ime_anchor_logical,
        paint_ms,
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
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    let selected_total: usize = snap
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .filter(|it| it.selected)
        .count();

    if ui.sidebar_collapsed {
        let pill = LogicalRect::new(SIDEBAR_MARGIN, SIDEBAR_MARGIN, 146.0, 34.0);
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
        return 0.0;
    }

    let sx = SIDEBAR_MARGIN;
    let sy = SIDEBAR_MARGIN;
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

    // Attached collapse tab on right edge (`◀`).
    let tab_rect = LogicalRect::new(sx + sw - 1.0, sy + sh * 0.5 - 28.0, 22.0, 56.0);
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
        tab_rect.y + 20.0,
        tab_rect.w,
        10.5,
        FontWeightRole::Bold,
        ANTIQUE_GOLD,
        TextAlign::Center,
    );
    let _ = tr(lang, "ui.wm.sidebar.collapse");
    c.hit(tab_rect, tab_target);

    // Header: Emblem + Title + Version pill + active count badge.
    if let Some(emblem) = theme.emblem_for_size((26.0 * d).round().max(16.0) as u32) {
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
    c.text_trunc(
        &tr(lang, "ui.wm.title"),
        inner_x + 34.0,
        sy + 14.0,
        172.0,
        13.5,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Left,
    );
    let ver_str = format!("v{}", snap.version.trim_start_matches(['v', 'V']));
    let ver_rect = LogicalRect::new(sx + sw - 12.0 - 58.0, sy + 13.0, 58.0, 20.0);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(
            &mut pm_mut,
            ver_rect.x * d,
            ver_rect.y * d,
            ver_rect.w * d,
            ver_rect.h * d,
            10.0 * d,
            OBS_SURFACE_INSET,
        );
        stroke_rounded_rect(
            &mut pm_mut,
            [ver_rect.x * d, ver_rect.y * d, ver_rect.w * d, ver_rect.h * d],
            10.0 * d,
            0.9 * d,
            HAIRLINE_GOLD,
        );
    }
    c.text_trunc(
        &ver_str,
        ver_rect.x + 2.0,
        ver_rect.y + 3.0,
        ver_rect.w - 4.0,
        10.0,
        FontWeightRole::Semibold,
        ANTIQUE_GOLD,
        TextAlign::Center,
    );
    if selected_total > 0 {
        let badge_txt = tr_fmt(
            lang,
            "ui.cc.pins.selected_count",
            &[("count", &selected_total.to_string())],
        );
        c.text_trunc(
            &badge_txt,
            inner_x + 34.0,
            sy + 31.0,
            inner_w - 102.0,
            9.6,
            FontWeightRole::Semibold,
            BRIGHT_GOLD,
            TextAlign::Left,
        );
    }

    // 7-map chip grid (2 clean rows: 4 + 3) so no region name ever clips.
    let maps = if snap.maps.is_empty() {
        vec![
            (2, "Teyvat".to_owned(), true),
            (7, "Enk.".to_owned(), false),
            (9, "Chasm".to_owned(), false),
            (34, "Sea".to_owned(), false),
            (36, "Chenyu".to_owned(), false),
            (37, "Natlan".to_owned(), false),
            (40, "Nod-K.".to_owned(), false),
        ]
    } else {
        snap.maps
            .iter()
            .map(|m| (m.map_id, m.label.clone(), m.cached))
            .collect()
    };
    let map_y = sy + 50.0;
    let gap = 4.0;
    let row1 = &maps[..maps.len().min(4)];
    let row2 = if maps.len() > 4 { &maps[4..] } else { &[] };
    if !row1.is_empty() {
        let cw = (inner_w - gap * (row1.len().saturating_sub(1) as f32)) / row1.len() as f32;
        for (i, (mid, label, cached)) in row1.iter().enumerate() {
            let rx = inner_x + i as f32 * (cw + gap);
            let rect = LogicalRect::new(rx, map_y, cw, 22.0);
            let active = *mid == snap.viewed_map_id;
            c.chip(rect, label, active, WorldMapHitTarget::SelectMap(*mid), 10.2);
            if *cached {
                let mut pm_mut = c.pm.as_mut();
                draw_four_point_star(
                    &mut pm_mut,
                    (rx + cw - 5.5) * d,
                    (map_y + 5.5) * d,
                    2.4 * d,
                    if active { BRIGHT_GOLD } else { EMERALD_ACTIVE },
                );
            }
        }
    }
    if !row2.is_empty() {
        let r2_y = map_y + 26.0;
        let cw = (inner_w - gap * (row2.len().saturating_sub(1) as f32)) / row2.len() as f32;
        for (i, (mid, label, cached)) in row2.iter().enumerate() {
            let rx = inner_x + i as f32 * (cw + gap);
            let rect = LogicalRect::new(rx, r2_y, cw, 22.0);
            let active = *mid == snap.viewed_map_id;
            c.chip(rect, label, active, WorldMapHitTarget::SelectMap(*mid), 10.2);
            if *cached {
                let mut pm_mut = c.pm.as_mut();
                draw_four_point_star(
                    &mut pm_mut,
                    (rx + cw - 5.5) * d,
                    (r2_y + 5.5) * d,
                    2.4 * d,
                    if active { BRIGHT_GOLD } else { EMERALD_ACTIVE },
                );
            }
        }
    }

    // Recessed search input box (`Ctrl+F`).
    let search_y = map_y + 56.0;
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
    if eff.is_empty() {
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
        c.text_trunc(
            &eff,
            search_rect.x + 10.0,
            search_rect.y + 8.0,
            search_rect.w - 36.0,
            11.2,
            FontWeightRole::Regular,
            PARCHMENT_INK,
            TextAlign::Left,
        );
        if !ui.ime_composition.is_empty() {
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
    if !snap.presets.is_empty() {
        let mut px = inner_x;
        for name in snap.presets.iter().take(4) {
            let pw = 75.0;
            if px + pw > inner_x + inner_w + 1.0 {
                break;
            }
            c.chip(
                LogicalRect::new(px, list_y, pw, 20.0),
                name,
                false,
                WorldMapHitTarget::ApplyPreset(name.clone()),
                9.8,
            );
            px += pw + 5.0;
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
    let paint_ms = format!("{:.1}", ui.last_paint_ms.max(0.0));
    let foot_txt = tr_fmt(
        lang,
        "ui.wm.sidebar.footer",
        &[("pin_mb", &pin_mb), ("ms", &paint_ms)],
    );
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
        return 0.0;
    }
    if !snap.catalog_available {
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
        return 0.0;
    }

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
        return 0.0;
    }

    let mut offsets: Vec<(f32, f32)> = Vec::with_capacity(rows.len());
    let mut total_h = 0.0f32;
    for r in &rows {
        let rh = match r {
            VirtualPinRow::GroupHeader { .. } => GROUP_ROW_H,
            VirtualPinRow::CategoryPair { .. } => PAIR_ROW_H,
        };
        offsets.push((total_h, rh));
        total_h += rh;
    }
    let max_scroll = (total_h - list_h).max(0.0);
    let scroll_y = ui.sidebar_scroll_y.clamp(0.0, max_scroll);
    let clip_top = list_y;
    let clip_bottom = list_y + list_h;
    let grid_w = inner_w - 10.0; // reserve scrollbar strip
    let tile_gap = 6.0;
    let tile_w = (grid_w - tile_gap) * 0.5;
    let tile_h = 42.0;

    for (row, &(y_off, rh)) in rows.iter().zip(offsets.iter()) {
        let ry = clip_top + y_off - scroll_y;
        if ry + rh <= clip_top + 1.0 || ry >= clip_bottom - 1.0 {
            continue;
        }
        if ry < clip_top - 4.0 || ry + rh > clip_bottom + 4.0 {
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
                let rect = LogicalRect::new(inner_x, ry + 2.0, grid_w, GROUP_ROW_H - 4.0);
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
                    rect.x + 8.0,
                    rect.y + 5.0,
                    14.0,
                    11.0,
                    FontWeightRole::Bold,
                    ANTIQUE_GOLD,
                    TextAlign::Left,
                );
                c.text_trunc(
                    name,
                    rect.x + 22.0,
                    rect.y + 5.0,
                    rect.w - 82.0,
                    11.2,
                    FontWeightRole::Semibold,
                    PARCHMENT_INK,
                    TextAlign::Left,
                );
                let badge = format!("{selected_in_group}/{total_items}");
                c.text_trunc(
                    &badge,
                    rect.x + rect.w - 58.0,
                    rect.y + 6.0,
                    50.0,
                    10.2,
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
                for (col, item_opt) in pair {
                    let Some(item) = item_opt else {
                        continue;
                    };
                    let tx = inner_x + col as f32 * (tile_w + tile_gap);
                    let rect = LogicalRect::new(tx, ry + 2.0, tile_w, tile_h);
                    let target = WorldMapHitTarget::ToggleLabel(item.label_id);
                    let hov = c.is_hovered(&target);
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
                            7.0 * d,
                            bg,
                        );
                        stroke_rounded_rect(
                            &mut pm_mut,
                            [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
                            7.0 * d,
                            1.0 * d,
                            border,
                        );
                    }
                    draw_category_icon_or_monogram(
                        c,
                        snap.viewed_map_id,
                        item.label_id,
                        &item.name,
                        rect.x + 20.0,
                        rect.y + tile_h * 0.5,
                        28.0,
                        item.selected,
                        bank,
                        has_assets,
                        missing,
                    );
                    if item.selected {
                        let mut pm_mut = c.pm.as_mut();
                        draw_four_point_star(
                            &mut pm_mut,
                            (rect.x + rect.w - 8.5) * d,
                            (rect.y + 8.5) * d,
                            3.2 * d,
                            BRIGHT_GOLD,
                        );
                    }
                    c.text_trunc(
                        &item.name,
                        rect.x + 39.0,
                        rect.y + 6.0,
                        rect.w - 50.0,
                        10.3,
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
                        rect.x + 39.0,
                        rect.y + 23.0,
                        rect.w - 46.0,
                        9.6,
                        FontWeightRole::Regular,
                        if item.selected { BRIGHT_GOLD } else { MUTED_INK },
                        TextAlign::Left,
                    );
                    c.hit(rect, target);
                }
            }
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
    max_scroll
}

fn render_top_right_pills(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    logical_w: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let py = 12.0;
    let ph = 30.0;
    let mut rx = logical_w - 12.0;

    // Close (0 MB)
    let close_w = 96.0;
    rx -= close_w;
    c.pill_button(
        LogicalRect::new(rx, py, close_w, ph),
        &tr(lang, "ui.wm.btn.close"),
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::CloseWindow,
        10.2,
    );
    rx -= 6.0;

    // Settings gear pill
    let set_open = matches!(ui.right_drawer, RightDrawerMode::Settings(_));
    let set_w = 88.0;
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
        draw_gear_icon(&mut pm_mut, (set_rect.x + 15.0) * d, (set_rect.y + ph * 0.5) * d, 6.2 * d, set_fg, d);
    }
    c.text_trunc(
        &tr(lang, "ui.wm.btn.settings"),
        set_rect.x + 25.0,
        set_rect.y + 8.0,
        set_w - 31.0,
        10.4,
        FontWeightRole::Semibold,
        set_fg,
        TextAlign::Center,
    );
    c.hit(set_rect, WorldMapHitTarget::ToggleSettingsDrawer);
    rx -= 6.0;

    // Language cycler
    let lang_w = 52.0;
    rx -= lang_w;
    c.pill_button(
        LogicalRect::new(rx, py, lang_w, ph),
        lang_short_label(lang),
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::CycleLanguage,
        10.4,
    );
    rx -= 6.0;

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
    let sync_w = 104.0;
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
            (sync_rect.x + 12.0) * d,
            (sync_rect.y + ph * 0.5) * d,
            4.2 * d,
            sync_col,
        );
    }
    c.text_trunc(
        &sync_txt,
        sync_rect.x + 20.0,
        sync_rect.y + 8.0,
        sync_w - 28.0,
        10.0,
        FontWeightRole::Semibold,
        sync_col,
        TextAlign::Center,
    );
    c.hit(sync_rect, WorldMapHitTarget::SettingsTab(SettingsTab::RoutesDiag));
    rx -= 6.0;

    // Mode / Power pill (clicking toggles Active <-> Standby)
    let (mode_key, mode_col) = if !snap.engine_active {
        ("ui.cc.mode.standby", AMBER_STANDBY)
    } else if snap.pin_source_mode == "browser_live" {
        ("ui.cc.mode.browser_live", TELEMETRY_CYAN)
    } else {
        ("ui.cc.mode.no_browser", EMERALD_ACTIVE)
    };
    let mode_w = 104.0;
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
fn render_floating_map_controls(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    ui: &WorldMapUiState,
    map_left: f32,
    map_right: f32,
    logical_w: f32,
    logical_h: f32,
    drawer_open: bool,
    visible_pins: usize,
) {
    let d = c.dpi;
    let lang = c.lang;
    let right_edge = if drawer_open {
        (logical_w - DRAWER_W - DRAWER_MARGIN - 12.0).max(map_left + 80.0)
    } else {
        logical_w - 14.0
    };

    // Vertical zoom stack (+ / % / −) at bottom-right.
    let btn_w = 36.0;
    let zx = right_edge - btn_w;
    let mut cy = logical_h - 16.0 - 32.0;
    c.pill_button(
        LogicalRect::new(zx, cy, btn_w, 32.0),
        "−",
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::ZoomOut,
        13.5,
    );
    cy -= 25.0;
    let zoom_pct = format!("{:.0}%", 2f64.powf(ui.camera.zoom) * 100.0);
    {
        let mut pm_mut = c.pm.as_mut();
        fill_rounded_rect(&mut pm_mut, zx * d, cy * d, btn_w * d, 21.0 * d, 10.5 * d, OBS_SURFACE_HEAD);
        stroke_rounded_rect(&mut pm_mut, [zx * d, cy * d, btn_w * d, 21.0 * d], 10.5 * d, 0.9 * d, HAIRLINE_GOLD);
    }
    c.text_trunc(&zoom_pct, zx + 2.0, cy + 4.0, btn_w - 4.0, 9.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Center);
    cy -= 36.0;
    c.pill_button(
        LogicalRect::new(zx, cy, btn_w, 32.0),
        "+",
        false,
        Some(HAIRLINE_GOLD_STRONG),
        WorldMapHitTarget::ZoomIn,
        13.5,
    );

    // Follow / Center reticle icon button (`◎`).
    cy -= 44.0;
    let fol_rect = LogicalRect::new(zx, cy, btn_w, 36.0);
    let fol_hov = c.is_hovered(&WorldMapHitTarget::ToggleFollow);
    let fol_fg = if ui.follow_player {
        DARK_INK
    } else {
        PARCHMENT_INK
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
            if ui.follow_player {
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
            if ui.follow_player {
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

    // HoYoLAB-style Floor Elevator (multi-floor stack when available, else compact Surface/UG toggle).
    if !snap.available_floors.is_empty() {
        let ew = 44.0;
        let ex = right_edge - ew;
        let floors = &snap.available_floors;
        let mut ey = cy - 12.0;
        for (fid, lbl) in floors.iter().take(6).rev() {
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
        let surf_active = ui.selected_floor_id.is_none() && !ui.view_underground;
        c.chip(
            LogicalRect::new(ex, ey, ew, 22.0),
            "G",
            surf_active,
            WorldMapHitTarget::SetFloor(None),
            10.2,
        );
    } else {
        let lw = 84.0;
        let lx = right_edge - lw;
        let ly = cy - 36.0;
        let layer_lbl = if ui.view_underground {
            tr(lang, "ui.wm.btn.underground")
        } else {
            tr(lang, "ui.wm.btn.surface")
        };
        c.pill_button(
            LogicalRect::new(lx, ly, lw, 26.0),
            &layer_lbl,
            ui.view_underground,
            Some(HAIRLINE_GOLD_STRONG),
            WorldMapHitTarget::ToggleUnderground,
            10.0,
        );
    }

    // Bottom-left telemetry pill shifted cleanly to the right of the left sidebar.
    let tel_w = (map_right - map_left - 62.0).clamp(150.0, 320.0);
    if map_right - map_left >= 220.0 {
        let tx = map_left;
        let ty = logical_h - 42.0;
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(&mut pm_mut, tx * d, ty * d, tel_w * d, 26.0 * d, 13.0 * d, OBS_SURFACE_HEAD);
            stroke_rounded_rect(&mut pm_mut, [tx * d, ty * d, tel_w * d, 26.0 * d], 13.0 * d, 0.9 * d, HAIRLINE_GOLD);
            draw_four_point_star(
                &mut pm_mut,
                (tx + 12.0) * d,
                (ty + 13.0) * d,
                3.8 * d,
                if snap.engine_active {
                    EMERALD_ACTIVE
                } else {
                    AMBER_STANDBY
                },
            );
        }
        let coords = format!("({:.0}, {:.0})", ui.camera.center_wy, ui.camera.center_wx);
        let stats_txt = tr_fmt(
            lang,
            "ui.wm.footer.stats",
            &[
                ("pins", &visible_pins.to_string()),
                ("ms", &format!("{:.1}", ui.last_paint_ms)),
            ],
        );
        c.text_trunc(
            &format!("{coords} · {stats_txt}"),
            tx + 21.0,
            ty + 6.0,
            tel_w - 29.0,
            9.8,
            FontWeightRole::Regular,
            PARCHMENT_SECONDARY,
            TextAlign::Left,
        );
    }

    // Bottom-center Recenter pill (only when panned away from player on their map).
    if !ui.follow_player
        && snap.viewed_map_id == snap.player_map_id
        && snap.player_pos.is_some()
        && map_right - map_left >= 360.0
    {
        let rw = 132.0;
        let rx = (map_left + map_right - rw) * 0.5;
        let ry = logical_h - 46.0;
        let rect = LogicalRect::new(rx, ry, rw, 30.0);
        let hov = c.is_hovered(&WorldMapHitTarget::CenterPlayer);
        {
            let mut pm_mut = c.pm.as_mut();
            fill_rounded_rect(
                &mut pm_mut,
                rect.x * d,
                rect.y * d,
                rect.w * d,
                rect.h * d,
                15.0 * d,
                if hov { BRIGHT_GOLD } else { ANTIQUE_GOLD },
            );
            stroke_rounded_rect(
                &mut pm_mut,
                [rect.x * d, rect.y * d, rect.w * d, rect.h * d],
                15.0 * d,
                1.0 * d,
                BRIGHT_GOLD,
            );
            draw_recenter_icon(&mut pm_mut, (rx + 17.0) * d, (ry + 15.0) * d, 6.2 * d, DARK_INK, d);
        }
        c.text_trunc(
            &tr(lang, "ui.wm.btn.recenter"),
            rx + 28.0,
            ry + 8.0,
            rw - 36.0,
            10.6,
            FontWeightRole::Semibold,
            DARK_INK,
            TextAlign::Center,
        );
        c.hit(rect, WorldMapHitTarget::CenterPlayer);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pin_drawer(
    c: &mut UiCtx<'_>,
    snap: &WorldMapSnapshot,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    wm_cache: &mut WorldMapAssetsCache,
    bank: &Mutex<DecodedAssetBank>,
    has_assets: bool,
    missing: &mut Option<MissingAssetCallbacks<'_>>,
) {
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
        return;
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
    if let Some((px, py)) = snap.player_pos
        && snap.viewed_map_id == snap.player_map_id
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

    let mut cur_y = btn_y + 42.0;
    if let Some(ref img_bytes) = det.guide_image_bytes {
        let img_key_len = img_bytes.len();
        let needs_dec = wm_cache
            .guide_img_cache
            .as_ref()
            .is_none_or(|(id, len, _)| id != &det.pin_id || *len != img_key_len);
        if needs_dec
            && let Some(dyn_img) = decode_bounded_image(img_bytes, 2048, 16 * 1024 * 1024)
            && let Some(pm_img) = rgba_image_to_pixmap(&dyn_img.to_rgba8())
        {
            wm_cache.guide_img_cache = Some((det.pin_id.clone(), img_key_len, Arc::new(pm_img)));
        }
        if let Some((_, _, ref gp)) = wm_cache.guide_img_cache {
            let max_ih = 176.0;
            let iw = gp.width().max(1) as f32;
            let ih = gp.height().max(1) as f32;
            let fit = ((inner_w * d) / iw).min((max_ih * d) / ih);
            let dw = iw * fit;
            let dh = ih * fit;
            let gx = pad * d + (inner_w * d - dw) * 0.5;
            let gy = cur_y * d;
            {
                let mut pm_mut = c.pm.as_mut();
                fill_rounded_rect(&mut pm_mut, pad * d, gy, inner_w * d, max_ih * d, 8.0 * d, OBS_SURFACE_INSET);
                stroke_rounded_rect(&mut pm_mut, [pad * d, gy, inner_w * d, max_ih * d], 8.0 * d, 1.0 * d, HAIRLINE_GOLD);
            }
            let paint = PixmapPaint {
                opacity: 1.0,
                quality: FilterQuality::Bilinear,
                ..PixmapPaint::default()
            };
            let tf = Transform::from_scale(dw / iw, dh / ih).post_translate(gx, gy + (max_ih * d - dh) * 0.5);
            c.pm.draw_pixmap(0, 0, (**gp).as_ref(), &paint, tf, None);
            cur_y += max_ih + 12.0;
        }
    }

    let body_text = if det.guide_loading {
        tr(lang, "ui.wm.drawer.guide_loading")
    } else if det.guide_text.trim().is_empty() {
        tr(lang, "ui.wm.drawer.guide_empty")
    } else {
        det.guide_text.clone()
    };
    let footer_reserve = 52.0;
    let text_h = (y + h - footer_reserve - cur_y).max(40.0);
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
    let clipped = c.tr.truncate_line(
        &body_text.replace('\n', " "),
        style,
        inner_w * d * ((text_h / 16.0).floor().max(1.0)),
    );
    let mut pm_mut = c.pm.as_mut();
    let _ = c.tr.draw_text(
        &mut pm_mut,
        &clipped,
        pad * d,
        cur_y * d,
        Some(inner_w * d),
        TextAlign::Left,
        Wrap::Word,
        Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Height(text_h * d)),
        style,
        TextEffect::None,
    );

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
        SettingsTab::Control => 472.0,
        SettingsTab::Hotkeys => 488.0,
        SettingsTab::RoutesDiag => 468.0,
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
    let Some(mut sub_pm) = Pixmap::new(sub_pw, sub_ph) else {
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

    // Remap sub-surface hit regions & IME/slider anchors back to window logical coordinates.
    for mut hr in sub_hits {
        let top = hr.rect.y + body_y;
        let bot = top + hr.rect.h;
        if bot <= body_y + 2.0 || top >= body_y + body_h - 2.0 {
            continue;
        }
        hr.rect.x += x;
        hr.rect.y = top;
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

fn render_control_tab(c: &mut UiCtx<'_>, snap: &WorldMapSnapshot, x: f32, w: f32, body_y: f32) {
    let d = c.dpi;
    let lang = c.lang;

    // Sheet 1: Tracking & Overlays
    let s1_h = 296.0;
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
    c.text_trunc(&tr(lang, "ui.cc.ctrl.hud_pos"), rx + 6.0, ry + 6.0, row_w - 130.0, 10.5, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 122.0, ry + 2.0, 118.0, 22.0),
        &snap.nav_hud_position,
        false,
        None,
        WorldMapHitTarget::CycleHudPos,
        10.0,
    );
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.guide_card"), snap.guide_enabled, WorldMapHitTarget::ToggleGuideCard);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.capture_visible"), snap.capture_visible, WorldMapHitTarget::ToggleCaptureVisible);
    ry += 30.0;
    render_switch_row(c, rx, ry, row_w - 102.0, &tr(lang, "ui.cc.ctrl.live_radar"), snap.radar_enabled, WorldMapHitTarget::ToggleLiveRadar);
    c.pill_button(
        LogicalRect::new(rx + row_w - 98.0, ry + 3.0, 96.0, 22.0),
        &tr(lang, "ui.cc.ctrl.reset_layout"),
        false,
        None,
        WorldMapHitTarget::ResetLayout,
        9.8,
    );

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
    let sheet_h = 472.0;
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
    for (idx, hk) in snap.hotkeys.iter().take(14).enumerate() {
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
    c.text_trunc(&tr(lang, "ui.cc.route.section_title"), x + 12.0, body_y + 8.0, w - 24.0, 11.2, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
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
    let mut rx = x + 12.0;
    for (rid, title) in snap.saved_routes.iter().take(3) {
        let cw = (w - 34.0) / 3.0;
        if rx + cw > x + w - 8.0 {
            break;
        }
        c.chip(LogicalRect::new(rx, body_y + 98.0, cw, 28.0), title, false, WorldMapHitTarget::LoadSavedRoute(rid.clone()), 9.8);
        rx += cw + 5.0;
    }

    // Sheet 2: Zero-Login Sync Journal
    let s2_y = body_y + s1_h + 10.0;
    let s2_h = 104.0;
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
    c.text_trunc(&line, x + 12.0, s2_y + 40.0, w - 24.0, 10.4, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    let clr_p_lbl = if ui.clear_pending_confirm_armed {
        tr(lang, "ui.cc.sync.clear_confirm")
    } else {
        tr(lang, "ui.cc.sync.clear_pending")
    };
    c.pill_button(
        LogicalRect::new(x + 12.0, s2_y + 64.0, 146.0, 24.0),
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
        96,
        64 * 1024 * 1024,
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
