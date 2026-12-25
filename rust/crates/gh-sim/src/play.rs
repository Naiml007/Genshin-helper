//! `gh-sim play-host`: runs the whole desktop app (`gh_app::app_main`) on a virtual desktop whose
//! game window shows a recorded session in real time.
//!
//! Everything between the edges is the shipped code: start-up, tracking loop, HUD windows, sound
//! queue, hotkey handler, HTTP server. Only the edges are replaced: the picture comes from the
//! recording, keys come from commands, and overlay windows sit off-screen where nobody sees them.
//!
//! The driver (`tests/player/`) sends one JSON command per line on stdin. Answers and events come
//! back on stdout as lines starting with `@@`; every other line is the app's own log.

use crate::capturer::ReplayCapturer;
use crate::compositor::{blend_premul_rgba_onto_bgra, save_bgra_png};
use crate::replay::{MetaRecord, load_meta_jsonl, session_fps};
use gh_app::app_main::{CliArgs, RunOverrides, run};
use gh_app::capture_backend::FrameCapturer;
use gh_app::state::AppState;
use gh_core::frame::{FrameBuf, FrameView, PixelFormat};
use gh_core::traits::OcrProvider;
use gh_hud::layered::OFFSCREEN_TEST_OFFSET;
use gh_win32::game_settings::GenshinDisplayPrefs;
use gh_win32::hotkey::send_virtual_key;
use gh_win32::hotkey_conflicts::hotkey_to_vk_sequence;
use gh_win32::tray::TrayCallbacks;
use gh_win32::virtual_desktop::{self, DesktopEvent, Surface, VirtualDesktop, VirtualFocus};
use gh_win32::win_ocr::WindowsOcrService;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST,
};

const VK_LBUTTON: i32 = 0x01;

pub struct PlayHostOptions {
    pub session: PathBuf,
    pub ffmpeg: PathBuf,
    pub port: u16,
    pub lan_port: u16,
    pub standby: bool,
}

/// Frames of one recording, shown at the pace they were recorded.
struct Recording {
    video: PathBuf,
    ffmpeg: PathBuf,
    fps: f64,
    records: Vec<MetaRecord>,
}

struct Player {
    recording: Recording,
    capturer: Arc<ReplayCapturer>,
    desk: &'static VirtualDesktop,
    /// Bumped by every new `play`/`hold`, so an older playback stops at its next frame.
    generation: AtomicU64,
    /// 1-based number of the frame on screen.
    shown: AtomicUsize,
    current: Mutex<Option<FrameBuf>>,
}

struct Host {
    started: Instant,
    player: Arc<Player>,
    state: Arc<AppState>,
    tray: TrayCallbacks,
    ocr: Mutex<Option<(String, WindowsOcrService)>>,
    /// Overlay being dragged by its caption: window and where on it the pointer holds it.
    caption_drag: Mutex<Option<(HWND, i32, i32)>>,
}

// SAFETY: The window handle in `caption_drag` is only an identifier; every call made with it is
// allowed from any thread of the process.
unsafe impl Send for Host {}

