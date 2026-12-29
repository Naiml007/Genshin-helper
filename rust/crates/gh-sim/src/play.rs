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
use crate::frame_cache::{
    CachedFrame, FrameCacheReader, crc32_ieee, default_frame_cache_dir, frame_cache_key,
    lz4_compress_block, lz4_decompress_block,
};
use crate::replay::{
    MetaRecord, env_no_frame_cache, load_meta_jsonl, session_fps, sha256_file_hex,
};
use gh_app::app_main::{CliArgs, RunOverrides, run};
use gh_app::capture_backend::FrameCapturer;
use gh_app::state::AppState;
use gh_core::atomic_io::{create_dir_all_no_reparse, next_temp_nonce, replace_with_retry};
use gh_core::frame::{FrameBuf, FrameView, PixelFormat, RectI32};
use gh_core::gamepad::{GamepadButton, parse_gamepad_combo};
use gh_core::traits::OcrProvider;
use gh_core::ui_layout::compute_ui_layout;
use gh_cv::chat_ui::chat_ui_bottom_strip_roi;
use gh_cv::map_state::MapState;
use gh_hud::layered::OFFSCREEN_TEST_OFFSET;
use gh_win32::game_settings::GenshinDisplayPrefs;
use gh_win32::hotkey::send_virtual_key;
use gh_win32::hotkey_conflicts::hotkey_to_vk_sequence;
use gh_win32::tray::TrayCallbacks;
use gh_win32::virtual_desktop::{
    self, DesktopEvent, Surface, VirtualDesktop, VirtualFocus, VirtualGamepadKind,
};
use gh_win32::wgc_hdr::{MonitorHdrInfo, WgcWindowCaptureOutcome};
use gh_win32::win_ocr::WindowsOcrService;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    mpsc::{self, RecvTimeoutError},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread,
    SetPriorityClass, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST,
};

const VK_LBUTTON: i32 = 0x01;
const LATE_FRAME_THRESHOLD_MS: u64 = 150;
const LATE_EVENT_STEP_MS: u64 = 50;
const CHAT_BUILD_MAX_VIDEO_BYTES: u64 = 1024 * 1024 * 1024;
const FFMPEG_LARGE_VIDEO_BYTES: u64 = 500 * 1024 * 1024;
const FFMPEG_PREFILL_FULL_MAX: usize = 48;
const FFMPEG_PREFILL_FAST_MAX: usize = 48;
const FFMPEG_PREFILL_NORMAL_MAX: usize = 32;
const FFMPEG_POOL_HEADROOM: usize = 8;

/// Picks `(prefill_target, pool_cap)` for an `ffmpeg` clip so short/fast clips decode entirely
/// into RAM before the clip clock starts and longer clips keep a multi-second buffer.
fn ffmpeg_buffer_plan(clip_len: usize, speed: f64) -> (usize, usize) {
    let prefill_target = if clip_len <= FFMPEG_PREFILL_FULL_MAX {
        clip_len
    } else if speed > 1.0 {
        clip_len.min(FFMPEG_PREFILL_FAST_MAX)
    } else {
        clip_len.min(FFMPEG_PREFILL_NORMAL_MAX)
    };
    let pool_cap = if clip_len <= FFMPEG_PREFILL_FULL_MAX {
        clip_len
    } else {
        (prefill_target + FFMPEG_POOL_HEADROOM).min(clip_len)
    };
    (prefill_target, pool_cap)
}

const CHAT_CACHE_HEADER_MAGIC: &[u8; 8] = b"GHCHAT01";
const CHAT_CACHE_TRAILER_MAGIC: &[u8; 8] = b"GHCHEND1";
const CHAT_CACHE_VERSION: u32 = 1;
const CHAT_CACHE_HEADER_LEN: u64 = 64;
const CHAT_CACHE_TRAILER_LEN: i64 = 16;
const CHAT_KEYFRAME_INTERVAL: usize = 32;
const CHAT_ENC_RAW: u8 = 0;
const CHAT_ENC_LZ4: u8 = 1;
const CHAT_ENC_XOR_RAW: u8 = 2;
const CHAT_ENC_XOR_LZ4: u8 = 3;

/// Real-pixel sidecar storing the live-mode `chat_ui_bottom_strip_roi` crop from `video.mkv`.
/// `gh-sim qa` skips the live chat-UI probe when writing `.ghfc`, so live `play-host` merges this
/// verified bit-exact crop onto `.ghfc` `MultiRoi` frames while still catching any other ROI miss.
struct ChatStripReader {
    file: BufReader<File>,
    rect: RectI32,
    frame_count: usize,
    next_idx: usize,
    prev: Vec<u8>,
    scratch: Vec<u8>,
}

struct LockFileGuard(PathBuf);
impl Drop for LockFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct ChatBuildSpec {
    cache_dir: PathBuf,
    key_sha: [u8; 32],
    key_hex: String,
    rect: RectI32,
    frame_count: usize,
    video: PathBuf,
    ffmpeg: PathBuf,
}

impl ChatStripReader {
    fn cache_path(cache_dir: &Path, key_hex: &str) -> PathBuf {
        cache_dir.join(format!("{key_hex}.play_chat_v1"))
    }

    fn open_existing(
        path: &Path,
        expected_sha: [u8; 32],
        expected_rect: RectI32,
        expected_frames: usize,
    ) -> Option<Self> {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        if len < CHAT_CACHE_HEADER_LEN + (CHAT_CACHE_TRAILER_LEN as u64) {
            return None;
        }
        let mut hdr = [0u8; 64];
        f.read_exact(&mut hdr).ok()?;
        if &hdr[0..8] != CHAT_CACHE_HEADER_MAGIC {
            return None;
        }
        let ver = u32::from_le_bytes(hdr[8..12].try_into().ok()?);
        let frames = u32::from_le_bytes(hdr[12..16].try_into().ok()?) as usize;
        let rx = i32::from_le_bytes(hdr[16..20].try_into().ok()?);
        let ry = i32::from_le_bytes(hdr[20..24].try_into().ok()?);
        let rw = i32::from_le_bytes(hdr[24..28].try_into().ok()?);
        let rh = i32::from_le_bytes(hdr[28..32].try_into().ok()?);
        let sha: [u8; 32] = hdr[32..64].try_into().ok()?;
        if ver != CHAT_CACHE_VERSION
            || frames != expected_frames
            || rx != expected_rect.x
            || ry != expected_rect.y
            || rw != expected_rect.width
            || rh != expected_rect.height
            || sha != expected_sha
        {
            return None;
        }
        f.seek(SeekFrom::End(-CHAT_CACHE_TRAILER_LEN)).ok()?;
        let mut trl = [0u8; 16];
        f.read_exact(&mut trl).ok()?;
        if &trl[0..8] != CHAT_CACHE_TRAILER_MAGIC {
            return None;
        }
        let trl_frames = u32::from_le_bytes(trl[8..12].try_into().ok()?) as usize;
        if trl_frames != expected_frames {
            return None;
        }
        f.seek(SeekFrom::Start(CHAT_CACHE_HEADER_LEN)).ok()?;
        let raw_len = (expected_rect.width as usize) * (expected_rect.height as usize) * 3;
        Some(Self {
            file: BufReader::with_capacity(512 * 1024, f),
            rect: expected_rect,
            frame_count: expected_frames,
            next_idx: 1,
            prev: vec![0u8; raw_len],
            scratch: Vec::with_capacity(raw_len),
        })
    }

    fn open_for_recording(
        cache_dir: &Path,
        key_sha: [u8; 32],
        key_hex: &str,
        rect: RectI32,
        frame_count: usize,
    ) -> Option<Self> {
        let path = Self::cache_path(cache_dir, key_hex);
        Self::open_existing(&path, key_sha, rect, frame_count)
    }

