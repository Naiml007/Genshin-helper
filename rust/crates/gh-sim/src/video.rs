//! Burns the app's Mini-HUD and Radar into a replayed session and writes the result as a video
//! (ffmpeg) or as one PNG per frame, so a clean recording can become a demo clip for guides and
//! release posts.
//!
//! Both overlays are the replay's own production ones, drawn off-screen on the session clock: the
//! clip shows what the app showed during the recorded play, flashes included, in the language the
//! replay runs in, laid out as a user's `config.json` places them. The Radar's filter pins come
//! from the web map and are not recorded, so the Radar shows the navigator's pins (the web map's
//! nearby pins) instead.

use crate::compositor::{OfflineRadarAssets, blend_premul_rgba_onto_bgra, save_bgra_png};
use gh_app::state::AppState;
use gh_core::config::AppConfig;
use gh_core::frame::{FrameBuf, PixelFormat, RectI32};
use gh_core::multimap::MultimapDb;
use gh_core::nav_controller::NavPin;
use gh_hud::nav_hud::{HudOffscreenFrame, NavHudOffscreen, NavMiniHud};
use gh_hud::radar_map::{RadarAssetSource, RadarMapController, RadarOffscreen, RadarPin};
use gh_net::pin_guide::{HoYoLABLabelCatalog, MarkerUiAsset, PinIconCache};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Pixelation block size, in source pixels: coarse enough to make overlay text unreadable.
pub const PIXELATE_BLOCK_PX: u32 = 16;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "mov"];

#[derive(Debug, Clone)]
pub struct VideoRenderOptions {
    /// A `.mp4`, `.mkv` or `.mov` file (encoded with ffmpeg), or a directory that receives one PNG
    /// per frame.
    pub out: PathBuf,
    /// HUD language (`vi` or `en`); `None` keeps the replay's language.
    pub lang: Option<String>,
    /// Output height in pixels, width following the aspect ratio; `None` keeps the source size.
    /// Video files only.
    pub height: Option<u32>,
    /// x264 quality factor, lower is better. Video files only.
    pub crf: u8,
    /// Regions to pixelate in every frame before the HUD is drawn (for example an overlay that
    /// shows a name), in source pixels.
    pub pixelate: Vec<RectI32>,
    /// Where the Mini-HUD and Radar go; `None` keeps the defaults (HUD under the minimap, no
    /// Radar).
    pub layout: Option<VideoLayout>,
    /// Output frame rate; `None` keeps the session's. Above it, each recorded frame is shown
    /// several times while the HUD and Radar move on between them, as the app draws them
    /// between tracking ticks.
    pub fps: Option<f64>,
    /// The app's pin icon cache (`%LOCALAPPDATA%\GenshinHelper\cache\lan_icons`), read only,
    /// for the Radar's pin icons and marker frames; `None` draws plain markers.
    pub icons: Option<PathBuf>,
}

/// Where a user placed the Mini-HUD and the Radar, read from their `config.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoLayout {
    pub nav_hud_position: String,
    pub nav_hud_custom_pos: Option<[f64; 2]>,
    pub nav_hud_scale: f64,
    /// `None` when the Radar is off.
    pub radar: Option<RadarLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadarLayout {
    /// `[x, y, w, h]` as fractions of the game window; `None` is the default corner.
    pub rect: Option<[f64; 4]>,
    pub zoom: f64,
    pub opacity: f64,
}

impl VideoLayout {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            nav_hud_position: cfg.nav_hud_position.clone(),
            nav_hud_custom_pos: cfg.nav_hud_custom_pos,
            nav_hud_scale: cfg.nav_hud_scale,
            radar: cfg.radar_enabled.then_some(RadarLayout {
                rect: cfg.radar_rect,
                zoom: cfg.radar_zoom,
                opacity: cfg.radar_opacity,
            }),
        }
    }

    /// Reads the layout from a GenshinHelper `config.json`, which it never writes.
    pub fn load(path: &Path) -> Result<Self, String> {
        AppConfig::load_from_file(path)
            .map(|cfg| Self::from_config(&cfg))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    }
}