fn emit(mut msg: Value, started: Instant) {
    msg["t"] = json!(started.elapsed().as_millis() as u64);
    let line = format!("@@{msg}\n");
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

impl Recording {
    fn open(session: &Path, ffmpeg: &Path) -> Result<Self, String> {
        let records = load_meta_jsonl(&session.join("meta.jsonl"))?;
        if records.is_empty() {
            return Err(format!("{} has no frames", session.display()));
        }
        Ok(Self {
            video: session.join("video.mkv"),
            ffmpeg: ffmpeg.to_path_buf(),
            fps: session_fps(session, &records),
            records,
        })
    }

    fn size(&self) -> (i32, i32) {
        (self.records[0].frame_w, self.records[0].frame_h)
    }

    fn decode(&self, from: usize, count: usize) -> Result<Child, String> {
        // Half a frame early, so rounding can never skip the frame asked for.
        let start_s = ((from as f64 - 1.5) / self.fps).max(0.0);
        Command::new(&self.ffmpeg)
            // Not the app's temp home: a child left for a moment would keep that folder locked.
            .current_dir(self.ffmpeg.parent().unwrap_or(Path::new(".")))
            .args(["-v", "error", "-threads", "4", "-ss", &format!("{start_s:.4}"), "-i"])
            .arg(&self.video)
            .args(["-frames:v", &count.to_string()])
            .args(["-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg: {e}"))
    }
}

impl Player {
    fn show(&self, idx: usize, frame: FrameBuf) {
        let (w, h) = (frame.width as i32, frame.height as i32);
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(frame.clone());
        self.capturer.set_frame(Some(frame), 0, 0, w, h, false);
        self.desk.set_cursor(
            self.recording.records[idx - 1]
                .cursor_client
                .map(|(x, y)| (x as i32, y as i32)),
        );
        self.shown.store(idx, Ordering::Release);
    }

    /// Plays frames `from..=to` at recorded speed times `speed`, then keeps the last one on screen.
    /// Returns once the first frame is showing.
    fn play(self: &Arc<Self>, from: usize, to: usize, speed: f64, started: Instant) -> Result<(), String> {
        let last = self.recording.records.len();
        if from == 0 || from > to || to > last {
            return Err(format!("frames {from}..{to} are outside 1..{last}"));
        }
        let turn = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut child = self.recording.decode(from, to - from + 1)?;
        let mut pipe = child.stdout.take().ok_or("ffmpeg has no output")?;
        let (w, h) = self.recording.size();
        let (first_tx, first_rx) = mpsc::channel();
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("play-feed".to_owned())
            .spawn(move || {
                // Decode ahead of the clock on a second thread, so a slow frame never delays play.
                let (tx, rx) = mpsc::sync_channel::<FrameBuf>(6);
                let reader = std::thread::spawn(move || {
                    loop {
                        let mut buf = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8);
                        if pipe.read_exact(&mut buf.data).is_err() || tx.send(buf).is_err() {
                            break;
                        }
                    }
                });
                let mut clock = None;
                let mut done = from - 1;
                for idx in from..=to {
                    let Ok(frame) = rx.recv() else { break };
                    let ts = me.recording.records[idx - 1].ts;
                    let (t0, ts0) = *clock.get_or_insert((Instant::now(), ts));
                    let due = t0 + Duration::from_secs_f64(((ts - ts0) / speed).max(0.0));
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    if me.generation.load(Ordering::Acquire) != turn {
                        break;
                    }
                    me.show(idx, frame);
                    done = idx;
                    let _ = first_tx.send(());
                }
                drop(rx);
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                if me.generation.load(Ordering::Acquire) == turn {
                    emit(json!({"ev": "play_done", "frame": done, "complete": done == to}), started);
                }
            })
            .map_err(|e| e.to_string())?;
        first_rx
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| "the recording showed no frame within 20 s".to_owned())
    }
}

impl Host {
    fn surfaces(&self) -> Vec<(isize, Surface)> {
        self.player.desk.surfaces()
    }

    fn surface_named(&self, name: &str) -> Result<(isize, Surface), String> {
        self.surfaces()
            .into_iter()
            .filter(|(_, s)| short_name(&s.name) == name)
            .max_by_key(|(_, s)| (s.visible, s.presents))
            .ok_or_else(|| format!("no overlay named {name} has been shown yet"))
    }

    fn state_json(&self) -> Value {
        let st = &self.state;
        let (toast_seq, toast_title) = st.hud_toast.last_request();
        let surfaces: Vec<Value> = self
            .surfaces()
            .iter()
            .map(|(_, s)| {
                json!({
                    "name": short_name(&s.name), "visible": s.visible, "alpha": s.alpha,
                    "x": s.x, "y": s.y, "w": s.width, "h": s.height, "presents": s.presents,
                })
            })
            .collect();
        json!({
            "frame": self.player.shown.load(Ordering::Acquire),
            "engine_active": st.engine_active.load(Ordering::Acquire),
            "nav": st.snapshot_nav_state(),
            "ui": st.snapshot_ui_state(),
            "guidance": st.build_nav_diag_snapshot_json(),
            "last_pos": st.game_state.lock().unwrap_or_else(|e| e.into_inner()).last_pos.clone(),
            "toast": {"seq": toast_seq, "title": toast_title, "subtitle": st.hud_toast.last_subtitle()},
            "surfaces": surfaces,
            "hotkeys": gh_net::sync_server::HOTKEY_ACTIONS.iter().map(|a| {
                (a.to_string(), json!(st.hotkey_mgr.get_hotkey_str(a)))
            }).collect::<serde_json::Map<_, _>>(),
        })
    }

