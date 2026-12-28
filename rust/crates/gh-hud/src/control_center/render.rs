//! Pure-Rust Teyvat Craft v4 Control Center renderer (`tiny-skia` + `cosmic-text`, zero GPU).

use super::layout::{
    ControlCenterSnapshot, ControlCenterTab, ControlCenterUiState, HitRegion, HitTarget,
    InputField, LOGICAL_H, LOGICAL_W, LogicalRect, VirtualPinRow, build_visible_pin_rows,
};
use super::theme::{
    AMBER_STANDBY, ANTIQUE_GOLD, BRIGHT_GOLD, CRIMSON_OFFLINE, DARK_INK, EMERALD_ACTIVE,
    HAIRLINE_GOLD, HAIRLINE_GOLD_STRONG, MUTED_INK, OBS_GROUND, OBS_SURFACE_HEAD,
    OBS_SURFACE_HOVER, OBS_SURFACE_INSET, OBS_SURFACE_RAISED, PARCHMENT_INK, PARCHMENT_SECONDARY,
    TAB_ACTIVE_WASH, TELEMETRY_CYAN, ThemeAssets, draw_checkbox, draw_concentric_switch,
    draw_double_bevel_sheet, draw_filigree_frame, draw_four_point_star, draw_line,
    draw_rosette_watermark, draw_scrollbar, draw_slider, fill_rounded_rect, stroke_circle,
    stroke_rounded_rect,
};
use crate::HudResult;
use crate::fonts::{FontWeightRole, HudFonts, TextAlign, TextEffect, TextStyle};
use cosmic_text::{Ellipsize, Wrap};
use gh_core::i18n::t_lang;
use std::time::Instant;
use tiny_skia::{Pixmap, PixmapMut, PixmapPaint, Transform};

const HEADER_H: f32 = 46.0;
const SESSION_H: f32 = 66.0;
const TABS_H: f32 = 34.0;
const FOOTER_H: f32 = 34.0;
const PAD_X: f32 = 12.0;

pub struct RenderOutput {
    pub pixmap: Pixmap,
    pub hits: Vec<HitRegion>,
    pub max_scroll_y: f32,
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

struct Ctx<'a> {
    pm: PixmapMut<'a>,
    tr: &'a mut HudFonts,
    dpi: f32,
    lang: &'a str,
    hits: Vec<HitRegion>,
    hovered: &'a Option<HitTarget>,
    slider_track: Option<(f32, f32)>,
    ime_anchor: (f32, f32),
}

impl<'a> Ctx<'a> {
    fn hit(&mut self, rect: LogicalRect, target: HitTarget) {
        self.hits.push(HitRegion { rect, target });
    }