/// Places the replay's Mini-HUD and Radar as `layout` says, as the app does when it starts, and
/// gives the replay a Radar without a window, drawn by [`VideoBurner::push`]. Neither changes
/// what the navigator decides.
pub fn apply_layout(
    state: &AppState,
    layout: &VideoLayout,
    radar_assets: Arc<dyn RadarAssetSource>,
) {
    {
        let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
        cfg.nav_hud_position = layout.nav_hud_position.clone();
        cfg.nav_hud_custom_pos = layout.nav_hud_custom_pos;
        cfg.nav_hud_scale = layout.nav_hud_scale;
        if let Some(r) = layout.radar {
            cfg.radar_enabled = true;
            cfg.radar_rect = r.rect;
            cfg.radar_zoom = r.zoom;
            cfg.radar_opacity = r.opacity;
        }
        state.config_gen.fetch_add(1, Ordering::Release);
    }
    state
        .nav_hud
        .set_position_mode(&layout.nav_hud_position, layout.nav_hud_custom_pos);
    state.nav_hud.set_user_scale(layout.nav_hud_scale);
    if let Some(r) = layout.radar {
        *state.radar_map.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            RadarMapController::new_headless(radar_assets, r.rect, r.zoom, r.opacity),
        );
        state.radar_active.store(true, Ordering::Release);
    }
}

/// The replay's offline Radar assets (map tiles and floor overlays from the recording) plus pin
/// icons and marker frames read from the app's icon cache. Never downloads anything.
pub struct VideoRadarAssets {
    pub base: OfflineRadarAssets,
    /// An offline [`PinIconCache`] over the app's icon folder; `None` draws plain markers.
    pub icons: Option<PinIconCache>,
}

impl VideoRadarAssets {
    /// Reads icons from `icon_dir` (the app's `cache\lan_icons`), when given.
    pub fn new(base: OfflineRadarAssets, icon_dir: Option<PathBuf>) -> Self {
        let icons = icon_dir.map(|dir| {
            PinIconCache::new_offline(
                dir,
                Arc::new(HoYoLABLabelCatalog::new_offline()),
                Duration::from_secs(1),
            )
        });
        Self { base, icons }
    }
}

impl RadarAssetSource for VideoRadarAssets {
    fn maps_db(&self) -> Arc<MultimapDb> {
        self.base.maps_db()
    }

    fn tile_generation(&self) -> u64 {
        self.base.tile_generation()
    }

    fn icon_generation(&self) -> u64 {
        0
    }

    fn get_color_tile_bytes(&self, map_id: i32, zoom: i32, tx: i32, ty: i32) -> Option<Vec<u8>> {
        self.base.get_color_tile_bytes(map_id, zoom, tx, ty)
    }

    fn prefetch_color_tiles_async(&self, map_id: i32, tiles: &[(i32, i32, i32)]) {
        self.base.prefetch_color_tiles_async(map_id, tiles);
    }

    fn get_ug_overlay_bytes(&self, map_id: i32, group_id: i32, floor_id: i32) -> Option<Vec<u8>> {
        self.base.get_ug_overlay_bytes(map_id, group_id, floor_id)
    }

    fn get_icon_bytes_or_request(&self, map_id: i32, label_id: i32) -> Option<Vec<u8>> {
        self.icons.as_ref()?.get_cached_bytes(map_id, label_id)
    }

    fn get_icon_url_bytes_or_request(&self, url: &str) -> Option<Vec<u8>> {
        self.icons.as_ref()?.get_cached_url_bytes(url)
    }

    fn get_marker_ui_asset_or_request(&self, key: &str) -> Option<Vec<u8>> {
        let asset = MarkerUiAsset::from_key(key)?;
        self.icons.as_ref()?.get_ui_asset_bytes(asset)
    }
}

fn radar_pin_from_nav(pin: &NavPin) -> RadarPin {
    RadarPin {
        id: pin.id.clone(),
        lat: pin.lat,
        lng: pin.lng,
        label_id: pin.label_id.unwrap_or(0) as i32,
        icon_url: pin.icon_url.clone().filter(|u| !u.trim().is_empty()),
        floor_id: pin.floor_id.clone(),
        marked: false,
        is_underground: pin.is_underground,
        icon_sign: 0,
        z_level: 0,
        category: pin.category.clone(),
    }
}