    /// What the player sees: the game frame with every visible overlay on top, or one overlay alone.
    fn picture(&self, surface: Option<&str>) -> Result<FrameBuf, String> {
        let on_top = |dst: &mut FrameBuf, s: &Surface, x: i32, y: i32| {
            let mut rgba = s.bgra.as_ref().clone();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let opacity = f32::from(s.alpha) / 255.0;
            blend_premul_rgba_onto_bgra(dst, s.width as u32, s.height as u32, &rgba, x, y, opacity);
        };
        if let Some(name) = surface {
            let (_, s) = self.surface_named(name)?;
            if !s.visible {
                return Err(format!("overlay {name} is hidden"));
            }
            let mut out = FrameBuf::new_zeroed(s.width as u32, s.height as u32, PixelFormat::Bgr8);
            on_top(&mut out, &s, 0, 0);
            return Ok(out);
        }
        let mut out = self
            .player
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("the game shows nothing yet")?;
        for (_, s) in self.surfaces().iter().filter(|(_, s)| s.visible) {
            on_top(&mut out, s, s.x, s.y);
        }
        Ok(out)
    }

    /// Reads the text on an overlay with Windows OCR, as a player would.
    fn read_text(&self, surface: &str, lang: &str) -> Result<String, String> {
        let pic = enlarge(&self.picture(Some(surface))?, 3);
        let mut slot = self.ocr.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_none_or(|(l, _)| l != lang) {
            let svc = WindowsOcrService::try_with_language(lang).map_err(|e| e.to_string())?;
            *slot = Some((lang.to_owned(), svc));
        }
        let view: FrameView<'_> = pic.as_view();
        slot.as_ref()
            .expect("OCR service was just set")
            .1
            .recognize_text(view)
            .map_err(|e| e.to_string())
    }

    fn press(&self, combo: &str, hold_ms: u64) -> Result<Value, String> {
        let seq = hotkey_to_vk_sequence(combo).ok_or_else(|| format!("unknown key combo {combo}"))?;
        let (&trigger, modifiers) = seq.split_last().expect("a combo has a trigger key");
        for &m in modifiers {
            send_virtual_key(m, true);
        }
        let down = send_virtual_key(trigger, true);
        std::thread::sleep(Duration::from_millis(hold_ms));
        let up = send_virtual_key(trigger, false);
        for &m in modifiers.iter().rev() {
            send_virtual_key(m, false);
        }
        Ok(json!({"hooked": down.is_some(), "swallowed": down == Some(true), "up_swallowed": up == Some(true)}))
    }