    /// Starts building `.play_chat_v1` in a low-priority background thread if it does not exist
    /// yet. Never blocks `play()` (which falls back to `ffmpeg` until the sidecar is ready).
    fn spawn_background_build(
        spec: ChatBuildSpec,
        cancel: Arc<AtomicBool>,
    ) -> Option<std::thread::JoinHandle<()>> {
        let path = Self::cache_path(&spec.cache_dir, &spec.key_hex);
        if Self::open_existing(&path, spec.key_sha, spec.rect, spec.frame_count).is_some() {
            return None;
        }
        create_dir_all_no_reparse(&spec.cache_dir).ok()?;
        let lock_path = spec.cache_dir.join(format!("{}.play_chat_v1.lock", spec.key_hex));
        if let Ok(meta) = std::fs::metadata(&lock_path)
            && let Ok(age) = meta.modified().and_then(|m| m.elapsed().map_err(std::io::Error::other))
            && age > Duration::from_secs(90)
        {
            let _ = std::fs::remove_file(&lock_path);
        }
        if OpenOptions::new().write(true).create_new(true).open(&lock_path).is_err() {
            return None;
        }
        std::thread::Builder::new()
            .name("play-chat-builder".to_owned())
            .spawn(move || {
                let _guard = LockFileGuard(lock_path);
                // SAFETY: Lowers only this background cache-builder thread so live worlds stay smooth.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                let tmp_prefix = format!("{}.play_chat_v1.", spec.key_hex);
                if let Ok(entries) = std::fs::read_dir(&spec.cache_dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if name_str.starts_with(&tmp_prefix)
                            && name_str.ends_with(".tmp")
                            && entry
                                .metadata()
                                .ok()
                                .and_then(|m| m.modified().ok())
                                .and_then(|m| m.elapsed().ok())
                                .is_some_and(|age| age > Duration::from_secs(300))
                        {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
                if Self::open_existing(&path, spec.key_sha, spec.rect, spec.frame_count).is_some() {
                    return;
                }
                let _ = Self::build_file(&spec, &path, &cancel);
            })
            .ok()
    }

    fn build_file(spec: &ChatBuildSpec, dst_path: &Path, cancel: &AtomicBool) -> Option<()> {
        let frame_count = spec.frame_count;
        let rect = spec.rect;
        let crop = format!("crop={}:{}:{}:{}", rect.width, rect.height, rect.x, rect.y);
        let mut child = Command::new(&spec.ffmpeg)
            .current_dir(spec.ffmpeg.parent().unwrap_or(Path::new(".")))
            .creation_flags(BELOW_NORMAL_PRIORITY_CLASS.0)
            .args(["-v", "error", "-threads", "2", "-i"])
            .arg(&spec.video)
            .args(["-vf", &crop, "-frames:v", &frame_count.to_string()])
            .args(["-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut pipe = child.stdout.take()?;
        let tmp_path = spec.cache_dir.join(format!(
            "{}.play_chat_v1.{}.{}.tmp",
            spec.key_hex,
            std::process::id(),
            next_temp_nonce()
        ));
        let write_ok = (|| -> std::io::Result<()> {
            let mut out = BufWriter::with_capacity(512 * 1024, File::create(&tmp_path)?);
            let mut hdr = [0u8; 64];
            hdr[0..8].copy_from_slice(CHAT_CACHE_HEADER_MAGIC);
            hdr[8..12].copy_from_slice(&CHAT_CACHE_VERSION.to_le_bytes());
            hdr[12..16].copy_from_slice(&(frame_count as u32).to_le_bytes());
            hdr[16..20].copy_from_slice(&rect.x.to_le_bytes());
            hdr[20..24].copy_from_slice(&rect.y.to_le_bytes());
            hdr[24..28].copy_from_slice(&rect.width.to_le_bytes());
            hdr[28..32].copy_from_slice(&rect.height.to_le_bytes());
            hdr[32..64].copy_from_slice(&spec.key_sha);
            out.write_all(&hdr)?;

            let raw_len = (rect.width as usize) * (rect.height as usize) * 3;
            let mut batch: Vec<Vec<u8>> = (0..CHAT_KEYFRAME_INTERVAL)
                .map(|_| vec![0u8; raw_len])
                .collect();
            let mut done = 0usize;
            while done < frame_count {
                if cancel.load(Ordering::Acquire) {
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
                }
                let n = (frame_count - done).min(CHAT_KEYFRAME_INTERVAL);
                for slot in &mut batch[..n] {
                    pipe.read_exact(slot)?;
                }
                let slice = &batch[..n];
                let workers = 2usize.min(n).max(1);
                let chunk = n.div_ceil(workers);
                let encoded: Vec<(u8, u32, Vec<u8>)> = std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(workers);
                    for start in (0..n).step_by(chunk) {
                        let end = (start + chunk).min(n);
                        handles.push(s.spawn(move || {
                            let mut xor_buf = vec![0u8; raw_len];
                            let mut part = Vec::with_capacity(end - start);
                            for j in start..end {
                                let cur = &slice[j];
                                let crc = crc32_ieee(cur);
                                let (enc, payload) = if j == 0 {
                                    let comp = lz4_compress_block(cur);
                                    if comp.len() < raw_len {
                                        (CHAT_ENC_LZ4, comp)
                                    } else {
                                        (CHAT_ENC_RAW, cur.clone())
                                    }
                                } else {
                                    let prev = &slice[j - 1];
                                    for ((d, &a), &b) in xor_buf.iter_mut().zip(cur).zip(prev) {
                                        *d = a ^ b;
                                    }
                                    let comp = lz4_compress_block(&xor_buf);
                                    if comp.len() < raw_len {
                                        (CHAT_ENC_XOR_LZ4, comp)
                                    } else {
                                        (CHAT_ENC_XOR_RAW, xor_buf.clone())
                                    }
                                };
                                part.push((enc, crc, payload));
                            }
                            part
                        }));
                    }
                    let mut all = Vec::with_capacity(n);
                    for h in handles {
                        all.extend(h.join().expect("chat strip encoder thread"));
                    }
                    all
                });
                for (enc, crc, payload) in encoded {
                    out.write_all(&[enc])?;
                    out.write_all(&crc.to_le_bytes())?;
                    out.write_all(&(payload.len() as u32).to_le_bytes())?;
                    out.write_all(&payload)?;
                }
                done += n;
            }
            let mut trl = [0u8; 16];
            trl[0..8].copy_from_slice(CHAT_CACHE_TRAILER_MAGIC);
            trl[8..12].copy_from_slice(&(frame_count as u32).to_le_bytes());
            out.write_all(&trl)?;
            out.flush()?;
            Ok(())
        })();
        let _ = child.kill();
        let _ = child.wait();
        if write_ok.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return None;
        }
        if replace_with_retry(&tmp_path, dst_path, 8, Duration::from_millis(50)).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return None;
        }
        Some(())
    }

    fn read_next_into_prev(&mut self, decode: bool) -> Result<bool, String> {
        if self.next_idx > self.frame_count {
            return Ok(false);
        }
        let mut meta = [0u8; 9];
        self.file
            .read_exact(&mut meta)
            .map_err(|e| format!("chat cache header read: {e}"))?;
        let enc = meta[0];
        let expected_crc = u32::from_le_bytes(meta[1..5].try_into().unwrap());
        let payload_len = u32::from_le_bytes(meta[5..9].try_into().unwrap()) as usize;
        if !decode {
            self.file
                .seek(SeekFrom::Current(payload_len as i64))
                .map_err(|e| format!("chat cache seek: {e}"))?;
            self.next_idx += 1;
            return Ok(true);
        }
        let raw_len = self.prev.len();
        self.scratch.resize(payload_len, 0);
        self.file
            .read_exact(&mut self.scratch)
            .map_err(|e| format!("chat cache payload read: {e}"))?;
        match enc {
            CHAT_ENC_RAW => {
                if payload_len != raw_len {
                    return Err("chat cache raw length mismatch".to_owned());
                }
                self.prev.copy_from_slice(&self.scratch);
            }
            CHAT_ENC_LZ4 => {
                lz4_decompress_block(&self.scratch, &mut self.prev)?;
            }
            CHAT_ENC_XOR_RAW => {
                if payload_len != raw_len {
                    return Err("chat cache xor raw length mismatch".to_owned());
                }
                for (p, &x) in self.prev.iter_mut().zip(&self.scratch) {
                    *p ^= x;
                }
            }
            CHAT_ENC_XOR_LZ4 => {
                let mut delta = vec![0u8; raw_len];
                lz4_decompress_block(&self.scratch, &mut delta)?;
                for (p, &x) in self.prev.iter_mut().zip(&delta) {
                    *p ^= x;
                }
            }
            other => return Err(format!("chat cache unknown encoding {other}")),
        }
        if crc32_ieee(&self.prev) != expected_crc {
            return Err(format!("chat cache crc mismatch at frame {}", self.next_idx));
        }
        self.next_idx += 1;
        Ok(true)
    }

    fn skip_to(&mut self, target_idx: usize) -> Result<(), String> {
        let kf_start = ((target_idx.saturating_sub(1)) / CHAT_KEYFRAME_INTERVAL)
            * CHAT_KEYFRAME_INTERVAL
            + 1;
        while self.next_idx < target_idx {
            let need_decode = self.next_idx >= kf_start;
            if !self.read_next_into_prev(need_decode)? {
                return Err("chat cache unexpected EOF".to_owned());
            }
        }
        Ok(())
    }

    fn next_frame(&mut self, materialize: bool) -> Result<Option<FrameBuf>, String> {
        if !self.read_next_into_prev(true)? {
            return Ok(None);
        }
        if !materialize {
            return Ok(None);
        }
        Ok(Some(FrameBuf {
            width: self.rect.width as u32,
            height: self.rect.height as u32,
            stride: (self.rect.width as usize) * 3,
            format: PixelFormat::Bgr8,
            data: self.prev.clone(),
        }))
    }
}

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
    ghfc_key: Option<([u8; 32], String)>,
    chat_build_cancel: Arc<AtomicBool>,
    chat_build_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct CachedReader {
    reader: FrameCacheReader,
    chat: ChatStripReader,
    next_idx: usize,
}