    fn is_hovered(&self, target: &HitTarget) -> bool {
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
        let _ = self.tr.draw_text(
            &mut self.pm,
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
        target: HitTarget,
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
        fill_rounded_rect(
            &mut self.pm,
            rect.x * d,
            rect.y * d,
            rect.w * d,
            rect.h * d,
            rect.h * 0.5 * d,
            bg,
        );
        stroke_rounded_rect(
            &mut self.pm,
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
        target: HitTarget,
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
        fill_rounded_rect(
            &mut self.pm,
            rect.x * d,
            rect.y * d,
            rect.w * d,
            rect.h * d,
            6.0 * d,
            bg,
        );
        stroke_rounded_rect(
            &mut self.pm,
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

pub fn render_control_center(
    snap: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
    dpi_scale: f32,
    text_renderer: &mut HudFonts,
    assets: &mut ThemeAssets,
) -> HudResult<RenderOutput> {
    let t0 = Instant::now();
    let dpi = dpi_scale.clamp(1.0, 2.5);
    let pw = (LOGICAL_W * dpi).round().max(1.0) as u32;
    let ph = (LOGICAL_H * dpi).round().max(1.0) as u32;
    let mut pixmap = Pixmap::new(pw, ph)
        .ok_or_else(|| crate::HudError::InvalidBuffer("failed to allocate control center pixmap".into()))?;

    // Obsidian base + Nebula backdrop + Rosette watermark.
    let mut pm = pixmap.as_mut();
    fill_rounded_rect(&mut pm, 0.0, 0.0, pw as f32, ph as f32, 0.0, OBS_GROUND);
    if let Some(bg) = assets.backdrop_for_size(pw, ph) {
        pm.draw_pixmap(0, 0, bg.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
    draw_rosette_watermark(&mut pm, pw as f32 * 0.5, ph as f32 * 0.54, 150.0 * dpi, dpi);

    // Header bar background + emblem.
    fill_rounded_rect(&mut pm, 0.0, 0.0, pw as f32, HEADER_H * dpi, 0.0, OBS_SURFACE_HEAD);
    draw_line(&mut pm, 0.0, HEADER_H * dpi, pw as f32, HEADER_H * dpi, 1.0 * dpi, HAIRLINE_GOLD);
    let emblem_px = (28.0 * dpi).round().max(16.0) as u32;
    if let Some(emb) = assets.emblem_for_size(emblem_px) {
        pm.draw_pixmap(
            (PAD_X * dpi).round() as i32,
            (((HEADER_H - 28.0) * 0.5) * dpi).round() as i32,
            emb.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }

    let mut max_scroll_y = 0.0f32;
    let lang = if snap.lang.is_empty() { "en" } else { snap.lang.as_str() };
    text_renderer.ensure_sc_fonts_for_lang(lang);
    let mut c = Ctx {
        pm,
        tr: text_renderer,
        dpi,
        lang,
        hits: Vec::with_capacity(96),
        hovered: &ui.hovered_target,
        slider_track: None,
        ime_anchor: (20.0, 200.0),
    };

    // Header text, version badge, mode pill, language switcher.
    c.text_trunc(
        &tr(lang, "ui.cc.window_title"),
        PAD_X + 36.0,
        13.0,
        245.0,
        13.5,
        FontWeightRole::Semibold,
        PARCHMENT_INK,
        TextAlign::Left,
    );
    let ver_str = format!("v{}", snap.version.trim_start_matches(['v', 'V']));
    let ver_rect = LogicalRect::new(298.0, 12.0, 62.0, 22.0);
    fill_rounded_rect(&mut c.pm, ver_rect.x * dpi, ver_rect.y * dpi, ver_rect.w * dpi, ver_rect.h * dpi, 11.0 * dpi, OBS_SURFACE_INSET);
    stroke_rounded_rect(&mut c.pm, [ver_rect.x * dpi, ver_rect.y * dpi, ver_rect.w * dpi, ver_rect.h * dpi], 11.0 * dpi, 1.0 * dpi, HAIRLINE_GOLD);
    c.text_trunc(&ver_str, ver_rect.x + 4.0, ver_rect.y + 4.0, ver_rect.w - 8.0, 11.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Center);

    let (mode_key, mode_color) = if !snap.engine_active {
        ("ui.cc.mode.standby", AMBER_STANDBY)
    } else if snap.pin_source_mode == "browser_live" {
        ("ui.cc.mode.browser_live", TELEMETRY_CYAN)
    } else {
        ("ui.cc.mode.no_browser", EMERALD_ACTIVE)
    };
    let mode_rect = LogicalRect::new(368.0, 12.0, 118.0, 22.0);
    fill_rounded_rect(&mut c.pm, mode_rect.x * dpi, mode_rect.y * dpi, mode_rect.w * dpi, mode_rect.h * dpi, 11.0 * dpi, OBS_SURFACE_INSET);
    stroke_rounded_rect(&mut c.pm, [mode_rect.x * dpi, mode_rect.y * dpi, mode_rect.w * dpi, mode_rect.h * dpi], 11.0 * dpi, 1.0 * dpi, mode_color);
    draw_four_point_star(&mut c.pm, (mode_rect.x + 12.0) * dpi, (mode_rect.y + 11.0) * dpi, 5.0 * dpi, mode_color);
    c.text_trunc(&tr(lang, mode_key), mode_rect.x + 20.0, mode_rect.y + 4.0, mode_rect.w - 26.0, 11.0, FontWeightRole::Semibold, mode_color, TextAlign::Center);

    c.pill_button(
        LogicalRect::new(LOGICAL_W - PAD_X - 72.0, 11.0, 72.0, 24.0),
        lang_short_label(lang),
        false,
        Some(HAIRLINE_GOLD_STRONG),
        HitTarget::CycleLanguage,
        11.0,
    );

    // Session Band.
    let sy = HEADER_H + 6.0;
    let sw = LOGICAL_W - PAD_X * 2.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * dpi, sy * dpi, sw * dpi, (SESSION_H - 8.0) * dpi, dpi);
    let star_col = if snap.engine_active { EMERALD_ACTIVE } else { AMBER_STANDBY };
    draw_four_point_star(&mut c.pm, (PAD_X + 14.0) * dpi, (sy + 18.0) * dpi, 6.0 * dpi, star_col);
    let map_line = if snap.floor_badge.is_empty() {
        snap.current_map_name.clone()
    } else {
        format!("{} · {}", snap.current_map_name, snap.floor_badge)
    };
    c.text_trunc(&map_line, PAD_X + 26.0, sy + 10.0, 198.0, 12.0, FontWeightRole::Semibold, PARCHMENT_INK, TextAlign::Left);
    c.text_trunc(&snap.coords_text, PAD_X + 26.0, sy + 28.0, 130.0, 11.0, FontWeightRole::Regular, TELEMETRY_CYAN, TextAlign::Left);

    let (sync_txt, sync_col) = if snap.sync_mismatch {
        (tr(lang, "ui.cc.sync.mismatch"), AMBER_STANDBY)
    } else if snap.sync_pending_ops > 0 {
        (
            tr_fmt(lang, "ui.cc.sync.pending", &[("count", &snap.sync_pending_ops.to_string())]),
            AMBER_STANDBY,
        )
    } else if snap.sync_provider == "offline" || snap.sync_provider.is_empty() {
        (tr(lang, "ui.cc.sync.offline"), PARCHMENT_SECONDARY)
    } else {
        (tr(lang, "ui.cc.sync.clean"), EMERALD_ACTIVE)
    };
    c.text_trunc(&sync_txt, PAD_X + 158.0, sy + 28.0, 124.0, 11.0, FontWeightRole::Semibold, sync_col, TextAlign::Left);

    // Right side of Session Band: Power segmented pills + Map/Game CTAs.
    let rx = LOGICAL_W - PAD_X - 252.0;
    let pw_w = 78.0;
    c.pill_button(
        LogicalRect::new(rx, sy + 7.0, pw_w, 21.0),
        &tr(lang, "ui.cc.power.active"),
        snap.engine_active,
        None,
        HitTarget::PowerActive,
        10.8,
    );
    c.pill_button(
        LogicalRect::new(rx + pw_w + 4.0, sy + 7.0, pw_w, 21.0),
        &tr(lang, "ui.cc.power.standby"),
        !snap.engine_active,
        None,
        HitTarget::PowerStandby,
        10.8,
    );
    let quit_lbl = if ui.quit_confirm_armed {
        tr(lang, "ui.cc.power.quit_confirm")
    } else {
        tr(lang, "ui.cc.power.quit")
    };
    c.pill_button(
        LogicalRect::new(rx + (pw_w + 4.0) * 2.0, sy + 7.0, 78.0, 21.0),
        &quit_lbl,
        false,
        Some(if ui.quit_confirm_armed { CRIMSON_OFFLINE } else { HAIRLINE_GOLD }),
        HitTarget::PowerQuit,
        10.8,
    );
    c.pill_button(
        LogicalRect::new(rx, sy + 32.0, 122.0, 21.0),
        &tr(lang, "ui.cc.btn.open_web_map"),
        false,
        None,
        HitTarget::OpenWebMap,
        10.8,
    );
    c.pill_button(
        LogicalRect::new(rx + 126.0, sy + 32.0, 116.0, 21.0),
        &tr(lang, "ui.cc.btn.switch_game"),
        true,
        None,
        HitTarget::SwitchGame,
        10.8,
    );

    // Flush 4-Tab Bar.
    let ty = HEADER_H + SESSION_H;
    fill_rounded_rect(&mut c.pm, 0.0, ty * dpi, pw as f32, TABS_H * dpi, 0.0, OBS_SURFACE_HEAD);
    draw_line(&mut c.pm, 0.0, (ty + TABS_H) * dpi, pw as f32, (ty + TABS_H) * dpi, 1.0 * dpi, HAIRLINE_GOLD);
    let tab_defs = [
        (ControlCenterTab::Pins, "ui.cc.tab.pins"),
        (ControlCenterTab::Control, "ui.cc.tab.control"),
        (ControlCenterTab::Hotkeys, "ui.cc.tab.hotkeys"),
        (ControlCenterTab::RoutesDiag, "ui.cc.tab.routes_diag"),
    ];
    let tab_w = LOGICAL_W / 4.0;
    for (i, (tab, key)) in tab_defs.iter().enumerate() {
        let tx = i as f32 * tab_w;
        let rect = LogicalRect::new(tx, ty, tab_w, TABS_H);
        let active = ui.active_tab == *tab;
        let target = HitTarget::Tab(*tab);
        if active {
            fill_rounded_rect(&mut c.pm, tx * dpi, ty * dpi, tab_w * dpi, TABS_H * dpi, 0.0, TAB_ACTIVE_WASH);
            draw_line(&mut c.pm, (tx + 8.0) * dpi, (ty + TABS_H - 1.5) * dpi, (tx + tab_w - 8.0) * dpi, (ty + TABS_H - 1.5) * dpi, 2.2 * dpi, BRIGHT_GOLD);
        } else if c.is_hovered(&target) {
            fill_rounded_rect(&mut c.pm, tx * dpi, ty * dpi, tab_w * dpi, TABS_H * dpi, 0.0, [0xFF, 0xFF, 0xFF, 0x0C]);
        }
        c.text_trunc(
            &tr(lang, key),
            tx + 6.0,
            ty + 9.0,
            tab_w - 12.0,
            12.0,
            FontWeightRole::Semibold,
            if active { PARCHMENT_INK } else { MUTED_INK },
            TextAlign::Center,
        );
        c.hit(rect, target);
    }

    // Main tab viewport.
    let body_y = ty + TABS_H + 8.0;
    let body_h = LOGICAL_H - FOOTER_H - body_y - 6.0;
    match ui.active_tab {
        ControlCenterTab::Pins => {
            max_scroll_y = render_pins_tab(&mut c, snap, ui, body_y, body_h);
        }
        ControlCenterTab::Control => {
            render_control_tab(&mut c, snap, body_y);
        }
        ControlCenterTab::Hotkeys => {
            render_hotkeys_tab(&mut c, snap, ui, body_y);
        }
        ControlCenterTab::RoutesDiag => {
            render_routes_diag_tab(&mut c, snap, ui, body_y);
        }
    }

    // Sticky Footer.
    let fy = LOGICAL_H - FOOTER_H;
    fill_rounded_rect(&mut c.pm, 0.0, fy * dpi, pw as f32, FOOTER_H * dpi, 0.0, OBS_SURFACE_HEAD);
    draw_line(&mut c.pm, 0.0, fy * dpi, pw as f32, fy * dpi, 1.0 * dpi, HAIRLINE_GOLD);
    let pin_mb = format!("{:.1}", snap.pin_index_bytes as f64 / (1024.0 * 1024.0));
    let paint_ms = format!("{:.1}", ui.last_paint_ms.max(0.0));
    let stats_txt = tr_fmt(
        lang,
        "ui.cc.footer.stats",
        &[("pin_mb", &pin_mb), ("paint_ms", &paint_ms)],
    );
    c.text_trunc(&stats_txt, PAD_X + 2.0, fy + 10.0, 380.0, 11.0, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(LOGICAL_W - PAD_X - 118.0, fy + 6.0, 118.0, 22.0),
        &tr(lang, "ui.cc.footer.close"),
        false,
        Some(HAIRLINE_GOLD_STRONG),
        HitTarget::CloseWindow,
        11.0,
    );

    // Outer filigree perimeter frame on top.
    draw_filigree_frame(&mut c.pm, pw as f32, ph as f32, dpi);

    let hits = c.hits;
    let slider_track_logical = c.slider_track;
    let ime_anchor_logical = c.ime_anchor;
    let elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(RenderOutput {
        pixmap,
        hits,
        max_scroll_y,
        slider_track_logical,
        ime_anchor_logical,
        paint_ms: elapsed_ms,
    })
}

fn render_pins_tab(
    c: &mut Ctx<'_>,
    snap: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
    body_y: f32,
    body_h: f32,
) -> f32 {
    let d = c.dpi;
    let lang = c.lang;
    let full_w = LOGICAL_W - PAD_X * 2.0;

    // 7-map selector pill strip (compact single row if <= 7 maps).
    let map_count = snap.maps.len().max(1);
    let gap = 4.0;
    let chip_w = (full_w - gap * (map_count.saturating_sub(1) as f32)) / map_count as f32;
    for (i, m) in snap.maps.iter().enumerate() {
        let rx = PAD_X + i as f32 * (chip_w + gap);
        let rect = LogicalRect::new(rx, body_y, chip_w, 24.0);
        let active = m.map_id == snap.selected_map_id;
        c.chip(rect, &m.label, active, HitTarget::SelectMap(m.map_id), 10.6);
        if m.cached {
            draw_four_point_star(
                &mut c.pm,
                (rx + chip_w - 6.0) * d,
                (body_y + 6.0) * d,
                2.5 * d,
                if active { BRIGHT_GOLD } else { EMERALD_ACTIVE },
            );
        }
    }

    // Recessed search input + IME composition underline + clear button.
    let s_y = body_y + 32.0;
    let s_rect = LogicalRect::new(PAD_X, s_y, full_w, 30.0);
    let search_focused = ui.focused_input == Some(InputField::SearchPins);
    fill_rounded_rect(&mut c.pm, s_rect.x * d, s_rect.y * d, s_rect.w * d, s_rect.h * d, 8.0 * d, OBS_SURFACE_INSET);
    stroke_rounded_rect(
        &mut c.pm,
        [s_rect.x * d, s_rect.y * d, s_rect.w * d, s_rect.h * d],
        8.0 * d,
        1.1 * d,
        if search_focused { BRIGHT_GOLD } else { HAIRLINE_GOLD },
    );
    let eff = ui.effective_search_text();
    if eff.is_empty() {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.search_placeholder"),
            s_rect.x + 12.0,
            s_rect.y + 7.0,
            s_rect.w - 42.0,
            12.0,
            FontWeightRole::Regular,
            MUTED_INK,
            TextAlign::Left,
        );
    } else {
        c.text_trunc(
            &eff,
            s_rect.x + 12.0,
            s_rect.y + 7.0,
            s_rect.w - 42.0,
            12.0,
            FontWeightRole::Regular,
            PARCHMENT_INK,
            TextAlign::Left,
        );
        if !ui.ime_composition.is_empty() {
            draw_line(
                &mut c.pm,
                (s_rect.x + 12.0) * d,
                (s_rect.y + 24.0) * d,
                (s_rect.x + 120.0).min(s_rect.x + s_rect.w - 36.0) * d,
                (s_rect.y + 24.0) * d,
                1.2 * d,
                BRIGHT_GOLD,
            );
        }
    }
    if search_focused {
        c.ime_anchor = (s_rect.x + 12.0, s_rect.y + 26.0);
    }
    c.hit(LogicalRect::new(s_rect.x, s_rect.y, s_rect.w - 30.0, s_rect.h), HitTarget::FocusSearch);
    if !eff.is_empty() {
        let clr = LogicalRect::new(s_rect.x + s_rect.w - 28.0, s_rect.y + 4.0, 22.0, 22.0);
        c.text_trunc("×", clr.x, clr.y + 2.0, clr.w, 13.0, FontWeightRole::Bold, MUTED_INK, TextAlign::Center);
        c.hit(clr, HitTarget::ClearSearch);
    }

    // Filter / preset chip row.
    let c_y = s_y + 38.0;
    let selected_total: usize = snap
        .groups
        .iter()
        .flat_map(|g| g.items.iter())
        .filter(|it| it.selected)
        .count();
    let sel_lbl = tr_fmt(lang, "ui.cc.pins.selected_count", &[("count", &selected_total.to_string())]);
    c.chip(LogicalRect::new(PAD_X, c_y, 92.0, 24.0), &tr(lang, "ui.cc.pins.selected_only"), ui.selected_only, HitTarget::ToggleSelectedOnly, 11.0);
    c.chip(LogicalRect::new(PAD_X + 96.0, c_y, 68.0, 24.0), &tr(lang, "ui.cc.pins.clear_all"), false, HitTarget::ClearFilters, 11.0);
    c.chip(LogicalRect::new(PAD_X + 168.0, c_y, 98.0, 24.0), &tr(lang, "ui.cc.pins.show_marked"), snap.show_marked_on_radar, HitTarget::ToggleShowMarked, 11.0);
    c.chip(LogicalRect::new(PAD_X + 270.0, c_y, 82.0, 24.0), &tr(lang, "ui.cc.pins.save_preset"), false, HitTarget::SavePreset, 11.0);
    c.text_trunc(&sel_lbl, PAD_X + 358.0, c_y + 5.0, full_w - 358.0, 11.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Right);

    // Optional saved presets row.
    let mut list_y = c_y + 32.0;
    if !snap.presets.is_empty() {
        let mut px = PAD_X;
        for name in snap.presets.iter().take(5) {
            let pw = 96.0;
            if px + pw > LOGICAL_W - PAD_X {
                break;
            }
            c.chip(LogicalRect::new(px, list_y, pw, 22.0), name, false, HitTarget::ApplyPreset(name.clone()), 10.6);
            px += pw + 5.0;
        }
        list_y += 28.0;
    }

    // Virtualized category sheet.
    let list_h = (body_y + body_h - list_y).max(60.0);
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, list_y * d, full_w * d, list_h * d, d);

    if snap.catalog_loading {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.loading_catalog"),
            PAD_X + 16.0,
            list_y + list_h * 0.44,
            full_w - 32.0,
            12.5,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Center,
        );
        return 0.0;
    }
    if !snap.catalog_available {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.empty_catalog"),
            PAD_X + 16.0,
            list_y + list_h * 0.36,
            full_w - 32.0,
            12.5,
            FontWeightRole::Semibold,
            PARCHMENT_SECONDARY,
            TextAlign::Center,
        );
        c.pill_button(
            LogicalRect::new(LOGICAL_W * 0.5 - 92.0, list_y + list_h * 0.48, 184.0, 28.0),
            &tr(lang, "ui.cc.pins.download_catalog"),
            true,
            None,
            HitTarget::DownloadCatalog,
            11.5,
        );
        return 0.0;
    }

    let rows = build_visible_pin_rows(snap, ui);
    if rows.is_empty() {
        c.text_trunc(
            &tr(lang, "ui.cc.pins.no_matches"),
            PAD_X + 16.0,
            list_y + list_h * 0.44,
            full_w - 32.0,
            12.0,
            FontWeightRole::Regular,
            MUTED_INK,
            TextAlign::Center,
        );
        return 0.0;
    }

    let row_h = 28.0;
    let pad_top = 8.0;
    let inner_h = (list_h - pad_top * 2.0).max(row_h);
    let total_h = rows.len() as f32 * row_h;
    let max_scroll = (total_h - inner_h).max(0.0);
    let scroll_y = ui.scroll_y.clamp(0.0, max_scroll);
    let first_idx = (scroll_y / row_h).floor().max(0.0) as usize;
    let vis_count = (inner_h / row_h).ceil() as usize + 1;
    let end_idx = (first_idx + vis_count).min(rows.len());

    let clip_top = list_y + pad_top;
    let clip_bottom = list_y + list_h - pad_top;
    for (idx, row) in rows[first_idx..end_idx].iter().enumerate() {
        let ry = clip_top + (first_idx + idx) as f32 * row_h - scroll_y;
        if ry < clip_top - 2.0 || ry + row_h > clip_bottom + 2.0 {
            continue;
        }
        let rx = PAD_X + 10.0;
        let rw = full_w - 28.0;
        match row {
            VirtualPinRow::GroupHeader {
                group_id,
                name,
                selected_in_group,
                total_items,
                collapsed,
            } => {
                let rect = LogicalRect::new(rx, ry + 1.0, rw, row_h - 2.0);
                let target = HitTarget::ToggleGroup(*group_id);
                let bg = if c.is_hovered(&target) {
                    OBS_SURFACE_HOVER
                } else {
                    OBS_SURFACE_RAISED
                };
                fill_rounded_rect(&mut c.pm, rect.x * d, rect.y * d, rect.w * d, rect.h * d, 6.0 * d, bg);
                let glyph = if *collapsed { "▸" } else { "▾" };
                c.text_trunc(glyph, rect.x + 8.0, rect.y + 5.0, 14.0, 11.5, FontWeightRole::Bold, ANTIQUE_GOLD, TextAlign::Left);
                c.text_trunc(name, rect.x + 24.0, rect.y + 5.0, rw - 92.0, 11.5, FontWeightRole::Semibold, PARCHMENT_INK, TextAlign::Left);
                let badge = format!("{selected_in_group}/{total_items}");
                c.text_trunc(
                    &badge,
                    rect.x + rw - 66.0,
                    rect.y + 6.0,
                    58.0,
                    11.0,
                    FontWeightRole::Semibold,
                    if *selected_in_group > 0 { BRIGHT_GOLD } else { MUTED_INK },
                    TextAlign::Right,
                );
                c.hit(rect, target);
            }
            VirtualPinRow::Category {
                label_id,
                name,
                total_count,
                collected_count,
                selected,
            } => {
                let rect = LogicalRect::new(rx + 8.0, ry + 1.0, rw - 8.0, row_h - 2.0);
                let target = HitTarget::ToggleLabel(*label_id);
                let hov = c.is_hovered(&target);
                if hov || *selected {
                    fill_rounded_rect(
                        &mut c.pm,
                        rect.x * d,
                        rect.y * d,
                        rect.w * d,
                        rect.h * d,
                        5.0 * d,
                        if *selected { TAB_ACTIVE_WASH } else { [0xFF, 0xFF, 0xFF, 0x0A] },
                    );
                }
                draw_checkbox(&mut c.pm, (rect.x + 6.0) * d, (rect.y + 5.0) * d, 16.0 * d, *selected, hov, d);
                c.text_trunc(
                    name,
                    rect.x + 29.0,
                    rect.y + 5.0,
                    rect.w - 108.0,
                    11.5,
                    if *selected { FontWeightRole::Semibold } else { FontWeightRole::Regular },
                    if *selected { PARCHMENT_INK } else { PARCHMENT_SECONDARY },
                    TextAlign::Left,
                );
                let cnt = format!("{collected_count}/{total_count}");
                c.text_trunc(&cnt, rect.x + rect.w - 76.0, rect.y + 6.0, 68.0, 11.0, FontWeightRole::Regular, MUTED_INK, TextAlign::Right);
                c.hit(rect, target);
            }
        }
    }

    draw_scrollbar(
        &mut c.pm,
        [(PAD_X + full_w - 11.0) * d, clip_top * d, 5.0 * d, inner_h * d],
        scroll_y * d,
        max_scroll * d,
        inner_h * d,
        d,
    );
    max_scroll
}

fn render_switch_row(
    c: &mut Ctx<'_>,
    x: f32,
    y: f32,
    w: f32,
    label: &str,
    on: bool,
    target: HitTarget,
) {
    let d = c.dpi;
    let rect = LogicalRect::new(x, y, w, 30.0);
    let hov = c.is_hovered(&target);
    if hov {
        fill_rounded_rect(&mut c.pm, rect.x * d, rect.y * d, rect.w * d, rect.h * d, 6.0 * d, [0xFF, 0xFF, 0xFF, 0x09]);
    }
    c.text_trunc(label, x + 8.0, y + 7.0, w - 58.0, 11.8, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    draw_concentric_switch(&mut c.pm, [(x + w - 46.0) * d, (y + 5.0) * d, 38.0 * d, 20.0 * d], on, hov, d);
    c.hit(rect, target);
}

fn render_control_tab(c: &mut Ctx<'_>, snap: &ControlCenterSnapshot, body_y: f32) {
    let d = c.dpi;
    let lang = c.lang;
    let full_w = LOGICAL_W - PAD_X * 2.0;

    // Sheet 1: Tracking & Overlays
    let s1_h = 304.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, body_y * d, full_w * d, s1_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.ctrl.section_tracking"), PAD_X + 14.0, body_y + 10.0, full_w - 28.0, 12.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (body_y + 30.0) * d, (PAD_X + full_w - 12.0) * d, (body_y + 30.0) * d, 1.0 * d, HAIRLINE_GOLD);

    let mut ry = body_y + 36.0;
    let row_w = full_w - 24.0;
    let rx = PAD_X + 12.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.no_browser_fallback"), snap.no_browser_fallback_enabled, HitTarget::ToggleNoBrowserFallback);
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.auto_sync"), snap.auto_sync_m, HitTarget::ToggleAutoSync);
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.minimap_360"), snap.minimap_tracking_enabled, HitTarget::ToggleMinimap360);
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.mini_hud"), snap.nav_hud_enabled, HitTarget::ToggleMiniHud);
    ry += 34.0;
    // HUD Position cycler row
    c.text_trunc(&tr(lang, "ui.cc.ctrl.hud_pos"), rx + 8.0, ry + 6.0, 220.0, 11.5, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    c.pill_button(
        LogicalRect::new(rx + row_w - 146.0, ry + 2.0, 138.0, 23.0),
        &snap.nav_hud_position,
        false,
        None,
        HitTarget::CycleHudPos,
        11.0,
    );
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.guide_card"), snap.guide_enabled, HitTarget::ToggleGuideCard);
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w, &tr(lang, "ui.cc.ctrl.capture_visible"), snap.capture_visible, HitTarget::ToggleCaptureVisible);
    ry += 32.0;
    render_switch_row(c, rx, ry, row_w - 134.0, &tr(lang, "ui.cc.ctrl.live_radar"), snap.radar_enabled, HitTarget::ToggleLiveRadar);
    c.pill_button(
        LogicalRect::new(rx + row_w - 126.0, ry + 3.0, 118.0, 24.0),
        &tr(lang, "ui.cc.ctrl.reset_layout"),
        false,
        None,
        HitTarget::ResetLayout,
        11.0,
    );

    // Sheet 2: Audio Cues
    let s2_y = body_y + s1_h + 12.0;
    let s2_h = 160.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, s2_y * d, full_w * d, s2_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.ctrl.section_audio"), PAD_X + 14.0, s2_y + 10.0, full_w - 28.0, 12.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (s2_y + 30.0) * d, (PAD_X + full_w - 12.0) * d, (s2_y + 30.0) * d, 1.0 * d, HAIRLINE_GOLD);

    render_switch_row(c, rx, s2_y + 36.0, row_w, &tr(lang, "ui.cc.ctrl.audio_master"), snap.audio_enabled, HitTarget::ToggleAudioMaster);
    let vy = s2_y + 72.0;
    c.text_trunc(&tr(lang, "ui.cc.ctrl.audio_volume"), rx + 8.0, vy + 4.0, 80.0, 11.5, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
    let sl_x = rx + 96.0;
    let sl_w = row_w - 230.0;
    draw_slider(&mut c.pm, sl_x * d, vy * d, sl_w * d, 24.0 * d, snap.audio_volume.clamp(0, 100) as f32 / 100.0, d);
    c.slider_track = Some((sl_x, sl_w));
    c.hit(LogicalRect::new(sl_x - 6.0, vy, sl_w + 12.0, 24.0), HitTarget::VolumeSlider);
    c.text_trunc(&format!("{}%", snap.audio_volume.clamp(0, 100)), sl_x + sl_w + 10.0, vy + 4.0, 42.0, 11.5, FontWeightRole::Semibold, BRIGHT_GOLD, TextAlign::Right);
    c.pill_button(
        LogicalRect::new(rx + row_w - 72.0, vy + 1.0, 64.0, 22.0),
        &tr(lang, "ui.cc.ctrl.test_sound"),
        false,
        None,
        HitTarget::TestSound,
        11.0,
    );

    let cy = s2_y + 112.0;
    let cw = (row_w - 18.0) / 4.0;
    let cues = [
        ("ui.cc.ctrl.cue_success", snap.cue_success, "success"),
        ("ui.cc.ctrl.cue_info", snap.cue_info, "info"),
        ("ui.cc.ctrl.cue_warning", snap.cue_warning, "warning"),
        ("ui.cc.ctrl.cue_arrive", snap.cue_arrive, "arrive"),
    ];
    for (i, (key, on, cue_id)) in cues.iter().enumerate() {
        c.chip(LogicalRect::new(rx + i as f32 * (cw + 6.0), cy, cw, 28.0), &tr(lang, key), *on, HitTarget::ToggleCue(cue_id), 11.0);
    }
}

fn render_hotkeys_tab(
    c: &mut Ctx<'_>,
    snap: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
    body_y: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let full_w = LOGICAL_W - PAD_X * 2.0;
    let sheet_h = 472.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, body_y * d, full_w * d, sheet_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.hk.title"), PAD_X + 14.0, body_y + 12.0, 260.0, 12.5, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    c.text_trunc(&tr(lang, "ui.cc.hk.hint"), PAD_X + 14.0, body_y + 30.0, 360.0, 11.0, FontWeightRole::Regular, MUTED_INK, TextAlign::Left);
    let reset_lbl = if ui.reset_hk_confirm_armed {
        tr(lang, "ui.cc.hk.reset_confirm")
    } else {
        tr(lang, "ui.cc.hk.reset_defaults")
    };
    c.pill_button(
        LogicalRect::new(PAD_X + full_w - 134.0, body_y + 14.0, 120.0, 26.0),
        &reset_lbl,
        false,
        Some(if ui.reset_hk_confirm_armed { CRIMSON_OFFLINE } else { HAIRLINE_GOLD }),
        HitTarget::ResetHotkeys,
        11.0,
    );
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (body_y + 52.0) * d, (PAD_X + full_w - 12.0) * d, (body_y + 52.0) * d, 1.0 * d, HAIRLINE_GOLD);

    let cols = 2usize;
    let gap_x = 10.0;
    let cell_w = (full_w - 24.0 - gap_x) / cols as f32;
    let cell_h = 48.0;
    let gap_y = 8.0;
    for (idx, hk) in snap.hotkeys.iter().take(14).enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let x = PAD_X + 12.0 + col as f32 * (cell_w + gap_x);
        let y = body_y + 64.0 + row as f32 * (cell_h + gap_y);
        let rect = LogicalRect::new(x, y, cell_w, cell_h);
        let recording = ui.recording_hotkey.as_deref() == Some(hk.action.as_str());
        let target = HitTarget::RecordHotkey(hk.action.clone());
        let hov = c.is_hovered(&target);
        fill_rounded_rect(
            &mut c.pm,
            x * d,
            y * d,
            cell_w * d,
            cell_h * d,
            7.0 * d,
            if recording { TAB_ACTIVE_WASH } else if hov { OBS_SURFACE_HOVER } else { OBS_SURFACE_INSET },
        );
        let border = if recording || hk.severity == "error" {
            CRIMSON_OFFLINE
        } else if hk.severity == "warn" {
            AMBER_STANDBY
        } else if hov {
            HAIRLINE_GOLD_STRONG
        } else {
            HAIRLINE_GOLD
        };
        stroke_rounded_rect(&mut c.pm, [x * d, y * d, cell_w * d, cell_h * d], 7.0 * d, 1.0 * d, border);
        let dot_col = match hk.severity.as_str() {
            "error" => CRIMSON_OFFLINE,
            "warn" => AMBER_STANDBY,
            "info" => TELEMETRY_CYAN,
            _ => EMERALD_ACTIVE,
        };
        stroke_circle(&mut c.pm, (x + 12.0) * d, (y + 15.0) * d, 3.2 * d, 1.4 * d, dot_col);
        c.text_trunc(&hk.label, x + 22.0, y + 7.0, cell_w - 30.0, 11.0, FontWeightRole::Regular, PARCHMENT_SECONDARY, TextAlign::Left);
        let key_txt = if recording {
            tr(lang, "ui.cc.hk.recording")
        } else if hk.binding.is_empty() {
            "—".to_owned()
        } else {
            hk.binding.clone()
        };
        c.text_trunc(
            &key_txt,
            x + 12.0,
            y + 25.0,
            cell_w - 24.0,
            11.8,
            FontWeightRole::Semibold,
            if recording { CRIMSON_OFFLINE } else { BRIGHT_GOLD },
            TextAlign::Left,
        );
        c.hit(rect, target);
    }
}

fn render_routes_diag_tab(
    c: &mut Ctx<'_>,
    snap: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
    body_y: f32,
) {
    let d = c.dpi;
    let lang = c.lang;
    let full_w = LOGICAL_W - PAD_X * 2.0;

    // Sheet 1: Active Route + Saved Route quick-load
    let s1_h = 152.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, body_y * d, full_w * d, s1_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.route.section_title"), PAD_X + 14.0, body_y + 10.0, 320.0, 12.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (body_y + 30.0) * d, (PAD_X + full_w - 12.0) * d, (body_y + 30.0) * d, 1.0 * d, HAIRLINE_GOLD);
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
    c.text_trunc(&r_line, PAD_X + 14.0, body_y + 40.0, full_w - 28.0, 11.5, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    c.pill_button(LogicalRect::new(PAD_X + 14.0, body_y + 64.0, 86.0, 24.0), &tr(lang, "ui.cc.route.prev"), false, None, HitTarget::RoutePrev, 11.0);
    c.pill_button(LogicalRect::new(PAD_X + 106.0, body_y + 64.0, 86.0, 24.0), &tr(lang, "ui.cc.route.next"), false, None, HitTarget::RouteNext, 11.0);
    let clr_r_lbl = if ui.clear_route_confirm_armed {
        tr(lang, "ui.cc.route.clear_confirm")
    } else {
        tr(lang, "ui.cc.route.clear")
    };
    c.pill_button(
        LogicalRect::new(PAD_X + 198.0, body_y + 64.0, 86.0, 24.0),
        &clr_r_lbl,
        false,
        Some(if ui.clear_route_confirm_armed { CRIMSON_OFFLINE } else { HAIRLINE_GOLD }),
        HitTarget::RouteClear,
        11.0,
    );
    let mut rx = PAD_X + 14.0;
    for (rid, title) in snap.saved_routes.iter().take(4) {
        let w = 128.0;
        if rx + w > LOGICAL_W - PAD_X - 8.0 {
            break;
        }
        c.chip(LogicalRect::new(rx, body_y + 104.0, w, 28.0), title, false, HitTarget::LoadSavedRoute(rid.clone()), 10.6);
        rx += w + 6.0;
    }

    // Sheet 2: Zero-Login Sync Journal
    let s2_y = body_y + s1_h + 12.0;
    let s2_h = 104.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, s2_y * d, full_w * d, s2_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.sync.section_title"), PAD_X + 14.0, s2_y + 10.0, 320.0, 12.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (s2_y + 30.0) * d, (PAD_X + full_w - 12.0) * d, (s2_y + 30.0) * d, 1.0 * d, HAIRLINE_GOLD);
    let line = tr_fmt(
        lang,
        "ui.cc.sync.provider_line",
        &[
            ("provider", &snap.sync_account_badge),
            ("baseline", &snap.sync_baseline_count.to_string()),
            ("pending", &snap.sync_pending_ops.to_string()),
        ],
    );
    c.text_trunc(&line, PAD_X + 14.0, s2_y + 42.0, full_w - 28.0, 11.5, FontWeightRole::Regular, PARCHMENT_INK, TextAlign::Left);
    let clr_p_lbl = if ui.clear_pending_confirm_armed {
        tr(lang, "ui.cc.sync.clear_confirm")
    } else {
        tr(lang, "ui.cc.sync.clear_pending")
    };
    c.pill_button(
        LogicalRect::new(PAD_X + 14.0, s2_y + 66.0, 146.0, 24.0),
        &clr_p_lbl,
        false,
        Some(if ui.clear_pending_confirm_armed || snap.sync_mismatch { AMBER_STANDBY } else { HAIRLINE_GOLD }),
        HitTarget::ClearPendingSync,
        11.0,
    );

    // Sheet 3: Diagnostics v3
    let s3_y = s2_y + s2_h + 12.0;
    let s3_h = 192.0;
    draw_double_bevel_sheet(&mut c.pm, PAD_X * d, s3_y * d, full_w * d, s3_h * d, d);
    c.text_trunc(&tr(lang, "ui.cc.diag.section_title"), PAD_X + 14.0, s3_y + 10.0, 320.0, 12.0, FontWeightRole::Semibold, ANTIQUE_GOLD, TextAlign::Left);
    draw_line(&mut c.pm, (PAD_X + 12.0) * d, (s3_y + 30.0) * d, (PAD_X + full_w - 12.0) * d, (s3_y + 30.0) * d, 1.0 * d, HAIRLINE_GOLD);

    let note_rect = LogicalRect::new(PAD_X + 14.0, s3_y + 42.0, full_w - 28.0, 74.0);
    let note_focused = ui.focused_input == Some(InputField::DiagNote);
    fill_rounded_rect(&mut c.pm, note_rect.x * d, note_rect.y * d, note_rect.w * d, note_rect.h * d, 8.0 * d, OBS_SURFACE_INSET);
    stroke_rounded_rect(
        &mut c.pm,
        [note_rect.x * d, note_rect.y * d, note_rect.w * d, note_rect.h * d],
        8.0 * d,
        1.1 * d,
        if note_focused { BRIGHT_GOLD } else { HAIRLINE_GOLD },
    );
    let note_display = if ui.diag_note.is_empty() && ui.ime_composition.is_empty() {
        tr(lang, "ui.cc.diag.note_placeholder")
    } else {
        format!("{}{}", ui.diag_note, if note_focused { ui.ime_composition.as_str() } else { "" })
    };
    let mut note_style = TextStyle::new(11.5 * d, FontWeightRole::Regular, if ui.diag_note.is_empty() && ui.ime_composition.is_empty() { MUTED_INK } else { PARCHMENT_INK }).with_line_height(15.0 * d);
    if lang == "zh-hans"
        && let Some(fam) = c.tr.sc_sans_family()
    {
        note_style = note_style.with_family(fam);
    }
    let _ = c.tr.draw_text(
        &mut c.pm,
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
    if note_focused {
        c.ime_anchor = (note_rect.x + 10.0, note_rect.y + 28.0);
    }
    c.hit(note_rect, HitTarget::FocusDiagNote);

    let by = s3_y + 128.0;
    c.pill_button(LogicalRect::new(PAD_X + 14.0, by, 118.0, 26.0), &tr(lang, "ui.cc.diag.capture_btn"), false, None, HitTarget::DiagCapture, 11.0);
    c.pill_button(LogicalRect::new(PAD_X + 138.0, by, 118.0, 26.0), &tr(lang, "ui.cc.diag.save_zip_btn"), true, None, HitTarget::DiagSaveZip, 11.0);
    c.pill_button(LogicalRect::new(PAD_X + 262.0, by, 108.0, 26.0), &tr(lang, "ui.cc.diag.open_folder_btn"), false, None, HitTarget::DiagOpenFolder, 11.0);

    if let Some(ref folder) = snap.last_diag_folder {
        let saved = tr_fmt(lang, "ui.cc.diag.saved_status", &[("folder", folder)]);
        c.text_trunc(&saved, PAD_X + 14.0, s3_y + 164.0, full_w - 28.0, 11.0, FontWeightRole::Semibold, EMERALD_ACTIVE, TextAlign::Left);
    }
}

/// Renders a PNG snapshot of the Control Center (used by diagnostics `02_native_ui.png` and
/// the `5-lang x 2-DPI` visual inspection CLI).
pub fn render_control_center_png(
    snap: &ControlCenterSnapshot,
    ui: &ControlCenterUiState,
    dpi_scale: f32,
) -> HudResult<Vec<u8>> {
    let mut tr = HudFonts::new();
    let mut assets = ThemeAssets::new();
    let out = render_control_center(snap, ui, dpi_scale, &mut tr, &mut assets)?;
    out.pixmap
        .encode_png()
        .map_err(|e| crate::HudError::PngEncode(e.to_string()))
}

/// Converts tiny-skia premultiplied RGBA8 into Windows premultiplied BGRA8.
pub fn rgba_to_bgra_premul(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = rgba.to_vec();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    bgra
}