    /// Moves the pointer to a game-screen position and optionally presses, releases or scrolls there.
    fn mouse(&self, x: i32, y: i32, action: &str, delta: i32) -> Result<Value, String> {
        let desk = self.player.desk;
        desk.set_cursor(Some((x, y)));
        let target = self
            .surfaces()
            .into_iter()
            .find(|(_, s)| s.visible && x >= s.x && y >= s.y && x < s.x + s.width && y < s.y + s.height);
        match action {
            "down" => desk.set_key(VK_LBUTTON, true),
            "up" => desk.set_key(VK_LBUTTON, false),
            _ => {}
        }
        if let Some(done) = self.drag_by_caption(x, y, action, target.as_ref())? {
            return Ok(done);
        }
        let Some((hwnd, s)) = target.or_else(|| self.surface_named("nav_hud").ok()) else {
            return Ok(json!({"on": null}));
        };
        let (msg, wparam) = match action {
            "move" => (WM_MOUSEMOVE, 0),
            "down" => (WM_LBUTTONDOWN, 1),
            "up" => (WM_LBUTTONUP, 0),
            "wheel" => (WM_MOUSEWHEEL, ((delta as u32) << 16) as usize),
            other => return Err(format!("unknown mouse action {other}")),
        };
        let packed = (((y - s.y) as u32 & 0xFFFF) << 16) | ((x - s.x) as u32 & 0xFFFF);
        // SAFETY: Posts to one of our own overlay windows; a closed window only makes it fail.
        unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(wparam), LPARAM(packed as isize)) }
            .map_err(|e| e.to_string())?;
        Ok(json!({"on": short_name(&s.name)}))
    }

    /// Windows itself moves a window grabbed by its caption (the Mini-HUD in layout mode). No real
    /// mouse is involved here, so this does the part of Windows.
    fn drag_by_caption(
        &self,
        x: i32,
        y: i32,
        action: &str,
        target: Option<&(isize, Surface)>,
    ) -> Result<Option<Value>, String> {
        let (ox, oy) = OFFSCREEN_TEST_OFFSET;
        let mut drag = self.caption_drag.lock().unwrap_or_else(|e| e.into_inner());
        if action == "down"
            && let Some((raw, s)) = target
        {
            let hwnd = HWND(*raw as *mut _);
            let at = (((y + oy) as u32 & 0xFFFF) << 16) | ((x + ox) as u32 & 0xFFFF);
            // SAFETY: Synchronous query to one of our own overlay windows.
            let hit = unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(LPARAM(at as i32 as isize))) };
            if hit.0 as u32 != HTCAPTION {
                return Ok(None);
            }
            *drag = Some((hwnd, x - s.x, y - s.y));
            // SAFETY: Same window as above.
            unsafe { SendMessageW(hwnd, WM_ENTERSIZEMOVE, None, None) };
            return Ok(Some(json!({"on": short_name(&s.name), "dragging": true})));
        }
        let Some((hwnd, gx, gy)) = *drag else { return Ok(None) };
        // SAFETY: Moves our own overlay window; a closed window only makes the call fail.
        unsafe {
            SetWindowPos(hwnd, None, x - gx + ox, y - gy + oy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
        }
        .map_err(|e| e.to_string())?;
        if action == "up" {
            *drag = None;
            // SAFETY: Same window as above.
            unsafe { SendMessageW(hwnd, WM_EXITSIZEMOVE, None, None) };
        }
        Ok(Some(json!({"dragging": action != "up"})))
    }

    fn tray(&self, action: &str) -> Result<Value, String> {
        let t = &self.tray;
        let cb = match action {
            "toggle_engine" => &t.on_toggle_engine,
            "open_map" => &t.on_open_map,
            "toggle_mini_hud" => &t.on_toggle_mini_hud,
            "toggle_radar" => &t.on_toggle_radar,
            "open_diagnostics" => &t.on_open_diagnostics,
            "open_config_dir" => &t.on_open_config_dir,
            "launch_borderless" => &t.on_launch_borderless,
            "open_support" => &t.on_open_support,
            "check_update" => &t.on_check_update,
            "stop_session_rec" => &t.on_stop_session_rec,
            "quit" => &t.on_quit,
            lang => {
                let lang: &'static str = match lang {
                    "lang:vi" => "vi",
                    "lang:en" => "en",
                    _ => return Err(format!("unknown tray action {action}")),
                };
                t.on_set_language.as_ref().ok_or("tray action not wired")?(lang);
                return Ok(json!({}));
            }
        };
        cb.as_ref().ok_or("tray action not wired")?();
        Ok(json!({}))
    }

    fn handle(&self, cmd: &Value) -> Result<Value, String> {
        let text = |key: &str| cmd[key].as_str();
        let int = |key: &str| cmd[key].as_i64();
        let flag = |key: &str| cmd[key].as_bool();
        let desk = self.player.desk;
        match text("cmd").unwrap_or_default() {
            "play" => {
                let from = int("from").unwrap_or(1) as usize;
                let to = int("to").map_or(self.player.recording.records.len(), |v| v as usize);
                let speed = cmd["speed"].as_f64().unwrap_or(1.0).max(0.05);
                self.player.play(from, to, speed, self.started)?;
                Ok(json!({"from": from, "to": to}))
            }
            "hold" => {
                self.player.generation.fetch_add(1, Ordering::AcqRel);
                Ok(json!({"frame": self.player.shown.load(Ordering::Acquire)}))
            }
            "press" => self.press(text("keys").ok_or("press needs keys")?, int("hold_ms").unwrap_or(60) as u64),
            "mouse" => self.mouse(
                int("x").ok_or("mouse needs x")? as i32,
                int("y").ok_or("mouse needs y")? as i32,
                text("action").unwrap_or("move"),
                int("delta").unwrap_or(0) as i32,
            ),
            "key" => {
                let vk = int("vk").ok_or("key needs vk")? as u32;
                Ok(json!({"swallowed": send_virtual_key(vk, flag("down").unwrap_or(true)) == Some(true)}))
            }
            "desktop" => {
                if let Some(open) = flag("game_open") {
                    desk.set_game(open, flag("game_minimized").unwrap_or(false));
                }
                if let Some(v) = flag("game_covered") {
                    desk.set_game_covered(v);
                }
                if let Some(v) = flag("browser_open") {
                    desk.set_browser_open(v);
                }
                if let Some(n) = int("monitors") {
                    desk.set_monitors(n as usize);
                }
                match text("focus") {
                    Some("game") => desk.set_focus(VirtualFocus::Game),
                    Some("browser") => desk.set_focus(VirtualFocus::MapBrowser),
                    Some("other") => desk.set_focus(VirtualFocus::OtherApp),
                    Some(other) => return Err(format!("unknown focus {other}")),
                    None => {}
                }
                Ok(json!({"focus": focus_name(desk.foreground())}))
            }
            "state" => Ok(self.state_json()),
            "screenshot" => {
                let path = PathBuf::from(text("path").ok_or("screenshot needs path")?);
                save_bgra_png(&self.picture(text("surface"))?, &path)?;
                Ok(json!({"path": path}))
            }
            "read" => Ok(json!({
                "text": self.read_text(text("surface").ok_or("read needs surface")?, text("lang").unwrap_or("en-US"))?
            })),
            "tray" => self.tray(text("action").ok_or("tray needs action")?),
            "quit" => {
                let _ = self.state.stop_tx.send(true);
                Ok(json!({}))
            }
            other => Err(format!("unknown command {other}")),
        }
    }
}