/// Shifts the recorded Desktop top-left minimap and Paimon badge into Genshin's Gamepad safe-area
/// layout so the real tracker auto-detects and switches to Controller HUD mode.
fn transform_top_left_to_gamepad_hud(frame: &mut FrameBuf, full_w: u32, full_h: u32) {
    let bpp = match frame.format {
        PixelFormat::Bgr8 => 3usize,
        PixelFormat::Bgra8 => 4usize,
        _ => return,
    };
    let (Ok(lay_desk), Ok(lay_gp)) = (
        compute_ui_layout(full_w, full_h, false),
        compute_ui_layout(full_w, full_h, true),
    ) else {
        return;
    };
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let fits = |r: RectI32| {
        r.x >= 0
            && r.y >= 0
            && r.width > 0
            && r.height > 0
            && r.x + r.width <= fw
            && r.y + r.height <= fh
    };
    if !fits(lay_desk.minimap_rect)
        || !fits(lay_desk.paimon_rect)
        || !fits(lay_gp.minimap_rect)
        || !fits(lay_gp.paimon_rect)
    {
        return;
    }

    let copy_rect = |src: &FrameBuf, r: RectI32| -> Vec<u8> {
        let (w, h) = (r.width as usize, r.height as usize);
        let mut out = vec![0u8; w * h * bpp];
        for row in 0..h {
            let s0 = (r.y as usize + row) * src.stride + r.x as usize * bpp;
            let d0 = row * w * bpp;
            out[d0..d0 + w * bpp].copy_from_slice(&src.data[s0..s0 + w * bpp]);
        }
        out
    };
    let mm_src = copy_rect(frame, lay_desk.minimap_rect);
    let pm_src = copy_rect(frame, lay_desk.paimon_rect);

    let fill_rect = |dst: &mut FrameBuf, r: RectI32, pad: i32| {
        let x0 = (r.x - pad).max(0) as usize;
        let y0 = (r.y - pad).max(0) as usize;
        let x1 = (r.x + r.width + pad).min(fw) as usize;
        let y1 = (r.y + r.height + pad).min(fh) as usize;
        for y in y0..y1 {
            let row0 = y * dst.stride;
            for x in x0..x1 {
                let p = row0 + x * bpp;
                dst.data[p] = 24;
                dst.data[p + 1] = 24;
                dst.data[p + 2] = 24;
                if bpp == 4 {
                    dst.data[p + 3] = 255;
                }
            }
        }
    };
    fill_rect(frame, lay_desk.paimon_rect, 4);
    fill_rect(frame, lay_desk.minimap_rect, 4);

    let stamp_bilinear = |dst: &mut FrameBuf, src: &[u8], sw: usize, sh: usize, dr: RectI32| {
        let (dw, dh) = (dr.width as usize, dr.height as usize);
        let sx_scale = if dw > 1 {
            (sw.saturating_sub(1) as f64) / ((dw - 1) as f64)
        } else {
            0.0
        };
        let sy_scale = if dh > 1 {
            (sh.saturating_sub(1) as f64) / ((dh - 1) as f64)
        } else {
            0.0
        };
        for dy in 0..dh {
            let sy = dy as f64 * sy_scale;
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(sh.saturating_sub(1));
            let fy = sy - y0 as f64;
            let row_off = (dr.y as usize + dy) * dst.stride;
            for dx in 0..dw {
                let sx = dx as f64 * sx_scale;
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(sw.saturating_sub(1));
                let fx = sx - x0 as f64;
                let i00 = (y0 * sw + x0) * bpp;
                let i10 = (y0 * sw + x1) * bpp;
                let i01 = (y1 * sw + x0) * bpp;
                let i11 = (y1 * sw + x1) * bpp;
                let dp = row_off + (dr.x as usize + dx) * bpp;
                for c in 0..bpp {
                    let top = f64::from(src[i00 + c]) * (1.0 - fx) + f64::from(src[i10 + c]) * fx;
                    let bot = f64::from(src[i01 + c]) * (1.0 - fx) + f64::from(src[i11 + c]) * fx;
                    let val = top * (1.0 - fy) + bot * fy;
                    dst.data[dp + c] = val.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    };
    stamp_bilinear(
        frame,
        &mm_src,
        lay_desk.minimap_rect.width as usize,
        lay_desk.minimap_rect.height as usize,
        lay_gp.minimap_rect,
    );
    stamp_bilinear(
        frame,
        &pm_src,
        lay_desk.paimon_rect.width as usize,
        lay_desk.paimon_rect.height as usize,
        lay_gp.paimon_rect,
    );
}

/// Wraps [`ReplayCapturer`] so any `.ghfc` ROI cache miss is reported immediately as an event and
/// latched into playback results instead of silently returning `None`.
struct PlayCapturer {
    inner: Arc<ReplayCapturer>,
    shown: Arc<AtomicUsize>,
    using_ghfc: Arc<AtomicBool>,
    frame_size: (i32, i32),
    gamepad_hud: AtomicBool,
    started: Instant,
    seed_roi_miss: AtomicBool,
    miss_reported: AtomicBool,
    miss_info: Mutex<Option<(usize, [i32; 4], bool)>>,
}

impl PlayCapturer {
    fn new(
        inner: Arc<ReplayCapturer>,
        shown: Arc<AtomicUsize>,
        using_ghfc: Arc<AtomicBool>,
        frame_size: (i32, i32),
        started: Instant,
    ) -> Self {
        let seed_roi_miss = std::env::var_os("GH_PLAY_SEED_ROI_MISS").is_some_and(|v| {
            let s = v.to_string_lossy();
            s == "1" || s.eq_ignore_ascii_case("true")
        });
        Self {
            inner,
            shown,
            using_ghfc,
            frame_size,
            gamepad_hud: AtomicBool::new(false),
            started,
            seed_roi_miss: AtomicBool::new(seed_roi_miss),
            miss_reported: AtomicBool::new(false),
            miss_info: Mutex::new(None),
        }
    }

    fn maybe_trigger_seeded_miss(&self, left: i32, top: i32, width: i32, height: i32) -> bool {
        if self.using_ghfc.load(Ordering::Acquire)
            && self.shown.load(Ordering::Acquire) > 0
            && self.seed_roi_miss.swap(false, Ordering::AcqRel)
        {
            self.record_miss(left, top, width, height, true);
            return true;
        }
        false
    }

    fn record_miss(&self, left: i32, top: i32, width: i32, height: i32, seeded: bool) {
        let frame = self.shown.load(Ordering::Acquire);
        let rect = [left, top, width, height];
        {
            let mut slot = self.miss_info.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some((frame, rect, seeded));
            }
        }
        if self
            .miss_reported
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            emit(
                json!({
                    "ev": "roi_cache_miss",
                    "frame": frame,
                    "rect": rect,
                    "seeded": seeded,
                }),
                self.started,
            );
        }
    }

    fn miss_snapshot(&self) -> Option<(usize, [i32; 4], bool)> {
        *self.miss_info.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn has_miss(&self) -> bool {
        self.miss_reported.load(Ordering::Acquire) || self.inner.had_roi_cache_miss()
    }
}

impl FrameCapturer for PlayCapturer {
    fn capture_region(&self, left: i32, top: i32, width: i32, height: i32) -> Option<FrameBuf> {
        if self.maybe_trigger_seeded_miss(left, top, width, height) {
            return None;
        }
        let mut res = self.inner.capture_region(left, top, width, height);
        if res.is_none() && self.inner.had_roi_cache_miss() {
            self.record_miss(left, top, width, height, false);
        }
        if let Some(ref mut frame) = res
            && self.gamepad_hud.load(Ordering::Acquire)
            && left == 0
            && top == 0
        {
            transform_top_left_to_gamepad_hud(
                frame,
                self.frame_size.0.max(1) as u32,
                self.frame_size.1.max(1) as u32,
            );
        }
        res
    }

    fn capture_region_bgra(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        if self.maybe_trigger_seeded_miss(left, top, width, height) {
            return None;
        }
        let mut res = self.inner.capture_region_bgra(left, top, width, height);
        if res.is_none() && self.inner.had_roi_cache_miss() {
            self.record_miss(left, top, width, height, false);
        }
        if let Some(ref mut frame) = res
            && self.gamepad_hud.load(Ordering::Acquire)
            && left == 0
            && top == 0
        {
            transform_top_left_to_gamepad_hud(
                frame,
                self.frame_size.0.max(1) as u32,
                self.frame_size.1.max(1) as u32,
            );
        }
        res
    }

    fn capture_window_client_outcome(
        &self,
        hwnd: isize,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> WgcWindowCaptureOutcome {
        self.inner
            .capture_window_client_outcome(hwnd, left, top, width, height)
    }

    fn window_capture_status(&self) -> String {
        self.inner.window_capture_status()
    }

    fn release_window_capture(&self) {
        self.inner.release_window_capture();
    }

    fn release_idle_captures(&self) {
        self.inner.release_idle_captures();
    }

    fn close(&self) {
        self.inner.close();
    }

    fn active_hdr_monitor_info(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<MonitorHdrInfo> {
        self.inner.active_hdr_monitor_info(left, top, width, height)
    }

    fn is_region_hdr(&self, left: i32, top: i32, width: i32, height: i32) -> bool {
        self.inner.is_region_hdr(left, top, width, height)
    }

    fn top_left_hud_bounds(&self) -> Option<(i32, i32)> {
        self.inner.top_left_hud_bounds()
    }
}

struct Player {
    recording: Mutex<Arc<Recording>>,
    ffmpeg: PathBuf,
    capturer: Arc<ReplayCapturer>,
    play_capturer: Arc<PlayCapturer>,
    desk: &'static VirtualDesktop,
    app_state: OnceLock<Arc<AppState>>,
    /// Bumped by every new `play`/`hold`, so an older playback stops immediately.
    generation: AtomicU64,
    wake_lock: Mutex<u64>,
    wake_cv: Condvar,
    feed_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    ghfc: Mutex<Option<CachedReader>>,
    /// 1-based number of the frame on screen.
    shown: Arc<AtomicUsize>,
    shown_is_full: AtomicBool,
    frames_shown: AtomicU64,
    late_frames: AtomicU64,
    max_late_ms: AtomicU64,
    worst_late_frame: AtomicUsize,
    used_ghfc: Arc<AtomicBool>,
    used_ffmpeg: AtomicBool,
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
        let video = session.join("video.mkv");
        let ghfc_key = if env_no_frame_cache() {
            None
        } else {
            let (w, h) = (records[0].frame_w as u32, records[0].frame_h as u32);
            let ff_sha = std::env::var("GH_SIM_FFMPEG_SHA256")
                .ok()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .or_else(|| sha256_file_hex(ffmpeg));
            frame_cache_key(&video, ff_sha.as_deref(), w, h)
        };
        let video_bytes = std::fs::metadata(&video).ok().map(|m| m.len()).unwrap_or(0);
        let chat_build_cancel = Arc::new(AtomicBool::new(false));
        let mut chat_build_handle = None;
        if video_bytes <= CHAT_BUILD_MAX_VIDEO_BYTES
            && let Some((key_sha, ref key_hex)) = ghfc_key
        {
            let (w, h) = (records[0].frame_w, records[0].frame_h);
            let cache_dir = default_frame_cache_dir();
            if FrameCacheReader::open(&cache_dir, key_sha, key_hex, w as u32, h as u32, records.len()).is_some() {
                let (cx, cy, cw_s, ch_s) = chat_ui_bottom_strip_roi(w as u32, h as u32);
                if cw_s > 0 && ch_s > 0 {
                    let chat_rect = RectI32 {
                        x: cx as i32,
                        y: cy as i32,
                        width: cw_s as i32,
                        height: ch_s as i32,
                    };
                    chat_build_handle = ChatStripReader::spawn_background_build(
                        ChatBuildSpec {
                            cache_dir,
                            key_sha,
                            key_hex: key_hex.clone(),
                            rect: chat_rect,
                            frame_count: records.len(),
                            video: video.clone(),
                            ffmpeg: ffmpeg.to_path_buf(),
                        },
                        Arc::clone(&chat_build_cancel),
                    );
                }
            }
        }
        Ok(Self {
            video,
            ffmpeg: ffmpeg.to_path_buf(),
            fps: session_fps(session, &records),
            records,
            ghfc_key,
            chat_build_cancel,
            chat_build_handle: Mutex::new(chat_build_handle),
        })
    }

    fn stop_chat_builder(&self) {
        self.chat_build_cancel.store(true, Ordering::Release);
        if let Some(h) = self
            .chat_build_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = h.join();
        }
    }

    fn size(&self) -> (i32, i32) {
        (self.records[0].frame_w, self.records[0].frame_h)
    }

    fn open_ghfc(&self) -> Option<CachedReader> {
        let (key_sha, key_hex) = self.ghfc_key.as_ref()?;
        let (w, h) = self.size();
        let cache_dir = default_frame_cache_dir();
        let reader = FrameCacheReader::open(
            &cache_dir,
            *key_sha,
            key_hex,
            w as u32,
            h as u32,
            self.records.len(),
        )?;
        let (cx, cy, cw_s, ch_s) = chat_ui_bottom_strip_roi(w as u32, h as u32);
        if cw_s == 0 || ch_s == 0 {
            return None;
        }
        let chat_rect = RectI32 {
            x: cx as i32,
            y: cy as i32,
            width: cw_s as i32,
            height: ch_s as i32,
        };
        let chat = ChatStripReader::open_for_recording(
            &cache_dir,
            *key_sha,
            key_hex,
            chat_rect,
            self.records.len(),
        )?;
        Some(CachedReader {
            reader,
            chat,
            next_idx: 1,
        })
    }

    fn decode(&self, from: usize, count: usize) -> Result<Child, String> {
        // Half a frame early, so rounding can never skip the frame asked for.
        let start_s = ((from as f64 - 1.5) / self.fps).max(0.0);
        let large_video = std::fs::metadata(&self.video)
            .ok()
            .is_some_and(|m| m.len() > FFMPEG_LARGE_VIDEO_BYTES);
        let threads = if large_video { "6" } else { "3" };
        Command::new(&self.ffmpeg)
            // Not the app's temp home: a child left for a moment would keep that folder locked.
            .current_dir(self.ffmpeg.parent().unwrap_or(Path::new(".")))
            .args(["-v", "error", "-threads", threads, "-ss", &format!("{start_s:.4}"), "-i"])
            .arg(&self.video)
            .args(["-frames:v", &count.to_string()])
            .args(["-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg: {e}"))
    }

    fn decode_one(&self, idx: usize) -> Result<FrameBuf, String> {
        let (w, h) = self.size();
        let mut child = self.decode(idx, 1)?;
        let mut pipe = child.stdout.take().ok_or("ffmpeg has no output")?;
        let mut frame = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8);
        let read_res = pipe.read_exact(&mut frame.data);
        let _ = child.kill();
        let _ = child.wait();
        read_res.map_err(|e| format!("cannot decode frame {idx}: {e}"))?;
        Ok(frame)
    }
}

struct ClipTiming {
    frames: u64,
    late_frames: u64,
    max_late_ms: u64,
    worst_late_frame: usize,
    last_reported_late: u64,
}

impl ClipTiming {
    fn new() -> Self {
        Self {
            frames: 0,
            late_frames: 0,
            max_late_ms: 0,
            worst_late_frame: 0,
            last_reported_late: 0,
        }
    }
}

impl Player {
    fn bump_generation(&self) -> u64 {
        let mut g = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        let turn = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *g = turn;
        self.wake_cv.notify_all();
        turn
    }

    fn sleep_until_or_cancelled(&self, turn: u64, due: Instant) -> bool {
        let mut g = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        while *g == turn {
            let rem = due.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return true;
            }
            let (guard, res) = self
                .wake_cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = guard;
            if res.timed_out() {
                break;
            }
        }
        *g == turn
    }

    fn app_needs_full_frame(&self) -> bool {
        self.app_state.get().is_some_and(|st| {
            st.state_machine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .state()
                != MapState::Closed
        })
    }

    fn current_recording(&self) -> Arc<Recording> {
        Arc::clone(&self.recording.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn switch_session(&self, session: &Path) -> Result<Value, String> {
        let _turn = self.bump_generation();
        if let Some(prev) = self.feed_handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = prev.join();
        }
        *self.ghfc.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let new_rec = Arc::new(Recording::open(session, &self.ffmpeg)?);
        let old_rec = self.current_recording();
        if new_rec.size() != old_rec.size() {
            new_rec.stop_chat_builder();
            return Err(format!(
                "session size mismatch: got {:?}, expected {:?}",
                new_rec.size(),
                old_rec.size()
            ));
        }
        let frames = new_rec.records.len();
        let fps = new_rec.fps;
        let prev = {
            let mut slot = self.recording.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *slot, new_rec)
        };
        prev.stop_chat_builder();
        self.shown.store(0, Ordering::Release);
        self.shown_is_full.store(false, Ordering::Release);
        Ok(json!({ "frames": frames, "fps": fps }))
    }

    fn show_full(&self, rec: &Recording, idx: usize, frame: FrameBuf) -> Option<FrameBuf> {
        let (w, h) = (frame.width as i32, frame.height as i32);
        let prev = self.capturer.swap_frame(Some(frame), 0, 0, w, h, false);
        self.shown_is_full.store(true, Ordering::Release);
        self.desk.set_cursor(
            rec.records[idx - 1]
                .cursor_client
                .map(|(x, y)| (x as i32, y as i32)),
        );
        self.shown.store(idx, Ordering::Release);
        prev
    }

    fn show_multi_roi(&self, rec: &Recording, idx: usize, rois: Vec<(gh_core::frame::RectI32, FrameBuf)>) {
        let (w, h) = rec.size();
        self.capturer.set_multi_roi_frame(rois, w, h, false);
        self.shown_is_full.store(false, Ordering::Release);
        self.desk.set_cursor(
            rec.records[idx - 1]
                .cursor_client
                .map(|(x, y)| (x as i32, y as i32)),
        );
        self.shown.store(idx, Ordering::Release);
    }

    fn record_timing(&self, idx: usize, late_ms: u64, clip: &mut ClipTiming, started: Instant) {
        self.frames_shown.fetch_add(1, Ordering::Relaxed);
        clip.frames += 1;
        if late_ms > clip.max_late_ms {
            clip.max_late_ms = late_ms;
            clip.worst_late_frame = idx;
        }
        let prev_max = self.max_late_ms.fetch_max(late_ms, Ordering::Relaxed);
        if late_ms > prev_max {
            self.worst_late_frame.store(idx, Ordering::Relaxed);
        }
        if late_ms > LATE_FRAME_THRESHOLD_MS {
            clip.late_frames += 1;
            self.late_frames.fetch_add(1, Ordering::Relaxed);
            if clip.last_reported_late == 0 || late_ms >= clip.last_reported_late + LATE_EVENT_STEP_MS {
                clip.last_reported_late = late_ms;
                emit(json!({"ev": "late", "frame": idx, "late_ms": late_ms}), started);
            }
        }
    }

    fn source_label(&self) -> &'static str {
        match (
            self.used_ghfc.load(Ordering::Relaxed),
            self.used_ffmpeg.load(Ordering::Relaxed),
        ) {
            (true, false) => "ghfc",
            (false, true) => "ffmpeg",
            (true, true) => "mixed",
            (false, false) => "none",
        }
    }

    fn playback_json(&self) -> Value {
        let miss = self.play_capturer.miss_snapshot();
        json!({
            "frames": self.frames_shown.load(Ordering::Relaxed),
            "late_frames": self.late_frames.load(Ordering::Relaxed),
            "max_late_ms": self.max_late_ms.load(Ordering::Relaxed),
            "worst_late_frame": self.worst_late_frame.load(Ordering::Relaxed),
            "source": self.source_label(),
            "roi_cache_miss": self.play_capturer.has_miss(),
            "roi_miss_frame": miss.map(|m| m.0).unwrap_or(0),
            "roi_miss_rect": miss.map(|m| m.1),
            "roi_miss_seeded": miss.is_some_and(|m| m.2),
        })
    }

    /// Plays frames `from..=to` at recorded speed times `speed`, then keeps the last one on screen.
    /// Returns once the first frame is showing.
    fn play(self: &Arc<Self>, from: usize, to: usize, speed: f64, started: Instant) -> Result<(), String> {
        let rec = self.current_recording();
        let last = rec.records.len();
        if from == 0 || from > to || to > last {
            return Err(format!("frames {from}..{to} are outside 1..{last}"));
        }
        let turn = self.bump_generation();
        if let Some(prev) = self.feed_handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = prev.join();
        }
        let cached = {
            let mut slot = self.ghfc.lock().unwrap_or_else(|e| e.into_inner());
            match slot.take() {
                Some(cr) if cr.next_idx <= from => Some(cr),
                _ => rec.open_ghfc(),
            }
        };
        let (first_tx, first_rx) = mpsc::channel();
        let me = Arc::clone(self);
        let handle = if let Some(mut cached) = cached {
            self.used_ghfc.store(true, Ordering::Relaxed);
            std::thread::Builder::new()
                .name("play-feed".to_owned())
                .spawn(move || {
                    // Prefetch up to 10 frames strictly within `from..=to` on a dedicated reader
                    // thread so disk I/O bursts from parallel builds never stall frame presentation.
                    let (tx, rx) = mpsc::sync_channel::<(usize, CachedFrame)>(10);
                    let pf_me = Arc::clone(&me);
                    let reader_handle = std::thread::Builder::new()
                        .name("play-ghfc-prefetch".to_owned())
                        .spawn(move || {
                            let mut stream_ok = true;
                            while cached.next_idx < from {
                                if pf_me.generation.load(Ordering::Acquire) != turn {
                                    return (cached, stream_ok);
                                }
                                match cached.reader.read_next_frame() {
                                    Ok(Some(cf)) => {
                                        cached.reader.recycle_frame(cf);
                                        cached.next_idx += 1;
                                    }
                                    _ => {
                                        stream_ok = false;
                                        return (cached, stream_ok);
                                    }
                                }
                            }
                            if cached.chat.skip_to(from).is_err() {
                                stream_ok = false;
                                return (cached, stream_ok);
                            }
                            for idx in from..=to {
                                if pf_me.generation.load(Ordering::Acquire) != turn
                                    || cached.next_idx != idx
                                {
                                    break;
                                }
                                match cached.reader.read_next_frame() {
                                    Ok(Some(mut cf)) => {
                                        let need_chat = matches!(cf, CachedFrame::MultiRoi(_));
                                        match cached.chat.next_frame(need_chat) {
                                            Ok(chat_buf_opt) => {
                                                if let (CachedFrame::MultiRoi(rois), Some(chat_buf)) =
                                                    (&mut cf, chat_buf_opt)
                                                {
                                                    rois.push((cached.chat.rect, chat_buf));
                                                }
                                            }
                                            Err(_) => {
                                                stream_ok = false;
                                                break;
                                            }
                                        }
                                        cached.next_idx += 1;
                                        if tx.send((idx, cf)).is_err() {
                                            break;
                                        }
                                    }
                                    _ => {
                                        stream_ok = false;
                                        break;
                                    }
                                }
                            }
                            (cached, stream_ok)
                        });
                    let Ok(reader_handle) = reader_handle else {
                        return;
                    };
                    let mut clock = None;
                    let mut done = from - 1;
                    let mut clip = ClipTiming::new();
                    while let Ok((idx, cf)) = rx.recv() {
                        // If a new clip begins on a MultiRoi frame while the app still has M-Map
                        // open from an earlier clip, decode the real full frame before starting
                        // the clip clock (never synthesize black pixels outside stored ROIs).
                        let full_override = if idx == from
                            && matches!(cf, CachedFrame::MultiRoi(_))
                            && me.app_needs_full_frame()
                        {
                            rec.decode_one(idx).ok()
                        } else {
                            None
                        };
                        let ts = rec.records[idx - 1].ts;
                        let (t0, ts0) = *clock.get_or_insert((Instant::now(), ts));
                        let due = t0 + Duration::from_secs_f64(((ts - ts0) / speed).max(0.0));
                        if !me.sleep_until_or_cancelled(turn, due) {
                            break;
                        }
                        if let Some(frame) = full_override {
                            let _ = me.show_full(&rec, idx, frame);
                        } else {
                            match cf {
                                CachedFrame::Full(frame) => {
                                    let _ = me.show_full(&rec, idx, frame);
                                }
                                CachedFrame::MultiRoi(rois) => me.show_multi_roi(&rec, idx, rois),
                            }
                        }
                        let late_ms = Instant::now().saturating_duration_since(due).as_millis() as u64;
                        me.record_timing(idx, late_ms, &mut clip, started);
                        done = idx;
                        let _ = first_tx.send(());
                    }
                    drop(rx);
                    if let Ok((cached, stream_ok)) = reader_handle.join()
                        && stream_ok
                    {
                        *me.ghfc.lock().unwrap_or_else(|e| e.into_inner()) = Some(cached);
                    }
                    if me.generation.load(Ordering::Acquire) == turn {
                        emit(
                            json!({
                                "ev": "play_done",
                                "frame": done,
                                "complete": done == to,
                                "frames": clip.frames,
                                "late_frames": clip.late_frames,
                                "max_late_ms": clip.max_late_ms,
                                "worst_late_frame": clip.worst_late_frame,
                                "source": "ghfc",
                                "roi_cache_miss": me.play_capturer.has_miss(),
                            }),
                            started,
                        );
                    }
                })
                .map_err(|e| e.to_string())?
        } else {
            self.used_ffmpeg.store(true, Ordering::Relaxed);
            let clip_len = to - from + 1;
            let (prefill_target, pool_cap) = ffmpeg_buffer_plan(clip_len, speed);
            let mut child = rec.decode(from, clip_len)?;
            let mut pipe = child.stdout.take().ok_or("ffmpeg has no output")?;
            let (w, h) = rec.size();
            std::thread::Builder::new()
                .name("play-feed".to_owned())
                .spawn(move || {
                    // Decode ahead using a recycled frame pool and pre-fill before starting the
                    // clip clock so lossless seeks and parallel load never stall frame presentation.
                    let byte_len = (w as usize) * (h as usize) * 3;
                    let (frame_tx, frame_rx) = mpsc::sync_channel::<FrameBuf>(pool_cap);
                    let (recycle_tx, recycle_rx) = mpsc::sync_channel::<FrameBuf>(pool_cap + 2);
                    let reader = std::thread::spawn(move || {
                        let mut allocated = 0usize;
                        loop {
                            let mut buf = if let Ok(reused) = recycle_rx.try_recv() {
                                reused
                            } else if allocated < pool_cap {
                                allocated += 1;
                                FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8)
                            } else {
                                let Ok(reused) = recycle_rx.recv() else {
                                    break;
                                };
                                reused
                            };
                            if buf.data.len() != byte_len {
                                buf = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8);
                            }
                            if pipe.read_exact(&mut buf.data).is_err() {
                                break;
                            }
                            if frame_tx.send(buf).is_err() {
                                break;
                            }
                        }
                    });
                    let mut buffered: VecDeque<FrameBuf> = VecDeque::with_capacity(prefill_target);
                    let mut cancelled = false;
                    while buffered.len() < prefill_target {
                        if me.generation.load(Ordering::Acquire) != turn {
                            cancelled = true;
                            break;
                        }
                        match frame_rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(frame) => buffered.push_back(frame),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    let mut clock = None;
                    let mut done = from - 1;
                    let mut clip = ClipTiming::new();
                    if !cancelled {
                        for idx in from..=to {
                            let frame = if let Some(f) = buffered.pop_front() {
                                f
                            } else if let Ok(f) = frame_rx.recv() {
                                f
                            } else {
                                break;
                            };
                            let ts = rec.records[idx - 1].ts;
                            let (t0, ts0) = *clock.get_or_insert((Instant::now(), ts));
                            let due = t0 + Duration::from_secs_f64(((ts - ts0) / speed).max(0.0));
                            if !me.sleep_until_or_cancelled(turn, due) {
                                break;
                            }
                            if let Some(prev) = me.show_full(&rec, idx, frame)
                                && prev.width == w as u32
                                && prev.height == h as u32
                                && prev.format == PixelFormat::Bgr8
                                && prev.data.len() == byte_len
                            {
                                let _ = recycle_tx.try_send(prev);
                            }
                            let late_ms = Instant::now().saturating_duration_since(due).as_millis() as u64;
                            me.record_timing(idx, late_ms, &mut clip, started);
                            done = idx;
                            let _ = first_tx.send(());
                        }
                    }
                    drop(buffered);
                    drop(frame_rx);
                    drop(recycle_tx);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    if !cancelled && me.generation.load(Ordering::Acquire) == turn {
                        emit(
                            json!({
                                "ev": "play_done",
                                "frame": done,
                                "complete": done == to,
                                "frames": clip.frames,
                                "late_frames": clip.late_frames,
                                "max_late_ms": clip.max_late_ms,
                                "worst_late_frame": clip.worst_late_frame,
                                "source": "ffmpeg",
                                "roi_cache_miss": me.play_capturer.has_miss(),
                            }),
                            started,
                        );
                    }
                })
                .map_err(|e| e.to_string())?
        };
        *self.feed_handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        first_rx
            .recv_timeout(Duration::from_secs(45))
            .map_err(|_| "the recording showed no frame within 45 s".to_owned())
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
            "playback": self.player.playback_json(),
            "tracking_perf": st.diag_perf.snapshot(st.start_instant.elapsed().as_millis() as u64),
            "engine_active": st.engine_active.load(Ordering::Acquire),
            "nav": st.snapshot_nav_state(),
            "ui": st.snapshot_ui_state(),
            "guidance": st.build_nav_diag_snapshot_json(),
            "last_pos": st.game_state.lock().unwrap_or_else(|e| e.into_inner()).last_pos.clone(),
            "toast": {"seq": toast_seq, "title": toast_title, "subtitle": st.hud_toast.last_subtitle()},
            "surfaces": surfaces,
            "gamepad": st.gamepad_status_json(),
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
        let rec = self.player.current_recording();
        let (w, h) = rec.size();
        // Never query a MultiRoi ReplayCapturer for a full frame from test screenshot code,
        // because that would falsely latch `had_roi_cache_miss()`.
        let mut out = if self.player.shown_is_full.load(Ordering::Acquire) {
            match self.player.capturer.capture_region(0, 0, w, h) {
                Some(frame) => frame,
                None => {
                    let idx = self.player.shown.load(Ordering::Acquire);
                    if idx == 0 {
                        return Err("the game shows nothing yet".to_owned());
                    }
                    rec.decode_one(idx)?
                }
            }
        } else {
            let idx = self.player.shown.load(Ordering::Acquire);
            if idx == 0 {
                return Err("the game shows nothing yet".to_owned());
            }
            rec.decode_one(idx)?
        };
        if self.player.play_capturer.gamepad_hud.load(Ordering::Acquire) {
            transform_top_left_to_gamepad_hud(&mut out, w.max(1) as u32, h.max(1) as u32);
        }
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
            "open_world_map" => &t.on_open_world_map,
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

    fn gamepad(&self, cmd: &Value) -> Result<Value, String> {
        let desk = self.player.desk;
        let slot_i64 = cmd.get("slot").and_then(Value::as_i64).unwrap_or(0);
        if !(0..=15).contains(&slot_i64) {
            return Err(format!("invalid controller slot {slot_i64} (expected 0..=15)"));
        }
        let slot = slot_i64 as u8;
        let parse_buttons = |val: &Value| -> Result<u32, String> {
            let arr = val.as_array().ok_or("buttons must be an array of strings")?;
            let mut mask = 0u32;
            for item in arr {
                let tok = item.as_str().ok_or("button name must be a string")?;
                let btn = GamepadButton::parse_token(tok)
                    .ok_or_else(|| format!("unknown gamepad button {tok}"))?;
                mask |= btn.bit();
            }
            Ok(mask)
        };
        let analog = |key: &str| -> Result<Option<f32>, String> {
            match cmd.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .map(|n| Some(n as f32))
                    .ok_or_else(|| format!("{key} must be a finite number")),
            }
        };
        let action = cmd["action"].as_str().ok_or("gamepad needs action")?;
        match action {
            "plug" => {
                let kind = match cmd
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("xbox")
                    .trim()
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "xbox" => VirtualGamepadKind::Xbox,
                    "playstation" | "ps" | "ps4" | "ps5" | "dualsense" | "ds4" => {
                        VirtualGamepadKind::PlayStation
                    }
                    "nintendo" | "switch" | "procon" => VirtualGamepadKind::Nintendo,
                    other => return Err(format!("unknown controller kind {other}")),
                };
                let st = desk.gamepad_plug(slot, kind);
                Ok(json!({ "slot": slot, "connected": true, "packet": st.packet }))
            }
            "unplug" => {
                let removed = desk.gamepad_unplug(slot);
                Ok(json!({ "slot": slot, "connected": false, "removed": removed }))
            }
            "set" => {
                let reset = cmd.get("reset").and_then(Value::as_bool).unwrap_or(false);
                let buttons = match cmd.get("buttons") {
                    None | Some(Value::Null) => reset.then_some(0),
                    Some(v) => Some(parse_buttons(v)?),
                };
                let pick = |key: &str| -> Result<Option<f32>, String> {
                    Ok(analog(key)?.or_else(|| reset.then_some(0.0)))
                };
                let st = desk.gamepad_set(
                    slot,
                    buttons,
                    pick("lt")?,
                    pick("rt")?,
                    pick("lx")?,
                    pick("ly")?,
                    pick("rx")?,
                    pick("ry")?,
                )?;
                Ok(json!({ "slot": slot, "packet": st.packet }))
            }
            "hold" => {
                let add_mask = match cmd.get("buttons") {
                    None | Some(Value::Null) => 0,
                    Some(v) => parse_buttons(v)?,
                };
                let mut packet = 0u32;
                if add_mask != 0 {
                    packet = desk.gamepad_modify_buttons(slot, add_mask, 0)?.packet;
                }
                let (lt, rt, lx, ly, rx, ry) = (
                    analog("lt")?,
                    analog("rt")?,
                    analog("lx")?,
                    analog("ly")?,
                    analog("rx")?,
                    analog("ry")?,
                );
                if add_mask == 0
                    || lt.is_some()
                    || rt.is_some()
                    || lx.is_some()
                    || ly.is_some()
                    || rx.is_some()
                    || ry.is_some()
                {
                    packet = desk.gamepad_set(slot, None, lt, rt, lx, ly, rx, ry)?.packet;
                }
                Ok(json!({ "slot": slot, "packet": packet }))
            }
            "release" => {
                let has_buttons = matches!(cmd.get("buttons"), Some(v) if !v.is_null());
                let (lt, rt, lx, ly, rx, ry) = (
                    analog("lt")?,
                    analog("rt")?,
                    analog("lx")?,
                    analog("ly")?,
                    analog("rx")?,
                    analog("ry")?,
                );
                let has_analog = lt.is_some()
                    || rt.is_some()
                    || lx.is_some()
                    || ly.is_some()
                    || rx.is_some()
                    || ry.is_some();
                if !has_buttons && !has_analog {
                    let st = desk.gamepad_set(
                        slot,
                        Some(0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                        Some(0.0),
                    )?;
                    return Ok(json!({ "slot": slot, "packet": st.packet }));
                }
                let rm_mask = if has_buttons {
                    parse_buttons(&cmd["buttons"])?
                } else {
                    0
                };
                let mut packet = 0u32;
                if rm_mask != 0 {
                    packet = desk.gamepad_modify_buttons(slot, 0, rm_mask)?.packet;
                }
                let lt_eff = lt.or_else(|| ((rm_mask & GamepadButton::Lt.bit()) != 0).then_some(0.0));
                let rt_eff = rt.or_else(|| ((rm_mask & GamepadButton::Rt.bit()) != 0).then_some(0.0));
                if lt_eff.is_some()
                    || rt_eff.is_some()
                    || lx.is_some()
                    || ly.is_some()
                    || rx.is_some()
                    || ry.is_some()
                {
                    packet = desk
                        .gamepad_set(slot, None, lt_eff, rt_eff, lx, ly, rx, ry)?
                        .packet;
                }
                Ok(json!({ "slot": slot, "packet": packet }))
            }
            "press" => {
                let hold_ms = cmd.get("hold_ms").and_then(Value::as_u64).unwrap_or(60);
                let (modifiers, trigger) = if let Some(raw) = cmd.get("combo").and_then(Value::as_str) {
                    let parsed = parse_gamepad_combo(raw)
                        .ok_or_else(|| format!("unknown gamepad combo {raw}"))?;
                    (parsed.modifiers, parsed.trigger)
                } else if let Some(raw) = cmd.get("button").and_then(Value::as_str) {
                    let btn = GamepadButton::parse_token(raw)
                        .ok_or_else(|| format!("unknown gamepad button {raw}"))?;
                    (Vec::new(), btn)
                } else {
                    return Err("gamepad press needs combo or button".to_owned());
                };
                let apply_btn = |btn: GamepadButton, down: bool| -> Result<u32, String> {
                    if btn == GamepadButton::Lt {
                        Ok(desk
                            .gamepad_set(slot, None, Some(if down { 0.9 } else { 0.0 }), None, None, None, None, None)?
                            .packet)
                    } else if btn == GamepadButton::Rt {
                        Ok(desk
                            .gamepad_set(slot, None, None, Some(if down { 0.9 } else { 0.0 }), None, None, None, None)?
                            .packet)
                    } else if down {
                        Ok(desk.gamepad_modify_buttons(slot, btn.bit(), 0)?.packet)
                    } else {
                        Ok(desk.gamepad_modify_buttons(slot, 0, btn.bit())?.packet)
                    }
                };
                for &m in &modifiers {
                    apply_btn(m, true)?;
                }
                if !modifiers.is_empty() {
                    std::thread::sleep(Duration::from_millis(25));
                }
                apply_btn(trigger, true)?;
                std::thread::sleep(Duration::from_millis(hold_ms));
                let mut packet = apply_btn(trigger, false)?;
                if !modifiers.is_empty() {
                    std::thread::sleep(Duration::from_millis(25));
                }
                for &m in modifiers.iter().rev() {
                    packet = apply_btn(m, false)?;
                }
                Ok(json!({ "slot": slot, "packet": packet }))
            }
            other => Err(format!("unknown gamepad action {other}")),
        }
    }

    fn handle(&self, cmd: &Value) -> Result<Value, String> {
        let text = |key: &str| cmd[key].as_str();
        let int = |key: &str| cmd[key].as_i64();
        let flag = |key: &str| cmd[key].as_bool();
        let desk = self.player.desk;
        match text("cmd").unwrap_or_default() {
            "play" => {
                let rec = self.player.current_recording();
                let from = int("from").unwrap_or(1) as usize;
                let to = int("to").map_or(rec.records.len(), |v| v as usize);
                let speed = cmd["speed"].as_f64().unwrap_or(1.0).max(0.05);
                self.player.play(from, to, speed, self.started)?;
                Ok(json!({"from": from, "to": to}))
            }
            "session" => {
                let path = text("session").ok_or("session needs path")?;
                self.player.switch_session(Path::new(path))
            }
            "metrics" => {
                let mut m = process_metrics();
                m["uptime_ms"] = json!(self.started.elapsed().as_millis() as u64);
                m["tracking_perf"] = self
                    .state
                    .diag_perf
                    .snapshot(self.state.start_instant.elapsed().as_millis() as u64);
                m["playback"] = self.player.playback_json();
                Ok(m)
            }
            "hold" => {
                self.player.bump_generation();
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
            "gamepad" => self.gamepad(cmd),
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
                if let Some(gp_hud) = flag("gamepad_hud") {
                    self.player
                        .play_capturer
                        .gamepad_hud
                        .store(gp_hud, Ordering::Release);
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
            "wm_click" => {
                let lx = cmd.get("x").and_then(Value::as_f64).ok_or("wm_click needs x")? as f32;
                let ly = cmd.get("y").and_then(Value::as_f64).ok_or("wm_click needs y")? as f32;
                let hit = self.state.world_map.virtual_click(lx, ly);
                Ok(json!({ "hit": hit, "state": self.state.world_map.ui_state_json() }))
            }
            "wm_rclick" => {
                let lx = cmd.get("x").and_then(Value::as_f64).ok_or("wm_rclick needs x")? as f32;
                let ly = cmd.get("y").and_then(Value::as_f64).ok_or("wm_rclick needs y")? as f32;
                let hit = self.state.world_map.virtual_right_click(lx, ly);
                Ok(json!({ "hit": hit, "state": self.state.world_map.ui_state_json() }))
            }
            "wm_dblclick" => {
                let lx = cmd.get("x").and_then(Value::as_f64).ok_or("wm_dblclick needs x")? as f32;
                let ly = cmd.get("y").and_then(Value::as_f64).ok_or("wm_dblclick needs y")? as f32;
                let hit = self.state.world_map.virtual_double_click(lx, ly);
                Ok(json!({ "hit": hit, "state": self.state.world_map.ui_state_json() }))
            }
            "wm_set_fg" => {
                let fg = cmd.get("fg").and_then(Value::as_bool).unwrap_or(false);
                self.state.world_map.set_virtual_foreground(fg);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_type" => {
                let txt = text("text").ok_or("wm_type needs text")?;
                self.state.world_map.virtual_type(txt);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_scroll" => {
                let lx = cmd.get("x").and_then(Value::as_f64).unwrap_or(180.0) as f32;
                let ly = cmd.get("y").and_then(Value::as_f64).unwrap_or(360.0) as f32;
                let delta = cmd.get("delta").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                self.state.world_map.virtual_scroll(lx, ly, delta);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_drag" => {
                let x0 = cmd.get("x0").and_then(Value::as_f64).ok_or("wm_drag needs x0")? as f32;
                let y0 = cmd.get("y0").and_then(Value::as_f64).ok_or("wm_drag needs y0")? as f32;
                let x1 = cmd.get("x1").and_then(Value::as_f64).ok_or("wm_drag needs x1")? as f32;
                let y1 = cmd.get("y1").and_then(Value::as_f64).ok_or("wm_drag needs y1")? as f32;
                self.state.world_map.virtual_drag(x0, y0, x1, y1);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_zoom" => {
                let lx = cmd.get("x").and_then(Value::as_f64).unwrap_or(560.0) as f32;
                let ly = cmd.get("y").and_then(Value::as_f64).unwrap_or(370.0) as f32;
                let delta = cmd.get("delta").and_then(Value::as_f64).unwrap_or(0.35);
                self.state.world_map.virtual_zoom(lx, ly, delta);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_key" => {
                let key = text("key").ok_or("wm_key needs key")?;
                self.state.world_map.virtual_key(key);
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_close" => {
                self.state.close_world_map();
                Ok(self.state.world_map.ui_state_json())
            }
            "wm_state" => {
                let hits: Vec<Value> = self
                    .state
                    .world_map
                    .hits_snapshot()
                    .into_iter()
                    .map(|h| {
                        json!({
                            "x": h.rect.x,
                            "y": h.rect.y,
                            "w": h.rect.w,
                            "h": h.rect.h,
                            "target": format!("{:?}", h.target),
                        })
                    })
                    .collect();
                let mut st = self.state.world_map.ui_state_json();
                if let Some(obj) = st.as_object_mut() {
                    obj.insert("hits".to_owned(), Value::Array(hits));
                }
                Ok(st)
            }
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
        "GenshinHelperWorldMap" => "world_map",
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

fn raise_process_priority() {
    // SAFETY: Raises only to AboveNormal (never High or Realtime) so parallel builds do not
    // starve real-time virtual-player playback.
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) };
}

pub fn run_play_host(opts: PlayHostOptions) -> Result<(), String> {
    check_isolation()?;
    raise_process_priority();
    let started = Instant::now();
    let recording = Recording::open(&opts.session, &opts.ffmpeg)?;
    let (ev_tx, ev_rx) = mpsc::channel();
    let desk = virtual_desktop::install(recording.size(), ev_tx);
    std::thread::spawn(move || {
        for ev in ev_rx {
            emit(desktop_event_json(ev), started);
        }
    });
    let capturer = Arc::new(ReplayCapturer::new());
    let shown = Arc::new(AtomicUsize::new(0));
    let used_ghfc = Arc::new(AtomicBool::new(false));
    let play_capturer = Arc::new(PlayCapturer::new(
        Arc::clone(&capturer),
        Arc::clone(&shown),
        Arc::clone(&used_ghfc),
        recording.size(),
        started,
    ));
    let player = Arc::new(Player {
        recording: Mutex::new(Arc::new(recording)),
        ffmpeg: opts.ffmpeg.clone(),
        capturer,
        play_capturer,
        desk,
        app_state: OnceLock::new(),
        generation: AtomicU64::new(0),
        wake_lock: Mutex::new(0),
        wake_cv: Condvar::new(),
        feed_handle: Mutex::new(None),
        ghfc: Mutex::new(None),
        shown,
        shown_is_full: AtomicBool::new(false),
        frames_shown: AtomicU64::new(0),
        late_frames: AtomicU64::new(0),
        max_late_ms: AtomicU64::new(0),
        worst_late_frame: AtomicUsize::new(0),
        used_ghfc,
        used_ffmpeg: AtomicBool::new(false),
    });

    let mut args = <CliArgs as clap::Parser>::parse_from(["GenshinHelper", "--no-tray", "--no-elevate"]);
    args.port = Some(opts.port);
    args.lan_port = Some(opts.lan_port);
    args.standby = opts.standby;
    let host_player = Arc::clone(&player);
    run(
        args,
        RunOverrides {
            capturer: Some(Arc::clone(&player.play_capturer) as Arc<dyn FrameCapturer>),
            // The recordings are Vietnamese clients with the minimap that turns with the camera.
            game_display_prefs: Some(GenshinDisplayPrefs {
                device_language_type: Some(12),
                minimap_config: Some(0),
                gamma_value: Some(2.2),
                map_open_vk: None,
            }),
            on_ready: Some(Box::new(move |state, tray| {
                let _ = host_player.app_state.set(Arc::clone(&state));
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
    player.current_recording().stop_chat_builder();
    Ok(())
}

#[cfg(windows)]
fn process_metrics() -> Value {
    use std::ffi::c_void;

    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const GR_GDIOBJECTS: u32 = 0;
    const GR_USEROBJECTS: u32 = 1;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmemcounters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn GetProcessHandleCount(h_process: *mut c_void, pdw_handle_count: *mut u32) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Thread32First(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h_snapshot: *mut c_void, lpte: *mut ThreadEntry32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetGuiResources(h_process: *mut c_void, ui_flags: u32) -> u32;
    }

    // SAFETY: Standard read-only Win32 process telemetry calls on the current process handle.
    unsafe {
        let hproc = GetCurrentProcess().0;
        let pid = GetCurrentProcessId();

        let mut pmc = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            ..Default::default()
        };
        let mem_ok = K32GetProcessMemoryInfo(hproc, &mut pmc, pmc.cb) != 0;

        let mut handles: u32 = 0;
        let handles_ok = GetProcessHandleCount(hproc, &mut handles) != 0;

        let gdi_objects = GetGuiResources(hproc, GR_GDIOBJECTS);
        let user_objects = GetGuiResources(hproc, GR_USEROBJECTS);

        let mut threads: u32 = 0;
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if !snap.is_null() && snap != (-1isize as *mut c_void) {
            let mut te = ThreadEntry32 {
                dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
                ..Default::default()
            };
            if Thread32First(snap, &mut te) != 0 {
                loop {
                    if te.th32_owner_process_id == pid {
                        threads += 1;
                    }
                    te.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
                    if Thread32Next(snap, &mut te) == 0 {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }

        json!({
            "pid": pid,
            "working_set_bytes": if mem_ok { pmc.working_set_size as u64 } else { 0 },
            "peak_working_set_bytes": if mem_ok { pmc.peak_working_set_size as u64 } else { 0 },
            "private_bytes": if mem_ok { pmc.private_usage as u64 } else { 0 },
            "handles": if handles_ok { handles } else { 0 },
            "threads": threads,
            "gdi_objects": gdi_objects,
            "user_objects": user_objects,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ffmpeg_buffer_plan, process_metrics, transform_top_left_to_gamepad_hud};
    use gh_core::frame::{FrameBuf, PixelFormat};
    use gh_core::ui_layout::compute_ui_layout;

    #[test]
    fn ffmpeg_buffer_plan_prefills_short_and_fast_clips() {
        assert_eq!(ffmpeg_buffer_plan(1, 1.0), (1, 1));
        assert_eq!(ffmpeg_buffer_plan(26, 2.0), (26, 26));
        assert_eq!(ffmpeg_buffer_plan(48, 1.0), (48, 48));
        assert_eq!(ffmpeg_buffer_plan(120, 1.0), (32, 40));
        assert_eq!(ffmpeg_buffer_plan(120, 2.0), (48, 56));
        assert_eq!(ffmpeg_buffer_plan(50, 1.5), (48, 50));
    }

    #[test]
    fn process_metrics_reports_nonzero_counters() {
        let m = process_metrics();
        assert!(m["working_set_bytes"].as_u64().unwrap_or(0) > 0, "metrics={m}");
        assert!(m["private_bytes"].as_u64().unwrap_or(0) > 0, "metrics={m}");
        assert!(m["handles"].as_u64().unwrap_or(0) > 0, "metrics={m}");
        assert!(m["threads"].as_u64().unwrap_or(0) >= 1, "metrics={m}");
    }

    #[test]
    fn transform_top_left_to_gamepad_hud_moves_paimon_and_minimap_for_bgr_and_bgra() {
        let (full_w, full_h) = (2560u32, 1440u32);
        let lay_desk = compute_ui_layout(full_w, full_h, false).unwrap();
        let lay_gp = compute_ui_layout(full_w, full_h, true).unwrap();
        for (fmt, bpp) in [(PixelFormat::Bgr8, 3usize), (PixelFormat::Bgra8, 4usize)] {
            let cw = 500u32;
            let ch = 400u32;
            let stride = cw as usize * bpp + 16; // non-compact stride
            let mut frame = FrameBuf {
                width: cw,
                height: ch,
                stride,
                format: fmt,
                data: vec![10u8; ch as usize * stride],
            };
            let paint = |f: &mut FrameBuf, r: gh_core::frame::RectI32, px: [u8; 4]| {
                for y in r.y..(r.y + r.height) {
                    for x in r.x..(r.x + r.width) {
                        let i = y as usize * f.stride + x as usize * bpp;
                        f.data[i..i + bpp].copy_from_slice(&px[..bpp]);
                    }
                }
            };
            paint(&mut frame, lay_desk.minimap_rect, [20, 180, 40, 255]);
            paint(&mut frame, lay_desk.paimon_rect, [40, 90, 230, 255]);
            transform_top_left_to_gamepad_hud(&mut frame, full_w, full_h);

            let sample = |r: gh_core::frame::RectI32| {
                let x = (r.x + r.width / 2) as usize;
                let y = (r.y + r.height / 2) as usize;
                let i = y * frame.stride + x * bpp;
                [frame.data[i], frame.data[i + 1], frame.data[i + 2]]
            };
            // Gamepad target rects hold the moved minimap & Paimon colors.
            assert_eq!(sample(lay_gp.minimap_rect), [20, 180, 40]);
            assert_eq!(sample(lay_gp.paimon_rect), [40, 90, 230]);
            // Old desktop-only Paimon corner is cleared.
            let old_i = (lay_desk.paimon_rect.y as usize) * frame.stride
                + (lay_desk.paimon_rect.x as usize) * bpp;
            assert_eq!([frame.data[old_i], frame.data[old_i + 1], frame.data[old_i + 2]], [24, 24, 24]);
        }
    }
}