/// Gives the Radar the navigator's pins on the player's map. In the app the Radar's pins come
/// from the web map's filter, which a recording does not hold; the navigator's pins are the web
/// map's nearby pins, the closest stand-in. Call before each tick, as pins change while playing.
pub fn sync_radar_pins_from_nav(state: &AppState) {
    let player_map = state
        .game_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_pos
        .as_ref()
        .and_then(|v| v.get("map_id"))
        .and_then(serde_json::Value::as_i64)
        .map(|m| m as i32);
    let radar_pins = {
        let nav = state
            .nav_controller
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pins = nav.pins();
        player_map
            .or_else(|| pins.first().map(|p| p.map_id))
            .map(|map_id| {
                let on_map = pins
                    .iter()
                    .filter(|p| p.map_id == map_id)
                    .map(|p| radar_pin_from_nav(p))
                    .collect::<Vec<_>>();
                (map_id, Arc::new(on_map))
            })
    };
    *state.radar_pins.lock().unwrap_or_else(|e| e.into_inner()) = radar_pins;
    state.radar_pins_gen.fetch_add(1, Ordering::Release);
}

impl VideoRenderOptions {
    /// Whether `out` names a video file rather than a PNG directory.
    pub fn writes_video_file(&self) -> bool {
        self.out
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoRenderReport {
    pub out: String,
    /// Output frame rate.
    pub fps: f64,
    /// The session's frame rate.
    #[serde(default)]
    pub source_fps: f64,
    /// Recorded frames taken in; each gives `fps / source_fps` output frames.
    #[serde(default)]
    pub source_frames: usize,
    pub frames_written: usize,
    pub frames_with_hud: usize,
    #[serde(default)]
    pub frames_with_radar: usize,
    pub frames_with_flash: usize,
    /// Each flash line as it appeared, in order (the same line twice when it was shown twice).
    pub flashes: Vec<String>,
}

/// Parses `x,y,w,h` (source pixels) for `--video-pixelate`.
pub fn parse_rect(s: &str) -> Result<RectI32, String> {
    let parts: Vec<i32> = s
        .split(',')
        .map(|p| p.trim().parse::<i32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("expected x,y,w,h in pixels, got {s:?}"))?;
    match parts.as_slice() {
        [x, y, w, h] if *w > 0 && *h > 0 => Ok(RectI32 {
            x: *x,
            y: *y,
            width: *w,
            height: *h,
        }),
        _ => Err(format!("expected x,y,w,h with w and h above 0, got {s:?}")),
    }
}

/// Replaces `rect` (clipped to the frame) with flat blocks of `block` pixels, each the average
/// of the pixels it covers.
pub fn pixelate_rect(frame: &mut FrameBuf, rect: RectI32, block: u32) {
    let bpp = match frame.format {
        PixelFormat::Bgra8 => 4usize,
        PixelFormat::Bgr8 => 3usize,
        _ => return,
    };
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (rect.x.saturating_add(rect.width)).clamp(0, frame.width as i32) as usize;
    let y1 = (rect.y.saturating_add(rect.height)).clamp(0, frame.height as i32) as usize;
    let block = block.max(1) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for by in (y0..y1).step_by(block) {
        let bye = (by + block).min(y1);
        for bx in (x0..x1).step_by(block) {
            let bxe = (bx + block).min(x1);
            let mut sum = [0u64; 4];
            for y in by..bye {
                let row = y * frame.stride;
                for x in bx..bxe {
                    let o = row + x * bpp;
                    for (c, s) in sum.iter_mut().enumerate().take(bpp) {
                        *s += u64::from(frame.data[o + c]);
                    }
                }
            }
            let n = ((bye - by) * (bxe - bx)) as u64;
            let avg = sum.map(|s| (s / n) as u8);
            for y in by..bye {
                let row = y * frame.stride;
                for x in bx..bxe {
                    let o = row + x * bpp;
                    frame.data[o..o + bpp].copy_from_slice(&avg[..bpp]);
                }
            }
        }
    }
}

/// Draws one off-screen HUD frame onto `frame` at its own position and opacity.
pub fn burn_hud(frame: &mut FrameBuf, hud: &HudOffscreenFrame) {
    blend_premul_rgba_onto_bgra(
        frame,
        hud.width,
        hud.height,
        &hud.rgba,
        hud.x,
        hud.y,
        f32::from(hud.alpha) / 255.0,
    );
}

/// The ffmpeg arguments that encode raw frames from stdin into `opts.out`.
pub fn ffmpeg_args(
    opts: &VideoRenderOptions,
    width: u32,
    height: u32,
    format: PixelFormat,
    fps: f64,
) -> Result<Vec<String>, String> {
    let pix_fmt = match format {
        PixelFormat::Bgra8 => "bgra",
        PixelFormat::Bgr8 => "bgr24",
        other => return Err(format!("cannot encode {other:?} frames")),
    };
    let mut args: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt,
        "-s",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.push(format!("{width}x{height}"));
    args.extend([
        "-r".to_owned(),
        format!("{fps}"),
        "-i".to_owned(),
        "pipe:0".to_owned(),
    ]);
    // Convert RGB to YUV with the BT.709 matrix and say so in the file: players read untagged HD
    // video as BT.709, and ffmpeg's untagged default (BT.601) then shifts colours (purples turn
    // greenish and paler).
    let size = opts
        .height
        .filter(|h| *h != height)
        .map(|h| format!("-2:{h}:"))
        .unwrap_or_default();
    args.extend([
        "-vf".to_owned(),
        format!(
            "scale={size}flags=lanczos+accurate_rnd+full_chroma_int:out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
        ),
    ]);
    args.extend(
        [
            "-c:v",
            "libx264",
            "-preset",
            "slow",
            "-crf",
            &opts.crf.to_string(),
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-movflags",
            "+faststart",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    args.push(opts.out.to_string_lossy().into_owned());
    Ok(args)
}

enum Sink {
    Png {
        dir: PathBuf,
    },
    Ffmpeg {
        child: Child,
        stdin: Option<ChildStdin>,
        size: (u32, u32),
    },
}

/// Burns the HUD and Radar into each replayed frame and writes the frames out.
pub struct VideoBurner {
    opts: VideoRenderOptions,
    ffmpeg: Option<PathBuf>,
    /// The session's frame rate.
    source_fps: f64,
    /// The output's frame rate.
    fps: f64,
    source_frames: u64,
    hud: NavHudOffscreen,
    radar: Option<RadarOffscreen>,
    sink: Option<Sink>,
    last_flash_id: Option<u64>,
    report: VideoRenderReport,
}

impl VideoBurner {
    /// `fps` is the session's frame rate; the output keeps it unless `opts.fps` asks for another.
    pub fn new(
        opts: &VideoRenderOptions,
        hud: &NavMiniHud,
        ffmpeg: Option<&Path>,
        fps: f64,
    ) -> Result<Self, String> {
        let valid = |f: f64| f.is_finite() && f > 0.0;
        let source_fps = if valid(fps) { fps } else { 20.0 };
        let out_fps = opts.fps.filter(|f| valid(*f)).unwrap_or(source_fps);
        if opts.writes_video_file() {
            if ffmpeg.is_none() {
                return Err("writing a video file requires --ffmpeg <PATH>".to_owned());
            }
            if let Some(parent) = opts.out.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        } else {
            std::fs::create_dir_all(&opts.out)
                .map_err(|e| format!("cannot create {}: {e}", opts.out.display()))?;
        }
        Ok(Self {
            opts: opts.clone(),
            ffmpeg: ffmpeg.map(Path::to_path_buf),
            source_fps,
            fps: out_fps,
            source_frames: 0,
            hud: hud.offscreen(),
            radar: None,
            sink: None,
            last_flash_id: None,
            report: VideoRenderReport {
                out: opts.out.display().to_string(),
                ..Default::default()
            },
        })
    }

    /// Pixelates the configured regions, draws the Radar (when there is one) and the HUD as they
    /// are at `now_s` (session seconds), and writes the frame. `screen` is the recorded game window
    /// size.
    pub fn push(
        &mut self,
        hud: &NavMiniHud,
        radar: Option<&RadarMapController>,
        frame: &mut FrameBuf,
        now_s: f64,
        screen: (i32, i32),
    ) -> Result<(), String> {
        for rect in &self.opts.pixelate {
            pixelate_rect(frame, *rect, PIXELATE_BLOCK_PX);
        }
        // The output frames that fall within this recorded frame's time: one at the session's
        // rate, several above it, each showing the overlays at its own time.
        let ratio = self.fps / self.source_fps;
        let first = (self.source_frames as f64 * ratio).round() as u64;
        self.source_frames += 1;
        self.report.source_frames += 1;
        let end = (self.source_frames as f64 * ratio).round() as u64;
        let repeats = end.saturating_sub(first);
        let base = (repeats > 1).then(|| frame.clone());
        for j in 0..repeats {
            let t = now_s + j as f64 / self.fps;
            if j + 1 == repeats {
                self.draw_and_write(hud, radar, frame, t, screen)?;
            } else {
                let mut out = base.clone().expect("kept for repeats");
                self.draw_and_write(hud, radar, &mut out, t, screen)?;
            }
        }
        Ok(())
    }

    fn draw_and_write(
        &mut self,
        hud: &NavMiniHud,
        radar: Option<&RadarMapController>,
        frame: &mut FrameBuf,
        now_s: f64,
        screen: (i32, i32),
    ) -> Result<(), String> {
        if let Some(radar) = radar {
            let off = self.radar.get_or_insert_with(|| radar.offscreen());
            if let Some(r) = radar.render_offscreen(off, now_s) {
                burn_hud(frame, &r);
                self.report.frames_with_radar += 1;
            }
        }
        let drawn = hud.render_offscreen(&mut self.hud, now_s, screen);
        if let Some(h) = &drawn {
            burn_hud(frame, h);
            self.report.frames_with_hud += 1;
        }
        let (flash, flash_id) = drawn.map_or((None, None), |h| (h.flash, h.flash_id));
        if let Some(text) = flash {
            self.report.frames_with_flash += 1;
            if flash_id != self.last_flash_id {
                self.report.flashes.push(text);
            }
        }
        self.last_flash_id = flash_id;
        self.write(frame)?;
        self.report.frames_written += 1;
        Ok(())
    }

    fn write(&mut self, frame: &FrameBuf) -> Result<(), String> {
        if self.sink.is_none() {
            self.sink = Some(self.open_sink(frame)?);
        }
        match self.sink.as_mut().expect("sink opened above") {
            Sink::Png { dir } => save_bgra_png(
                frame,
                &dir.join(format!("frame_{:06}.png", self.report.frames_written + 1)),
            ),
            Sink::Ffmpeg { stdin, size, .. } => {
                if *size != (frame.width, frame.height) {
                    return Err(format!(
                        "frame size changed from {}x{} to {}x{}",
                        size.0, size.1, frame.width, frame.height
                    ));
                }
                let pipe = stdin.as_mut().ok_or("ffmpeg stdin already closed")?;
                let row_bytes = frame.width as usize
                    * match frame.format {
                        PixelFormat::Bgra8 => 4,
                        _ => 3,
                    };
                for y in 0..frame.height as usize {
                    let start = y * frame.stride;
                    pipe.write_all(&frame.data[start..start + row_bytes])
                        .map_err(|e| format!("ffmpeg stopped taking frames: {e}"))?;
                }
                Ok(())
            }
        }
    }

    fn open_sink(&self, first: &FrameBuf) -> Result<Sink, String> {
        if !self.opts.writes_video_file() {
            return Ok(Sink::Png {
                dir: self.opts.out.clone(),
            });
        }
        let ffmpeg = self.ffmpeg.as_ref().ok_or("ffmpeg path missing")?;
        let args = ffmpeg_args(
            &self.opts,
            first.width,
            first.height,
            first.format,
            self.fps,
        )?;
        let mut child = Command::new(ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg {}: {e}", ffmpeg.display()))?;
        let stdin = child.stdin.take();
        Ok(Sink::Ffmpeg {
            child,
            stdin,
            size: (first.width, first.height),
        })
    }

    /// What has been written so far.
    pub fn report(&self) -> &VideoRenderReport {
        &self.report
    }

    /// Closes the output and returns what was written.
    pub fn finish(mut self) -> Result<VideoRenderReport, String> {
        self.report.fps = self.fps;
        self.report.source_fps = self.source_fps;
        if let Some(Sink::Ffmpeg { child, stdin, .. }) = self.sink.take() {
            drop(stdin);
            let out = child
                .wait_with_output()
                .map_err(|e| format!("ffmpeg did not finish: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "ffmpeg failed ({}): {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        Ok(self.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_with(w: u32, h: u32, format: PixelFormat, f: impl Fn(u32, u32) -> u8) -> FrameBuf {
        let mut frame = FrameBuf::new_zeroed(w, h, format);
        let bpp = if format == PixelFormat::Bgra8 { 4 } else { 3 };
        for y in 0..h {
            for x in 0..w {
                let o = y as usize * frame.stride + x as usize * bpp;
                for c in 0..bpp {
                    frame.data[o + c] = f(x, y).wrapping_add(c as u8);
                }
            }
        }
        frame
    }

    #[test]
    fn pixelate_flattens_each_block_inside_the_rect_and_leaves_the_rest() {
        let src = frame_with(40, 30, PixelFormat::Bgr8, |x, y| (x * 5 + y * 3) as u8);
        let mut frame = src.clone();
        let rect = RectI32 {
            x: 4,
            y: 2,
            width: 20,
            height: 18,
        };
        pixelate_rect(&mut frame, rect, 8);
        let px = |f: &FrameBuf, x: usize, y: usize| {
            let o = y * f.stride + x * 3;
            [f.data[o], f.data[o + 1], f.data[o + 2]]
        };
        for y in 0..30usize {
            for x in 0..40usize {
                let inside = (4..24).contains(&x) && (2..20).contains(&y);
                if !inside {
                    assert_eq!(
                        px(&frame, x, y),
                        px(&src, x, y),
                        "outside ({x},{y}) changed"
                    );
                }
            }
        }
        // Each block is one flat color equal to the average of its source pixels.
        for (bx, by, bw, bh) in [(4, 2, 8, 8), (20, 18, 4, 2)] {
            let mut sum = [0u64; 3];
            for y in by..by + bh {
                for x in bx..bx + bw {
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u64::from(px(&src, x, y)[c]);
                    }
                }
            }
            let avg = sum.map(|s| (s / (bw * bh) as u64) as u8);
            for y in by..by + bh {
                for x in bx..bx + bw {
                    assert_eq!(
                        px(&frame, x, y),
                        avg,
                        "block at ({bx},{by}) not flat at ({x},{y})"
                    );
                }
            }
        }
        // A rect partly outside the frame is clipped, not a panic.
        pixelate_rect(
            &mut frame,
            RectI32 {
                x: -10,
                y: 25,
                width: 100,
                height: 100,
            },
            8,
        );
    }

    #[test]
    fn ffmpeg_args_keep_the_rate_convert_with_bt709_and_scale_only_when_asked() {
        let mut opts = VideoRenderOptions {
            out: PathBuf::from("demo.mp4"),
            lang: None,
            height: None,
            crf: 18,
            pixelate: Vec::new(),
            layout: None,
            fps: None,
            icons: None,
        };
        assert!(opts.writes_video_file());
        let args = ffmpeg_args(&opts, 2560, 1440, PixelFormat::Bgr8, 60.0).unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("-pix_fmt bgr24 -s 2560x1440 -r 60 -i pipe:0"));
        assert!(joined.contains("-crf 18"));
        // RGB is converted with the matrix the file is tagged with, which players assume for HD.
        assert!(joined.contains(
            "-vf scale=flags=lanczos+accurate_rnd+full_chroma_int:out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
        ));
        assert!(
            joined.contains(
                "-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"
            )
        );
        assert!(joined.ends_with("demo.mp4"));

        opts.height = Some(1080);
        let joined = ffmpeg_args(&opts, 2560, 1440, PixelFormat::Bgra8, 20.0)
            .unwrap()
            .join(" ");
        assert!(joined.contains("-pix_fmt bgra"));
        assert!(joined.contains(
            "-vf scale=-2:1080:flags=lanczos+accurate_rnd+full_chroma_int:out_color_matrix=bt709"
        ));

        opts.out = PathBuf::from("frames_out");
        assert!(!opts.writes_video_file());
    }

    #[test]
    fn parse_rect_accepts_x_y_w_h_only() {
        assert_eq!(
            parse_rect("30, 500,220,80").unwrap(),
            RectI32 {
                x: 30,
                y: 500,
                width: 220,
                height: 80
            }
        );
        assert!(parse_rect("30,500,220").is_err());
        assert!(parse_rect("30,500,0,80").is_err());
        assert!(parse_rect("a,b,c,d").is_err());
    }

    #[test]
    fn a_higher_output_rate_repeats_recorded_frames_while_the_overlays_move_on() {
        use gh_core::nav_controller::{NavGuidance, NavState};
        use gh_hud::nav_hud::NavHudConfig;

        let sandbox = crate::replay::TempSandboxDir::new("gh_sim_video_fps").unwrap();
        let hud = NavMiniHud::new(NavHudConfig {
            screen_offset: gh_hud::layered::OFFSCREEN_TEST_OFFSET,
            ..Default::default()
        });
        let game = RectI32 {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        let feed = |delta_deg: f64| {
            hud.update(
                NavGuidance {
                    state: NavState::Tracking,
                    target: Some(NavPin {
                        id: "101".into(),
                        name: "Chest".into(),
                        ..Default::default()
                    }),
                    distance_m: 40.0,
                    target_distance_m: Some(40.0),
                    delta_deg: Some(delta_deg),
                    is_locked_on: true,
                    ..Default::default()
                },
                Some(game),
                Some((0, 0, 1280, 720)),
                None,
                Some("top_center"),
                Some("vi"),
                Some("Alt+F"),
                0.0,
                None,
                Some("Alt+G"),
            );
        };
        let out = sandbox.0.join("frames");
        let opts = VideoRenderOptions {
            out: out.clone(),
            lang: None,
            height: None,
            crf: 18,
            pixelate: Vec::new(),
            layout: None,
            fps: Some(60.0),
            icons: None,
        };
        let mut burner = VideoBurner::new(&opts, &hud, None, 20.0).unwrap();
        let src = frame_with(1280, 720, PixelFormat::Bgr8, |_, _| 60);
        feed(0.0);
        burner
            .push(&hud, None, &mut src.clone(), 0.0, (1280, 720))
            .unwrap();
        // The target swings 90°; the needle turns toward it over the next frames.
        feed(90.0);
        burner
            .push(&hud, None, &mut src.clone(), 0.05, (1280, 720))
            .unwrap();
        let report = burner.finish().unwrap();
        assert_eq!(
            (report.source_frames, report.frames_written),
            (2, 6),
            "two recorded 20 fps frames make six 60 fps frames"
        );
        assert_eq!((report.source_fps, report.fps), (20.0, 60.0));
        assert_eq!(report.frames_with_hud, 6);
        // Frames 4-6 repeat the second recorded frame at 0.05, 0.067 and 0.083 s: they are not
        // copies, as the needle keeps turning between them.
        let frame = |n: u32| {
            image::open(out.join(format!("frame_{n:06}.png")))
                .unwrap()
                .to_rgb8()
        };
        assert_ne!(frame(4), frame(5));
        assert_ne!(frame(5), frame(6));
    }

    #[test]
    fn layout_is_read_from_a_users_config_which_stays_untouched() {
        let sandbox = crate::replay::TempSandboxDir::new("gh_sim_video_layout").unwrap();
        let path = sandbox.0.join("config.json");
        let raw = r#"{
            "nav_hud_position": "custom",
            "nav_hud_custom_pos": [0.4195, 0.0208],
            "nav_hud_scale": 1.3,
            "radar_enabled": true,
            "radar_rect": [0.0059, 0.5556, 0.216, 0.3861],
            "radar_zoom": 0.24,
            "radar_opacity": 0.94
        }"#;
        std::fs::write(&path, raw).unwrap();
        let layout = VideoLayout::load(&path).unwrap();
        assert_eq!(
            layout,
            VideoLayout {
                nav_hud_position: "custom".to_owned(),
                nav_hud_custom_pos: Some([0.4195, 0.0208]),
                nav_hud_scale: 1.3,
                radar: Some(RadarLayout {
                    rect: Some([0.0059, 0.5556, 0.216, 0.3861]),
                    zoom: 0.24,
                    opacity: 0.94,
                }),
            }
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            raw,
            "the config must not be rewritten"
        );

        let off = AppConfig {
            radar_enabled: false,
            ..Default::default()
        };
        assert_eq!(
            VideoLayout::from_config(&off).radar,
            None,
            "a Radar that is off is not drawn"
        );
        assert!(VideoLayout::load(&sandbox.0.join("missing.json")).is_err());
    }
}