/// `GenshinHelperNavMiniHud_3` -> `nav_hud`.
fn short_name(class_name: &str) -> &'static str {
    match class_name.rsplit_once('_').map_or(class_name, |(p, _)| p) {
        "GenshinHelperNavMiniHud" => "nav_hud",
        "GenshinHelperHudToast" => "toast",
        "GenshinHelperRadarMap" => "radar",
        "GHMMapGuide" => "mmap_guide",
        _ => "other",
    }
}

fn focus_name(hwnd: isize) -> &'static str {
    match hwnd {
        virtual_desktop::VIRTUAL_GAME_HWND => "game",
        virtual_desktop::VIRTUAL_BROWSER_HWND => "browser",
        _ => "other",
    }
}

fn enlarge(src: &FrameBuf, factor: usize) -> FrameBuf {
    let (w, h) = (src.width as usize, src.height as usize);
    let mut out = FrameBuf::new_zeroed((w * factor) as u32, (h * factor) as u32, PixelFormat::Bgr8);
    for y in 0..h * factor {
        for x in 0..w * factor {
            let s = (y / factor) * src.stride + (x / factor) * 3;
            let d = y * out.stride + x * 3;
            out.data[d..d + 3].copy_from_slice(&src.data[s..s + 3]);
        }
    }
    out
}

fn desktop_event_json(ev: DesktopEvent) -> Value {
    match ev {
        DesktopEvent::Focus(f) => json!({"ev": "focus", "window": match f {
            VirtualFocus::Game => "game",
            VirtualFocus::MapBrowser => "browser",
            VirtualFocus::OtherApp => "other",
        }}),
        DesktopEvent::Sound { kind, volume } => json!({"ev": "sound", "kind": kind, "volume": volume}),
        DesktopEvent::SurfaceShown { name } => json!({"ev": "shown", "surface": short_name(&name)}),
        DesktopEvent::SurfaceHidden { name } => json!({"ev": "hidden", "surface": short_name(&name)}),
        DesktopEvent::Opened(target) => json!({"ev": "opened", "target": target}),
    }
}

/// Refuses to start unless the caller isolated the app from the user's own files, sound and screen.
fn check_isolation() -> Result<(), String> {
    for key in ["GH_HUD_OFFSCREEN", "GH_MUTE_AUDIO", "GH_NO_ELEVATE", "GH_SINGLE_INSTANCE_MUTEX", "GH_PLAY_HOME"] {
        if std::env::var_os(key).is_none_or(|v| v.is_empty()) {
            return Err(format!("{key} must be set (start this through tests/player)"));
        }
    }
    let home = PathBuf::from(std::env::var_os("GH_PLAY_HOME").unwrap_or_default());
    for key in ["LOCALAPPDATA", "APPDATA"] {
        let dir = PathBuf::from(std::env::var_os(key).unwrap_or_default());
        if !dir.starts_with(&home) {
            return Err(format!("{key} must be inside GH_PLAY_HOME, not {}", dir.display()));
        }
    }
    Ok(())
}

pub fn run_play_host(opts: PlayHostOptions) -> Result<(), String> {
    check_isolation()?;
    let started = Instant::now();
    let recording = Recording::open(&opts.session, &opts.ffmpeg)?;
    let (ev_tx, ev_rx) = mpsc::channel();
    let desk = virtual_desktop::install(recording.size(), ev_tx);
    std::thread::spawn(move || {
        for ev in ev_rx {
            emit(desktop_event_json(ev), started);
        }
    });
    let player = Arc::new(Player {
        recording,
        capturer: Arc::new(ReplayCapturer::new()),
        desk,
        generation: AtomicU64::new(0),
        shown: AtomicUsize::new(0),
        current: Mutex::new(None),
    });

    let mut args = <CliArgs as clap::Parser>::parse_from(["GenshinHelper", "--no-tray", "--no-elevate"]);
    args.port = Some(opts.port);
    args.lan_port = Some(opts.lan_port);
    args.standby = opts.standby;
    let host_player = Arc::clone(&player);
    run(
        args,
        RunOverrides {
            capturer: Some(Arc::clone(&player.capturer) as Arc<dyn FrameCapturer>),
            // The recordings are Vietnamese clients with the minimap that turns with the camera.
            game_display_prefs: Some(GenshinDisplayPrefs {
                device_language_type: Some(12),
                minimap_config: Some(0),
                gamma_value: Some(2.2),
                map_open_vk: None,
            }),
            on_ready: Some(Box::new(move |state, tray| {
                let host = Host { started, player: host_player, state, tray, ocr: Mutex::new(None), caption_drag: Mutex::new(None) };
                std::thread::spawn(move || {
                    emit(json!({"ev": "ready"}), started);
                    for line in std::io::stdin().lock().lines() {
                        let Ok(line) = line else { break };
                        let mut reply = match serde_json::from_str::<Value>(&line) {
                            Ok(cmd) => {
                                let mut r = match host.handle(&cmd) {
                                    Ok(result) => json!({"ok": true, "result": result}),
                                    Err(error) => json!({"ok": false, "error": error}),
                                };
                                r["id"] = cmd["id"].clone();
                                r
                            }
                            Err(e) => json!({"ok": false, "error": e.to_string()}),
                        };
                        reply["ev"] = json!("reply");
                        emit(reply, started);
                    }
                    // The driver went away: never leave an orphan app behind.
                    let _ = host.state.stop_tx.send(true);
                });
            })),
        },
    );
    Ok(())
}
