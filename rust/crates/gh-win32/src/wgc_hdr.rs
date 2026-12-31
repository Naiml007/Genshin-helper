//! Native DXGI HDR detection + Windows Graphics Capture (WGC) `R16G16B16A16Float` capture.
//!
//! Automatically detects whether a display monitor is running Windows HDR / Auto-HDR via
//! `IDXGIOutput6::GetDesc1` (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`), queries the exact
//! user Windows "SDR content brightness" slider via `DisplayConfigGetDeviceInfo`
//! (`DISPLAYCONFIG_SDR_WHITE_LEVEL`), captures linear scRGB `RGBA16F` frames via free-threaded
//! WGC (`Direct3D11CaptureFramePool::CreateFreeThreaded`), and tonemaps only the requested ROI
//! to SDR `Bgra8`/`Bgr8` via [`crate::hdr_tonemap`].
//!
//! Strictly read-only — zero `SendInput`, zero external DLLs beyond standard Windows OS libraries.

use crate::hdr_tonemap::{
    DEFAULT_SDR_WHITE_LEVEL_NITS, sdr_white_level_from_windows_raw, tonemap_rgba16f_to_bgr8,
    tonemap_rgba16f_to_bgra8,
};
use gh_core::frame::{FrameBuf, PixelFormat};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};
use windows::core::Interface;

/// Refresh interval for cached DXGI monitor HDR status + Windows SDR white level.
const HDR_TOPOLOGY_TTL: Duration = Duration::from_secs(15);
/// Cooldown before retrying WGC initialization after a transient failure (e.g. GPU reset).
const WGC_RETRY_COOLDOWN: Duration = Duration::from_secs(3);
/// Max wait for the very first DWM frame after starting a new WGC monitor capture session.
const WGC_FIRST_FRAME_WAIT: Duration = Duration::from_millis(160);
/// Max total warm-up window for DWM to deliver the very first per-window WGC frame before declaring failure.
/// Empirically on Windows 11 24H2/26300, cold `CreateForWindow` first-frame delivery takes ~120-260 ms.
const WGC_WINDOW_WARMUP_TIMEOUT: Duration = Duration::from_millis(1500);
/// Synchronous wait budget used only by one-shot `WgcWindowSession::capture_client` callers.
const WGC_WINDOW_BLOCKING_WAIT: Duration = Duration::from_millis(320);
/// Cached staging texture slots per WGC monitor session (matches GDI's 4-slot DIB pool).
const WGC_STAGING_POOL_SLOTS: usize = 4;

/// Outcome of a per-window borderless WGC client-area capture attempt.
pub enum WgcWindowCaptureOutcome {
    /// Overlay-free client pixels captured directly from the target `HWND`.
    Frame(FrameBuf),
    /// WGC session is open and healthy, waiting for DWM to deliver its first frame.
    /// Callers must keep overlays at `WDA_EXCLUDEFROMCAPTURE` and may use desktop fallback
    /// for this tick without closing the warming WGC session.
    WarmingUp,
    /// Per-window WGC is unavailable or failed (session closed / in retry cooldown).
    Failed,
}

/// HDR capability and desktop coordinates for a single Windows display monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorHdrInfo {
    /// Raw `HMONITOR` handle stored as `isize`.
    pub hmonitor: isize,
    /// Monitor desktop rectangle `(left, top, width, height)` in virtual desktop pixels.
    pub rect: (i32, i32, i32, i32),
    /// True when Windows Advanced Color / HDR10 (`G2084_P2020`) is active on this monitor.
    pub is_hdr: bool,
    /// Windows "SDR content brightness" white level in nits (`[80.0, 1000.0]`).
    pub sdr_white_nits: f32,
}

impl MonitorHdrInfo {
    /// Returns true if screen region `(left, top, width, height)` lies wholly inside this monitor.
    #[inline]
    pub fn contains_region(&self, left: i32, top: i32, width: i32, height: i32) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let (ml, mt, mw, mh) = self.rect;
        if mw <= 0 || mh <= 0 {
            return false;
        }
        let r_right = i64::from(left) + i64::from(width);
        let r_bottom = i64::from(top) + i64::from(height);
        let m_right = i64::from(ml) + i64::from(mw);
        let m_bottom = i64::from(mt) + i64::from(mh);
        i64::from(left) >= i64::from(ml)
            && i64::from(top) >= i64::from(mt)
            && r_right <= m_right
            && r_bottom <= m_bottom
    }
}

fn ensure_winrt_initialized() {
    let _ = crate::win_ocr::ensure_winrt_initialized();
}

fn utf16_cstr_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Queries active DisplayConfig paths and maps GDI device names (e.g. `\\.\DISPLAY1`) to
/// their Windows SDR content brightness white level in nits.
fn query_sdr_white_levels_by_device_name() -> HashMap<String, f32> {
    let mut out = HashMap::new();
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    // SAFETY: Querying buffer sizes for active display paths.
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
    };
    if err != ERROR_SUCCESS || num_paths == 0 {
        return out;
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
    // SAFETY: `paths` and `modes` are sized according to `GetDisplayConfigBufferSizes`.
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return out;
    }

    for path in paths.iter().take(num_paths as usize) {
        let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: `src_name.header` is initialized with exact struct size and type tag.
        let rc_src = unsafe { DisplayConfigGetDeviceInfo(&mut src_name.header) };
        if rc_src != ERROR_SUCCESS.0 as i32 {
            continue;
        }
        let dev_name = utf16_cstr_to_string(&src_name.viewGdiDeviceName);
        if dev_name.is_empty() {
            continue;
        }

        let mut sdr_info = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            SDRWhiteLevel: 0,
        };
        // SAFETY: `sdr_info.header` is initialized with exact struct size and type tag.
        let rc_sdr = unsafe { DisplayConfigGetDeviceInfo(&mut sdr_info.header) };
        let nits = if rc_sdr == ERROR_SUCCESS.0 as i32 && sdr_info.SDRWhiteLevel > 0 {
            sdr_white_level_from_windows_raw(sdr_info.SDRWhiteLevel)
        } else {
            DEFAULT_SDR_WHITE_LEVEL_NITS
        };
        out.insert(dev_name.to_ascii_uppercase(), nits);
    }
    out
}

/// Enumerates all active DXGI outputs and returns their HDR state, desktop rects, and SDR white levels.
pub fn enumerate_monitors_hdr_info() -> Vec<MonitorHdrInfo> {
    let mut raw_entries: Vec<(MonitorHdrInfo, String)> = Vec::new();
    // SAFETY: Standard DXGI 1.1 factory enumeration (read-only).
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let mut any_hdr = false;

    let mut adapter_idx = 0u32;
    loop {
        // SAFETY: Enumerates adapters until `DXGI_ERROR_NOT_FOUND`.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_idx) }) else {
            break;
        };
        adapter_idx += 1;

        let mut output_idx = 0u32;
        loop {
            // SAFETY: Enumerates outputs on `adapter` until `DXGI_ERROR_NOT_FOUND`.
            let Ok(output) = (unsafe { adapter.EnumOutputs(output_idx) }) else {
                break;
            };
            output_idx += 1;

            let Ok(output6) = output.cast::<IDXGIOutput6>() else {
                continue;
            };
            // SAFETY: Queries `DXGI_OUTPUT_DESC1` on valid `IDXGIOutput6`.
            let Ok(desc) = (unsafe { output6.GetDesc1() }) else {
                continue;
            };
            if !desc.AttachedToDesktop.as_bool() || desc.Monitor.is_invalid() {
                continue;
            }
            let r: RECT = desc.DesktopCoordinates;
            let w = r.right.saturating_sub(r.left);
            let h = r.bottom.saturating_sub(r.top);
            if w <= 0 || h <= 0 {
                continue;
            }
            let dev_name = utf16_cstr_to_string(&desc.DeviceName).to_ascii_uppercase();
            let is_hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
            any_hdr |= is_hdr;

            raw_entries.push((
                MonitorHdrInfo {
                    hmonitor: desc.Monitor.0 as isize,
                    rect: (r.left, r.top, w, h),
                    is_hdr,
                    sdr_white_nits: DEFAULT_SDR_WHITE_LEVEL_NITS,
                },
                dev_name,
            ));
        }
    }

    if raw_entries.is_empty() {
        return Vec::new();
    }
    let sdr_levels = if any_hdr {
        query_sdr_white_levels_by_device_name()
    } else {
        HashMap::new()
    };

    raw_entries
        .into_iter()
        .map(|(mut info, dev_name)| {
            if info.is_hdr
                && let Some(&nits) = sdr_levels.get(&dev_name)
            {
                info.sdr_white_nits = nits;
            }
            info
        })
        .collect()
}

struct CachedHdrTopology {
    last_refresh: Instant,
    monitors: HashMap<isize, MonitorHdrInfo>,
    any_hdr: bool,
}

static HDR_TOPOLOGY_CACHE: OnceLock<Mutex<Option<CachedHdrTopology>>> = OnceLock::new();
static HDR_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static TOPO_EPOCH: OnceLock<Instant> = OnceLock::new();
static TOPO_INITIALIZED: AtomicBool = AtomicBool::new(false);
static ANY_HDR_CACHED: AtomicBool = AtomicBool::new(false);
static NEXT_TOPO_REFRESH_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn topo_monotonic_ms() -> u64 {
    TOPO_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

fn sync_topo_fast_flags(topo: Option<&CachedHdrTopology>) {
    match topo {
        Some(t) => {
            ANY_HDR_CACHED.store(t.any_hdr, Ordering::Release);
            let age = t.last_refresh.elapsed();
            let next_ms = if age >= HDR_TOPOLOGY_TTL {
                0
            } else {
                topo_monotonic_ms().saturating_add((HDR_TOPOLOGY_TTL - age).as_millis() as u64)
            };
            NEXT_TOPO_REFRESH_MS.store(next_ms, Ordering::Release);
            TOPO_INITIALIZED.store(true, Ordering::Release);
        }
        None => {
            TOPO_INITIALIZED.store(false, Ordering::Release);
            ANY_HDR_CACHED.store(false, Ordering::Release);
            NEXT_TOPO_REFRESH_MS.store(0, Ordering::Release);
        }
    }
}

fn build_cached_hdr_topology() -> CachedHdrTopology {
    let list = enumerate_monitors_hdr_info();
    let any_hdr = list.iter().any(|m| m.is_hdr);
    let mut map = HashMap::with_capacity(list.len());
    for m in list {
        map.insert(m.hmonitor, m);
    }
    CachedHdrTopology {
        last_refresh: Instant::now(),
        monitors: map,
        any_hdr,
    }
}

fn spawn_async_hdr_topology_refresh() {
    if HDR_REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("gh-hdr-topo-refresh".to_owned())
        .spawn(|| {
            let fresh = build_cached_hdr_topology();
            if let Some(cache) = HDR_TOPOLOGY_CACHE.get() {
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                sync_topo_fast_flags(Some(&fresh));
                *guard = Some(fresh);
            }
            HDR_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        HDR_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

fn with_cached_hdr_topology<R>(f: impl FnOnce(&CachedHdrTopology) -> R) -> R {
    let cache = HDR_TOPOLOGY_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        None => {
            // Initial synchronous probe once at startup so the first capture knows HDR state.
            let built = build_cached_hdr_topology();
            sync_topo_fast_flags(Some(&built));
            *guard = Some(built);
        }
        Some(c) if c.last_refresh.elapsed() >= HDR_TOPOLOGY_TTL => {
            // Non-blocking background refresh eliminates periodic 15-40ms DXGI stalls on the 60 Hz capture loop.
            spawn_async_hdr_topology_refresh();
        }
        Some(c) => {
            sync_topo_fast_flags(Some(c));
        }
    }
    f(guard.as_ref().expect("topology cache initialized"))
}

/// Forces the cached DXGI monitor HDR topology to refresh on the next probe.
pub fn invalidate_hdr_topology_cache() {
    sync_topo_fast_flags(None);
    if let Some(cache) = HDR_TOPOLOGY_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        *guard = None;
    }
}

/// Returns [`MonitorHdrInfo`] if the requested screen region lies wholly inside an active HDR monitor.
///
/// Fast-paths lock-free in `< 100 ns` on SDR-only desktops without touching D3D11 or WinRT.
pub fn probe_hdr_monitor_for_region(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Option<MonitorHdrInfo> {
    if width <= 0 || height <= 0 {
        return None;
    }
    if TOPO_INITIALIZED.load(Ordering::Acquire)
        && !ANY_HDR_CACHED.load(Ordering::Acquire)
        && topo_monotonic_ms() < NEXT_TOPO_REFRESH_MS.load(Ordering::Acquire)
    {
        return None;
    }
    with_cached_hdr_topology(|topo| {
        if !topo.any_hdr {
            return None;
        }
        topo.monitors
            .values()
            .copied()
            .find(|info| info.is_hdr && info.contains_region(left, top, width, height))
    })
}

#[inline]
fn is_software_adapter_flags(flags: u32) -> bool {
    (flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
}

fn is_software_dxgi_device(dxgi_device: &IDXGIDevice) -> bool {
    // SAFETY: Standard read-only DXGI adapter descriptor query on a valid `IDXGIDevice`.
    let Ok(adapter) = (unsafe { dxgi_device.GetAdapter() }) else {
        return false;
    };
    let Ok(adapter1) = adapter.cast::<IDXGIAdapter1>() else {
        return false;
    };
    // SAFETY: `GetDesc1` writes `DXGI_ADAPTER_DESC1` for a valid `IDXGIAdapter1`.
    let Ok(desc) = (unsafe { adapter1.GetDesc1() }) else {
        return false;
    };
    is_software_adapter_flags(desc.Flags)
}

/// Returns true if Windows Graphics Capture is supported on the current Windows version.
pub fn is_wgc_supported() -> bool {
    ensure_winrt_initialized();
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

struct StagingSlot {
    width: u32,
    height: u32,
    _tex: ID3D11Texture2D,
    res: ID3D11Resource,
}

fn create_staging_slot(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Option<StagingSlot> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    // SAFETY: Creating CPU-readable staging texture for ROI readback.
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut tex)).ok()?;
    }
    let tex = tex?;
    let res = tex.cast::<ID3D11Resource>().ok()?;
    Some(StagingSlot {
        width,
        height,
        _tex: tex,
        res,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_bgra_or_bgr_from_mapped(
    src_bytes: &[u8],
    w: u32,
    h: u32,
    row_pitch: usize,
    is_hdr: bool,
    sdr_white_nits: f32,
    bgra: bool,
    dst: &mut FrameBuf,
) -> Result<(), &'static str> {
    let fmt = if bgra {
        PixelFormat::Bgra8
    } else {
        PixelFormat::Bgr8
    };
    let w_usize = w as usize;
    let h_usize = h as usize;
    dst.width = w;
    dst.height = h;
    dst.format = fmt;
    dst.stride = w_usize * fmt.channels();

    if is_hdr {
        if bgra {
            tonemap_rgba16f_to_bgra8(src_bytes, w, h, row_pitch, sdr_white_nits, &mut dst.data)
                .map_err(|_| "tonemap_failed")?;
        } else {
            tonemap_rgba16f_to_bgr8(src_bytes, w, h, row_pitch, sdr_white_nits, &mut dst.data)
                .map_err(|_| "tonemap_failed")?;
        }
        return Ok(());
    }

    let total = dst.stride * h_usize;
    if dst.data.len() > total {
        dst.data.truncate(total);
    } else if dst.data.len() < total {
        dst.data.resize(total, 0);
    }
    let min_row_bytes = w_usize * 4;
    if bgra {
        for y in 0..h_usize {
            let src_row = &src_bytes[y * row_pitch..y * row_pitch + min_row_bytes];
            let dst_row = &mut dst.data[y * dst.stride..y * dst.stride + min_row_bytes];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[2];
                dst_px[3] = 255;
            }
        }
    } else if row_pitch == min_row_bytes {
        crate::capture::bgra_to_bgr_into(&src_bytes[..min_row_bytes * h_usize], &mut dst.data);
    } else {
        let dst_row_bytes = w_usize * 3;
        for y in 0..h_usize {
            let src_row = &src_bytes[y * row_pitch..y * row_pitch + min_row_bytes];
            let dst_row = &mut dst.data[y * dst.stride..y * dst.stride + dst_row_bytes];
            crate::capture::bgra_to_bgr_into(src_row, dst_row);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HdrReadbackKey {
    frame_seq: u64,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    nits_bits: u32,
    bgra: bool,
    dst_ptr: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowReadbackKey {
    frame_seq: u64,
    cw: u32,
    ch: u32,
    nits_bits: u32,
    bgra: bool,
    dst_ptr: usize,
}

/// Persistent free-threaded WGC `R16G16B16A16Float` capture session bound to one `HMONITOR`.
// Field order drops WGC session/pool/item before D3D11 textures/context/device.
pub struct WgcHdrMonitorSession {
    session: GraphicsCaptureSession,
    frame_pool: Direct3D11CaptureFramePool,
    _item: GraphicsCaptureItem,
    latest_gpu_tex: Option<(ID3D11Texture2D, ID3D11Resource)>,
    staging_slots: Vec<StagingSlot>,
    winrt_device: IDirect3DDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    content_size: SizeInt32,
    latest_tex_dims: (u32, u32),
    frame_seq: u64,
    latest_gpu_seq: u64,
    full_staging_seq: Option<u64>,
    last_staged_key: Option<(u64, u32, u32, u32, u32)>,
    last_readback: Option<HdrReadbackKey>,
    closed: bool,
}

// SAFETY: All WinRT/D3D11 interfaces are initialized in MTA and exclusively accessed while
// holding the parent `Mutex` (single-owner serialized immediate context access).
unsafe impl Send for WgcHdrMonitorSession {}

struct MappedTextureGuard<'a> {
    context: &'a ID3D11DeviceContext,
    resource: &'a ID3D11Resource,
}

impl Drop for MappedTextureGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Paired 1:1 with a successful `ID3D11DeviceContext::Map`.
        unsafe {
            self.context.Unmap(self.resource, 0);
        }
    }
}

impl WgcHdrMonitorSession {
    /// Opens a live WGC `R16G16B16A16Float` capture session on `hmonitor`.
    pub fn try_open_monitor(hmonitor: isize) -> Option<Self> {
        if hmonitor == 0 || !is_wgc_supported() {
            return None;
        }
        ensure_winrt_initialized();

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: Creating a standard hardware D3D11 device with BGRA support for WGC interop.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .ok()?;
        }
        let device = device?;
        let context = context?;
        let dxgi_device: IDXGIDevice = device.cast().ok()?;
        if is_software_dxgi_device(&dxgi_device) {
            return None;
        }
        // SAFETY: Wrapping valid `IDXGIDevice` into WinRT `IDirect3DDevice`.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device).ok()? };
        let winrt_device: IDirect3DDevice = inspectable.cast().ok()?;

        let interop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
        // SAFETY: Creating capture item for validated non-null `HMONITOR`.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(HMONITOR(hmonitor as *mut c_void)).ok()? };
        let content_size = item.Size().ok()?;
        if content_size.Width <= 0 || content_size.Height <= 0 {
            return None;
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::R16G16B16A16Float,
            2,
            content_size,
        )
        .ok()?;
        let session = frame_pool.CreateCaptureSession(&item).ok()?;
        // Disable cursor capture (matches GDI SRCCOPY) and border glow (best-effort on Win11).
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        if session.StartCapture().is_err() {
            let _ = session.Close();
            let _ = frame_pool.Close();
            return None;
        }

        Some(Self {
            session,
            frame_pool,
            _item: item,
            latest_gpu_tex: None,
            staging_slots: Vec::with_capacity(WGC_STAGING_POOL_SLOTS),
            winrt_device,
            context,
            device,
            content_size,
            latest_tex_dims: (0, 0),
            frame_seq: 0,
            latest_gpu_seq: 0,
            full_staging_seq: None,
            last_staged_key: None,
            last_readback: None,
            closed: false,
        })
    }

    fn ensure_latest_gpu_tex(&mut self, width: u32, height: u32) -> Option<()> {
        if self.latest_gpu_tex.is_some() && self.latest_tex_dims == (width, height) {
            return Some(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        // SAFETY: Creating GPU-only copy target matching WGC `R16G16B16A16Float` surface.
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .ok()?;
        }
        let tex = tex?;
        let res = tex.cast::<ID3D11Resource>().ok()?;
        self.latest_gpu_tex = Some((tex, res));
        self.latest_tex_dims = (width, height);
        Some(())
    }

    fn get_or_create_staging_idx(&mut self, width: u32, height: u32) -> Option<usize> {
        if let Some(pos) = self
            .staging_slots
            .iter()
            .position(|s| s.width == width && s.height == height)
        {
            if pos + 1 < self.staging_slots.len() {
                let entry = self.staging_slots.remove(pos);
                self.staging_slots.push(entry);
            }
            return Some(self.staging_slots.len() - 1);
        }
        while self.staging_slots.len() >= WGC_STAGING_POOL_SLOTS {
            self.staging_slots.remove(0);
        }
        let slot = create_staging_slot(&self.device, width, height, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        self.staging_slots.push(slot);
        Some(self.staging_slots.len() - 1)
    }

    /// Drains all queued WGC frames and copies the newest `RGBA16F` frame into either full-frame
    /// staging directly (when capturing full monitor) or `latest_gpu_tex`.
    fn drain_latest_frame_for_roi(&mut self, req_roi: (u32, u32, u32, u32)) -> Result<bool, ()> {
        let mut newest = None;
        let mut resized_to: Option<SizeInt32> = None;
        while let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            if let Ok(sz) = frame.ContentSize()
                && sz.Width > 0
                && sz.Height > 0
                && (sz.Width != self.content_size.Width || sz.Height != self.content_size.Height)
            {
                resized_to = Some(sz);
            }
            if let Some(prev) = newest.replace(frame) {
                let _ = prev.Close();
            }
        }

        let Some(frame) = newest else {
            return Ok(false);
        };

        let copy_res = (|| -> Result<(), ()> {
            let surface = frame.Surface().map_err(|_| ())?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|_| ())?;
            // SAFETY: Extracting `ID3D11Texture2D` backing the WGC frame surface.
            let src_tex: ID3D11Texture2D = unsafe { access.GetInterface().map_err(|_| ())? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Querying texture descriptor on valid `ID3D11Texture2D`.
            unsafe { src_tex.GetDesc(&mut desc) };
            if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT || desc.Width == 0 || desc.Height == 0
            {
                return Err(());
            }
            let src_res: ID3D11Resource = src_tex.cast().map_err(|_| ())?;
            let next_seq = self.frame_seq.wrapping_add(1).max(1);
            let is_full_monitor = req_roi == (0, 0, desc.Width, desc.Height);
            if is_full_monitor {
                let s_idx = self
                    .get_or_create_staging_idx(desc.Width, desc.Height)
                    .ok_or(())?;
                let dst_res = &self.staging_slots[s_idx].res;
                // SAFETY: `dst_res` staging texture matches `(desc.Width, desc.Height)` and format.
                unsafe {
                    self.context.CopyResource(dst_res, &src_res);
                }
                self.latest_tex_dims = (desc.Width, desc.Height);
                self.frame_seq = next_seq;
                self.full_staging_seq = Some(next_seq);
                self.last_staged_key = Some((next_seq, 0, 0, desc.Width, desc.Height));
            } else {
                self.ensure_latest_gpu_tex(desc.Width, desc.Height).ok_or(())?;
                let dst_res = &self.latest_gpu_tex.as_ref().ok_or(())?.1;
                // SAFETY: Both textures share identical dimensions and `R16G16B16A16_FLOAT` format.
                unsafe {
                    self.context.CopyResource(dst_res, &src_res);
                }
                self.frame_seq = next_seq;
                self.latest_gpu_seq = next_seq;
                self.full_staging_seq = None;
            }
            Ok(())
        })();

        let _ = frame.Close();

        if let Some(new_sz) = resized_to {
            self.content_size = new_sz;
            let _ = self.frame_pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::R16G16B16A16Float,
                2,
                new_sz,
            );
        }

        copy_res.map(|()| true)
    }

    /// Captures monitor-relative ROI `(rx, ry, rw, rh)` from the latest WGC `RGBA16F` surface
    /// and tonemaps directly into caller-owned `dst` without intermediate full-frame buffers.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_roi_into(
        &mut self,
        rx: u32,
        ry: u32,
        rw: u32,
        rh: u32,
        sdr_white_nits: f32,
        bgra: bool,
        dst: &mut FrameBuf,
    ) -> Option<()> {
        // Clear cached readback key up front so any early `None` failure path can never leave
        // a stale pointer key behind; restore/set only on verified hit or fresh tonemap.
        let prev_readback = self.last_readback.take();
        if self.closed || rw == 0 || rh == 0 {
            return None;
        }
        let mut got_new = self.drain_latest_frame_for_roi((rx, ry, rw, rh)).ok()?;
        if self.frame_seq == 0 {
            let deadline = Instant::now() + WGC_FIRST_FRAME_WAIT;
            while self.frame_seq == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(4));
                if self.drain_latest_frame_for_roi((rx, ry, rw, rh)).ok()? {
                    got_new = true;
                }
            }
        }
        if self.frame_seq == 0 {
            return None;
        }
        let (tex_w, tex_h) = self.latest_tex_dims;
        if rx.checked_add(rw)? > tex_w || ry.checked_add(rh)? > tex_h {
            return None;
        }

        let want_fmt = if bgra {
            PixelFormat::Bgra8
        } else {
            PixelFormat::Bgr8
        };
        let want_stride = (rw as usize).checked_mul(want_fmt.channels())?;
        let want_len = want_stride.checked_mul(rh as usize)?;
        let readback_key = HdrReadbackKey {
            frame_seq: self.frame_seq,
            rx,
            ry,
            rw,
            rh,
            nits_bits: sdr_white_nits.to_bits(),
            bgra,
            dst_ptr: dst.data.as_ptr() as usize,
        };
        if !got_new
            && prev_readback == Some(readback_key)
            && dst.width == rw
            && dst.height == rh
            && dst.format == want_fmt
            && dst.stride == want_stride
            && dst.data.len() == want_len
        {
            self.last_readback = Some(readback_key);
            return Some(());
        }

        let (staging_idx, crop_rx, crop_ry) = if self.full_staging_seq == Some(self.frame_seq)
            && self.latest_gpu_seq != self.frame_seq
            && let Some(full_idx) = self
                .staging_slots
                .iter()
                .position(|s| s.width == tex_w && s.height == tex_h)
        {
            (full_idx, rx, ry)
        } else {
            if self.latest_gpu_seq != self.frame_seq {
                return None;
            }
            let staging_idx = self.get_or_create_staging_idx(rw, rh)?;
            let stage_key = (self.frame_seq, rx, ry, rw, rh);
            if self.last_staged_key != Some(stage_key) {
                let src_res = &self.latest_gpu_tex.as_ref()?.1;
                let dst_res = &self.staging_slots[staging_idx].res;
                let src_box = D3D11_BOX {
                    left: rx,
                    top: ry,
                    front: 0,
                    right: rx + rw,
                    bottom: ry + rh,
                    back: 1,
                };
                // SAFETY: `src_box` is strictly within `[0..tex_w, 0..tex_h]` and matches staging `(rw, rh)`.
                unsafe {
                    self.context
                        .CopySubresourceRegion(dst_res, 0, 0, 0, 0, src_res, 0, Some(&src_box));
                }
                self.last_staged_key = Some(stage_key);
            }
            (staging_idx, 0u32, 0u32)
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Mapping staging texture for synchronous CPU readback.
        let stage_res = self.staging_slots[staging_idx].res.clone();
        unsafe {
            self.context
                .Map(&stage_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
        }
        let _unmap_guard = MappedTextureGuard {
            context: &self.context,
            resource: &stage_res,
        };

        if mapped.pData.is_null() {
            return None;
        }
        let row_pitch = mapped.RowPitch as usize;
        let slot_w = self.staging_slots[staging_idx].width as usize;
        let slot_min_row = slot_w.checked_mul(8)?;
        let min_row_bytes = (rw as usize).checked_mul(8)?;
        if row_pitch < slot_min_row || row_pitch < min_row_bytes {
            return None;
        }
        let crop_byte_off = (crop_ry as usize)
            .checked_mul(row_pitch)?
            .checked_add((crop_rx as usize).checked_mul(8)?)?;
        let needed_from_crop = (rh as usize)
            .saturating_sub(1)
            .checked_mul(row_pitch)?
            .checked_add(min_row_bytes)?;
        let total_slot_bytes = crop_byte_off.checked_add(needed_from_crop)?;
        // SAFETY: `mapped.pData` points to at least `total_slot_bytes` readable staging bytes
        // until `_unmap_guard` calls `Unmap`.
        let mapped_bytes =
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_slot_bytes) };
        let src_bytes = &mapped_bytes[crop_byte_off..];

        write_bgra_or_bgr_from_mapped(
            src_bytes,
            rw,
            rh,
            row_pitch,
            true,
            sdr_white_nits,
            bgra,
            dst,
        )
        .ok()?;
        self.last_readback = Some(HdrReadbackKey {
            frame_seq: self.frame_seq,
            rx,
            ry,
            rw,
            rh,
            nits_bits: sdr_white_nits.to_bits(),
            bgra,
            dst_ptr: dst.data.as_ptr() as usize,
        });
        Some(())
    }

    /// Captures monitor-relative ROI `(rx, ry, rw, rh)` from the latest WGC `RGBA16F` surface
    /// and tonemaps it to SDR `Bgra8` (or `Bgr8` when `bgra == false`).
    pub fn capture_roi(
        &mut self,
        rx: u32,
        ry: u32,
        rw: u32,
        rh: u32,
        sdr_white_nits: f32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        let fmt = if bgra {
            PixelFormat::Bgra8
        } else {
            PixelFormat::Bgr8
        };
        let mut out = FrameBuf::new_zeroed(0, 0, fmt);
        self.capture_roi_into(rx, ry, rw, rh, sdr_white_nits, bgra, &mut out)?;
        Some(out)
    }

    pub fn invalidate_readback_cache(&mut self) {
        self.last_readback = None;
    }

    fn release_large_staging(&mut self, min_pixels: usize) {
        let before = self.staging_slots.len();
        self.staging_slots.retain(|slot| {
            (slot.width as usize).saturating_mul(slot.height as usize) <= min_pixels
        });
        if self.staging_slots.len() != before {
            if self.full_staging_seq == Some(self.frame_seq)
                && self.latest_gpu_seq != self.frame_seq
            {
                self.frame_seq = 0;
            }
            self.full_staging_seq = None;
            self.last_staged_key = None;
            self.last_readback = None;
        }
    }

    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.frame_seq = 0;
        self.latest_gpu_seq = 0;
        self.full_staging_seq = None;
        self.last_staged_key = None;
        self.last_readback = None;
        self.staging_slots.clear();
        self.latest_gpu_tex = None;
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

impl Drop for WgcHdrMonitorSession {
    fn drop(&mut self) {
        self.close();
    }
}

struct WgcMonitorEntry {
    session: Option<WgcHdrMonitorSession>,
    retry_after: Option<Instant>,
}

/// Manages lazy per-monitor WGC HDR capture sessions with automatic GDI fallback cooldown.
pub struct WgcHdrManager {
    has_sessions: AtomicBool,
    entries: Mutex<HashMap<isize, WgcMonitorEntry>>,
}

impl Default for WgcHdrManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WgcHdrManager {
    pub fn new() -> Self {
        Self {
            has_sessions: AtomicBool::new(false),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Closes active monitor WGC sessions when HDR was disabled or capture is idle.
    pub fn close_if_active(&self) {
        if self.has_sessions.load(Ordering::Acquire) {
            self.close();
        }
    }

    /// Evicts cached staging textures larger than `min_pixels` across active HDR monitor sessions.
    pub fn release_large_staging(&self, min_pixels: usize) {
        if !self.has_sessions.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut map) = self.entries.lock() {
            for entry in map.values_mut() {
                if let Some(ref mut sess) = entry.session {
                    sess.release_large_staging(min_pixels);
                }
            }
        }
    }

    /// Clears cached CPU readback keys across active HDR monitor sessions so reusing a caller
    /// `FrameBuf` allocation across capture paths can never alias stale pixels.
    pub fn invalidate_readback_cache(&self) {
        if !self.has_sessions.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut map) = self.entries.lock() {
            for entry in map.values_mut() {
                if let Some(ref mut sess) = entry.session {
                    sess.invalidate_readback_cache();
                }
            }
        }
    }

    /// Attempts HDR WGC capture into reusable `dst`. Returns `false` on SDR monitors or
    /// transient WGC errors so caller falls back to GDI.
    pub fn try_capture_hdr_region_into(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
        dst: &mut FrameBuf,
    ) -> bool {
        let Some(info) = probe_hdr_monitor_for_region(left, top, width, height) else {
            if self.has_sessions.load(Ordering::Acquire)
                && !ANY_HDR_CACHED.load(Ordering::Acquire)
                && !with_cached_hdr_topology(|t| t.any_hdr)
            {
                self.close();
            }
            return false;
        };
        let (Ok(rx), Ok(ry), Ok(rw), Ok(rh)) = (
            u32::try_from(left - info.rect.0),
            u32::try_from(top - info.rect.1),
            u32::try_from(width),
            u32::try_from(height),
        ) else {
            return false;
        };

        let Ok(mut map) = self.entries.lock() else {
            return false;
        };
        let entry = map
            .entry(info.hmonitor)
            .or_insert_with(|| WgcMonitorEntry {
                session: None,
                retry_after: None,
            });
        if entry.session.is_none() {
            if entry
                .retry_after
                .is_some_and(|until| Instant::now() < until)
            {
                return false;
            }
            match WgcHdrMonitorSession::try_open_monitor(info.hmonitor) {
                Some(sess) => {
                    entry.session = Some(sess);
                    entry.retry_after = None;
                    self.has_sessions.store(true, Ordering::Release);
                }
                None => {
                    entry.retry_after = Some(Instant::now() + WGC_RETRY_COOLDOWN);
                    return false;
                }
            }
        }

        let captured = entry
            .session
            .as_mut()
            .and_then(|s| s.capture_roi_into(rx, ry, rw, rh, info.sdr_white_nits, bgra, dst));
        if captured.is_some() {
            if map.len() > 1 {
                for (&other_hmon, other_entry) in map.iter_mut() {
                    if other_hmon != info.hmonitor
                        && let Some(ref mut other_sess) = other_entry.session
                    {
                        other_sess.invalidate_readback_cache();
                    }
                }
            }
            return true;
        }

        // Device reset or monitor disconnect: tear down and cool down so GDI takes over cleanly.
        if let Some(mut sess) = entry.session.take() {
            sess.close();
        }
        entry.retry_after = Some(Instant::now() + WGC_RETRY_COOLDOWN);
        self.has_sessions
            .store(map.values().any(|e| e.session.is_some()), Ordering::Release);
        false
    }

    /// Attempts HDR WGC capture if `(left, top, width, height)` sits wholly inside an active HDR
    /// monitor. Returns `None` on SDR monitors or transient WGC errors so caller falls back to GDI.
    pub fn try_capture_hdr_region(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        let fmt = if bgra {
            PixelFormat::Bgra8
        } else {
            PixelFormat::Bgr8
        };
        let mut out = FrameBuf::new_zeroed(0, 0, fmt);
        if self.try_capture_hdr_region_into(left, top, width, height, bgra, &mut out) {
            Some(out)
        } else {
            None
        }
    }

    pub fn close(&self) {
        self.has_sessions.store(false, Ordering::Release);
        if let Ok(mut map) = self.entries.lock() {
            for (_, mut entry) in map.drain() {
                if let Some(mut sess) = entry.session.take() {
                    sess.close();
                }
            }
        }
    }
}

impl Drop for WgcHdrManager {
    fn drop(&mut self) {
        self.close();
    }
}

/// Computes the `(rx, ry)` top-left offset of a `(client_w, client_h)` client rectangle inside a
/// WGC `CreateForWindow` texture of size `(tex_w, tex_h)`.
///
/// - Borderless Fullscreen: `tex == client` -> `(0, 0)`.
/// - Standard Win10/11 windowed frame (WGC captures DWM extended frame bounds, which strip
///   invisible outer resize margins while keeping symmetric left/right/bottom visible borders
///   and the top title bar): `rx = (tex_w - client_w) / 2`, `ry = (tex_h - client_h) - rx`.
pub fn compute_window_client_crop(
    tex_w: u32,
    tex_h: u32,
    client_w: u32,
    client_h: u32,
) -> Option<(u32, u32)> {
    if client_w == 0 || client_h == 0 || tex_w < client_w || tex_h < client_h {
        return None;
    }
    if tex_w == client_w && tex_h == client_h {
        return Some((0, 0));
    }
    let rx = (tex_w - client_w) / 2;
    let ry = (tex_h - client_h).saturating_sub(rx);
    if rx.checked_add(client_w)? <= tex_w && ry.checked_add(client_h)? <= tex_h {
        Some((rx, ry))
    } else {
        None
    }
}

/// Persistent free-threaded WGC capture session bound to a single `HWND` (`CreateForWindow`).
///
/// Captures strictly the target window's own surface — completely blind to topmost overlays
/// (`WS_EX_LAYERED` HUDs / M-Map route overlay even when set to `WDA_NONE` for OBS/ShadowPlay).
/// Supports both SDR (`B8G8R8A8UIntNormalized`) and HDR (`R16G16B16A16Float` + scRGB tonemap).
// Field order drops WGC session/pool/item before D3D11 textures/context/device.
pub struct WgcWindowSession {
    session: GraphicsCaptureSession,
    frame_pool: Direct3D11CaptureFramePool,
    _item: GraphicsCaptureItem,
    staging_slot: Option<StagingSlot>,
    winrt_device: IDirect3DDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    pixel_format: DirectXPixelFormat,
    dxgi_format: DXGI_FORMAT,
    is_hdr: bool,
    content_size: SizeInt32,
    opened_at: Instant,
    resize_wait_since: Option<Instant>,
    first_frame_ms: Option<u64>,
    last_error: Option<String>,
    latest_tex_dims: (u32, u32),
    frame_seq: u64,
    last_readback: Option<WindowReadbackKey>,
    has_frame: bool,
    closed: bool,
}

// SAFETY: All WinRT/D3D11 interfaces are initialized in MTA and exclusively accessed while
// holding the parent `Mutex` (single-owner serialized immediate context access).
unsafe impl Send for WgcWindowSession {}

impl WgcWindowSession {
    /// Opens a borderless (`SetIsBorderRequired(false)` required) per-window WGC session on `hwnd`,
    /// returning a concise diagnostic reason string on failure.
    pub fn try_open_window_detailed(hwnd: isize, is_hdr: bool) -> Result<Self, String> {
        if hwnd == 0 {
            return Err("hwnd_zero".to_owned());
        }
        if !is_wgc_supported() {
            return Err("wgc_unsupported".to_owned());
        }
        crate::capture::ensure_default_desktop();
        let raw_hwnd = HWND(hwnd as *mut c_void);
        // SAFETY: Read-only Win32 window state validation.
        if !unsafe { IsWindow(Some(raw_hwnd)).as_bool() } {
            return Err("hwnd_invalid".to_owned());
        }
        if unsafe { IsIconic(raw_hwnd).as_bool() } {
            return Err("hwnd_minimized".to_owned());
        }
        ensure_winrt_initialized();

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: Creating a standard hardware D3D11 device with BGRA support for WGC interop.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice({:#010X})", e.code().0 as u32))?;
        }
        let device = device.ok_or_else(|| "D3D11CreateDevice(null_device)".to_owned())?;
        let context = context.ok_or_else(|| "D3D11CreateDevice(null_context)".to_owned())?;
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| format!("cast_IDXGIDevice({:#010X})", e.code().0 as u32))?;
        if is_software_dxgi_device(&dxgi_device) {
            return Err("software_adapter_unsupported".to_owned());
        }
        // SAFETY: Wrapping valid `IDXGIDevice` into WinRT `IDirect3DDevice`.
        let inspectable = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .map_err(|e| format!("CreateDirect3D11Device({:#010X})", e.code().0 as u32))?
        };
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| format!("cast_IDirect3DDevice({:#010X})", e.code().0 as u32))?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| format!("IGraphicsCaptureItemInterop({:#010X})", e.code().0 as u32))?;
        // SAFETY: Creating per-window capture item for validated non-null `HWND`.
        let item: GraphicsCaptureItem = unsafe {
            interop
                .CreateForWindow(raw_hwnd)
                .map_err(|e| format!("CreateForWindow({:#010X})", e.code().0 as u32))?
        };
        let content_size = item
            .Size()
            .map_err(|e| format!("item_Size({:#010X})", e.code().0 as u32))?;
        if content_size.Width <= 0 || content_size.Height <= 0 {
            return Err(format!(
                "invalid_content_size({}x{})",
                content_size.Width, content_size.Height
            ));
        }

        let (pixel_format, dxgi_format) = if is_hdr {
            (
                DirectXPixelFormat::R16G16B16A16Float,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
            )
        } else {
            (
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            )
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            pixel_format,
            2,
            content_size,
        )
        .map_err(|e| format!("CreateFreeThreaded({:#010X})", e.code().0 as u32))?;
        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("CreateCaptureSession({:#010X})", e.code().0 as u32))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        // Require borderless WGC so we never display a yellow capture frame on legacy Windows 10.
        if let Err(e) = session.SetIsBorderRequired(false) {
            let _ = session.Close();
            let _ = frame_pool.Close();
            return Err(format!("SetIsBorderRequired({:#010X})", e.code().0 as u32));
        }
        if let Err(e) = session.StartCapture() {
            let _ = session.Close();
            let _ = frame_pool.Close();
            return Err(format!("StartCapture({:#010X})", e.code().0 as u32));
        }

        Ok(Self {
            session,
            frame_pool,
            _item: item,
            staging_slot: None,
            winrt_device,
            context,
            device,
            pixel_format,
            dxgi_format,
            is_hdr,
            content_size,
            opened_at: Instant::now(),
            resize_wait_since: None,
            first_frame_ms: None,
            last_error: None,
            latest_tex_dims: (0, 0),
            frame_seq: 0,
            last_readback: None,
            has_frame: false,
            closed: false,
        })
    }

    /// Opens a borderless (`SetIsBorderRequired(false)` required) per-window WGC session on `hwnd`.
    pub fn try_open_window(hwnd: isize, is_hdr: bool) -> Option<Self> {
        Self::try_open_window_detailed(hwnd, is_hdr).ok()
    }

    fn ensure_staging_slot(&mut self, width: u32, height: u32) -> Option<&StagingSlot> {
        let matches = self
            .staging_slot
            .as_ref()
            .is_some_and(|s| s.width == width && s.height == height);
        if !matches {
            self.staging_slot = None;
            self.staging_slot = create_staging_slot(&self.device, width, height, self.dxgi_format);
        }
        self.staging_slot.as_ref()
    }

    fn drain_latest_frame_for_client(&mut self, client_w: u32, client_h: u32) -> Result<bool, &'static str> {
        let mut newest = None;
        let mut resized_to: Option<SizeInt32> = None;
        while let Ok(frame) = self.frame_pool.TryGetNextFrame() {
            if let Ok(sz) = frame.ContentSize()
                && sz.Width > 0
                && sz.Height > 0
                && (sz.Width != self.content_size.Width || sz.Height != self.content_size.Height)
            {
                resized_to = Some(sz);
            }
            if let Some(prev) = newest.replace(frame) {
                let _ = prev.Close();
            }
        }

        let Some(frame) = newest else {
            return Ok(false);
        };

        let mut crop_err: Option<(u32, u32)> = None;
        let copy_res = (|| -> Result<(), &'static str> {
            let surface = frame.Surface().map_err(|_| "surface_failed")?;
            let access: IDirect3DDxgiInterfaceAccess =
                surface.cast().map_err(|_| "dxgi_access_failed")?;
            // SAFETY: Extracting `ID3D11Texture2D` backing the WGC frame surface.
            let src_tex: ID3D11Texture2D =
                unsafe { access.GetInterface().map_err(|_| "get_interface_failed")? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Querying texture descriptor on valid `ID3D11Texture2D`.
            unsafe { src_tex.GetDesc(&mut desc) };
            if desc.Format != self.dxgi_format || desc.Width == 0 || desc.Height == 0 {
                return Err("format_mismatch");
            }
            self.latest_tex_dims = (desc.Width, desc.Height);
            let Some((rx, ry)) = compute_window_client_crop(desc.Width, desc.Height, client_w, client_h) else {
                crop_err = Some((desc.Width, desc.Height));
                return Err("crop_mismatch");
            };
            let src_res: ID3D11Resource = src_tex.cast().map_err(|_| "cast_src_resource")?;
            self.ensure_staging_slot(client_w, client_h)
                .ok_or("staging_alloc_failed")?;
            let dst_res = &self.staging_slot.as_ref().ok_or("staging_alloc_failed")?.res;
            let src_box = D3D11_BOX {
                left: rx,
                top: ry,
                front: 0,
                right: rx + client_w,
                bottom: ry + client_h,
                back: 1,
            };
            // SAFETY: `src_box` is strictly inside `(desc.Width, desc.Height)` and matches staging `(client_w, client_h)`.
            unsafe {
                self.context
                    .CopySubresourceRegion(dst_res, 0, 0, 0, 0, &src_res, 0, Some(&src_box));
            }
            self.frame_seq = self.frame_seq.wrapping_add(1).max(1);
            self.has_frame = true;
            self.resize_wait_since = None;
            self.last_readback = None;
            Ok(())
        })();

        let _ = frame.Close();

        if let Some(new_sz) = resized_to {
            self.content_size = new_sz;
            let _ = self
                .frame_pool
                .Recreate(&self.winrt_device, self.pixel_format, 2, new_sz);
        }

        if let Some((tw, th)) = crop_err {
            self.last_error = Some(format!(
                "crop_mismatch(tex={tw}x{th},client={client_w}x{client_h})"
            ));
            return Err("crop_mismatch");
        }
        copy_res.map(|()| true)
    }

    /// Captures the `(client_w, client_h)` client region of the target window reusing `dst.data`,
    /// distinguishing initial DWM warm-up (`WarmingUp`) from real capture failures (`Failed`).
    pub fn capture_client_outcome_into(
        &mut self,
        client_w: u32,
        client_h: u32,
        sdr_white_nits: f32,
        bgra: bool,
        wait_first_frame: bool,
        dst: &mut FrameBuf,
    ) -> WgcWindowCaptureOutcome {
        if self.closed || client_w == 0 || client_h == 0 {
            self.last_readback = None;
            self.last_error = Some("session_closed_or_zero_size".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        }
        let mut got_new = match self.drain_latest_frame_for_client(client_w, client_h) {
            Ok(v) => v,
            Err("crop_mismatch") => {
                self.last_readback = None;
                let since = *self.resize_wait_since.get_or_insert_with(Instant::now);
                if since.elapsed() < WGC_WINDOW_WARMUP_TIMEOUT {
                    return WgcWindowCaptureOutcome::WarmingUp;
                }
                return WgcWindowCaptureOutcome::Failed;
            }
            Err(err_key) => {
                self.last_readback = None;
                if self.last_error.is_none() {
                    self.last_error = Some(err_key.to_owned());
                }
                return WgcWindowCaptureOutcome::Failed;
            }
        };
        if !self.has_frame && wait_first_frame {
            let deadline = Instant::now() + WGC_WINDOW_BLOCKING_WAIT;
            while !self.has_frame && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(3));
                match self.drain_latest_frame_for_client(client_w, client_h) {
                    Ok(v) => {
                        if v {
                            got_new = true;
                        }
                    }
                    Err("crop_mismatch") => {
                        let since = *self.resize_wait_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= WGC_WINDOW_WARMUP_TIMEOUT {
                            self.last_readback = None;
                            return WgcWindowCaptureOutcome::Failed;
                        }
                    }
                    Err(err_key) => {
                        self.last_readback = None;
                        if self.last_error.is_none() {
                            self.last_error = Some(err_key.to_owned());
                        }
                        return WgcWindowCaptureOutcome::Failed;
                    }
                }
            }
        }
        if !self.has_frame {
            self.last_readback = None;
            let elapsed = self.opened_at.elapsed();
            if elapsed < WGC_WINDOW_WARMUP_TIMEOUT {
                return WgcWindowCaptureOutcome::WarmingUp;
            }
            self.last_error = Some(format!("first_frame_timeout({}ms)", elapsed.as_millis()));
            return WgcWindowCaptureOutcome::Failed;
        }
        if self.first_frame_ms.is_none() {
            self.first_frame_ms = Some(self.opened_at.elapsed().as_millis() as u64);
        }

        let Some(stage_res) = self
            .staging_slot
            .as_ref()
            .filter(|s| s.width == client_w && s.height == client_h)
            .map(|s| s.res.clone())
        else {
            self.last_readback = None;
            let since = *self.resize_wait_since.get_or_insert_with(Instant::now);
            if since.elapsed() < WGC_WINDOW_WARMUP_TIMEOUT {
                return WgcWindowCaptureOutcome::WarmingUp;
            }
            self.last_error = Some("staging_size_mismatch".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        };
        self.resize_wait_since = None;

        let want_fmt = if bgra {
            PixelFormat::Bgra8
        } else {
            PixelFormat::Bgr8
        };
        let want_stride = (client_w as usize).saturating_mul(want_fmt.channels());
        let want_len = want_stride.saturating_mul(client_h as usize);
        let readback_key = WindowReadbackKey {
            frame_seq: self.frame_seq,
            cw: client_w,
            ch: client_h,
            nits_bits: sdr_white_nits.to_bits(),
            bgra,
            dst_ptr: dst.data.as_ptr() as usize,
        };
        if !got_new
            && self.frame_seq != 0
            && self.last_readback == Some(readback_key)
            && dst.width == client_w
            && dst.height == client_h
            && dst.format == want_fmt
            && dst.stride == want_stride
            && dst.data.len() == want_len
        {
            let reused = std::mem::replace(dst, FrameBuf::new_zeroed(0, 0, want_fmt));
            self.last_error = None;
            return WgcWindowCaptureOutcome::Frame(reused);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Mapping staging texture for synchronous CPU readback.
        if let Err(e) = unsafe {
            self.context
                .Map(&stage_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        } {
            self.last_readback = None;
            self.last_error = Some(format!("Map({:#010X})", e.code().0 as u32));
            return WgcWindowCaptureOutcome::Failed;
        }
        let _unmap_guard = MappedTextureGuard {
            context: &self.context,
            resource: &stage_res,
        };

        if mapped.pData.is_null() {
            self.last_readback = None;
            self.last_error = Some("mapped_null_ptr".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        }
        let row_pitch = mapped.RowPitch as usize;
        let bytes_per_px = if self.is_hdr { 8usize } else { 4usize };
        let Some(min_row_bytes) = (client_w as usize).checked_mul(bytes_per_px) else {
            self.last_readback = None;
            self.last_error = Some("row_bytes_overflow".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        };
        if row_pitch < min_row_bytes {
            self.last_readback = None;
            self.last_error = Some("row_pitch_too_small".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        }
        let Some(total_src_bytes) = (client_h as usize)
            .saturating_sub(1)
            .checked_mul(row_pitch)
            .and_then(|v| v.checked_add(min_row_bytes))
        else {
            self.last_readback = None;
            self.last_error = Some("src_bytes_overflow".to_owned());
            return WgcWindowCaptureOutcome::Failed;
        };
        // SAFETY: `mapped.pData` points to at least `total_src_bytes` readable staging bytes.
        let src_bytes =
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_src_bytes) };

        let mut work = FrameBuf {
            width: 0,
            height: 0,
            stride: 0,
            format: want_fmt,
            data: std::mem::take(&mut dst.data),
        };
        if let Err(err_msg) = write_bgra_or_bgr_from_mapped(
            src_bytes,
            client_w,
            client_h,
            row_pitch,
            self.is_hdr,
            sdr_white_nits,
            bgra,
            &mut work,
        ) {
            dst.data = work.data;
            self.last_readback = None;
            self.last_error = Some(err_msg.to_owned());
            return WgcWindowCaptureOutcome::Failed;
        }
        self.last_readback = Some(WindowReadbackKey {
            frame_seq: self.frame_seq,
            cw: client_w,
            ch: client_h,
            nits_bits: sdr_white_nits.to_bits(),
            bgra,
            dst_ptr: work.data.as_ptr() as usize,
        });
        self.last_error = None;
        WgcWindowCaptureOutcome::Frame(work)
    }

    /// Captures the `(client_w, client_h)` client region of the target window, distinguishing
    /// non-destructive initial DWM warm-up (`WarmingUp`) from real capture failures (`Failed`).
    pub fn capture_client_outcome(
        &mut self,
        client_w: u32,
        client_h: u32,
        sdr_white_nits: f32,
        bgra: bool,
        wait_first_frame: bool,
    ) -> WgcWindowCaptureOutcome {
        let mut scratch = FrameBuf::new_zeroed(
            0,
            0,
            if bgra {
                PixelFormat::Bgra8
            } else {
                PixelFormat::Bgr8
            },
        );
        self.capture_client_outcome_into(
            client_w,
            client_h,
            sdr_white_nits,
            bgra,
            wait_first_frame,
            &mut scratch,
        )
    }

    /// Captures the `(client_w, client_h)` client region synchronously (waits briefly for frame 1).
    pub fn capture_client(
        &mut self,
        client_w: u32,
        client_h: u32,
        sdr_white_nits: f32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        match self.capture_client_outcome(client_w, client_h, sdr_white_nits, bgra, true) {
            WgcWindowCaptureOutcome::Frame(f) => Some(f),
            WgcWindowCaptureOutcome::WarmingUp | WgcWindowCaptureOutcome::Failed => None,
        }
    }

    pub fn invalidate_readback_cache(&mut self) {
        self.last_readback = None;
    }

    fn release_large_staging(&mut self, min_pixels: usize) {
        if let Some(ref slot) = self.staging_slot
            && (slot.width as usize).saturating_mul(slot.height as usize) > min_pixels
        {
            self.staging_slot = None;
            self.has_frame = false;
            self.frame_seq = 0;
            self.resize_wait_since = None;
            self.last_readback = None;
        }
    }

    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.has_frame = false;
        self.resize_wait_since = None;
        self.frame_seq = 0;
        self.last_readback = None;
        self.staging_slot = None;
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

impl Drop for WgcWindowSession {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WgcWindowStatusKey {
    Idle,
    WarmingUp { is_hdr: bool },
    Active { cw: u32, ch: u32, is_hdr: bool, first_ms: u64 },
    OpenFailed(String),
    CaptureFailed(String),
}

struct WgcWindowSlot {
    key: Option<(isize, bool)>,
    session: Option<WgcWindowSession>,
    retry_after: Option<Instant>,
    last_status: String,
    last_status_key: WgcWindowStatusKey,
}

/// Manages a single on-demand borderless WGC window capture session (used for overlay-free M-Map
/// capture when the user enables OBS/ShadowPlay `capture_visible` on the M-Map route overlay).
pub struct WgcWindowManager {
    active: AtomicBool,
    status_gen: AtomicU64,
    slot: Mutex<WgcWindowSlot>,
}

impl Default for WgcWindowManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WgcWindowManager {
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            status_gen: AtomicU64::new(1),
            slot: Mutex::new(WgcWindowSlot {
                key: None,
                session: None,
                retry_after: None,
                last_status: "idle".to_owned(),
                last_status_key: WgcWindowStatusKey::Idle,
            }),
        }
    }

    fn set_status_if_changed(
        &self,
        slot: &mut WgcWindowSlot,
        key: WgcWindowStatusKey,
        make_text: impl FnOnce(&WgcWindowStatusKey) -> String,
    ) {
        if slot.last_status_key != key {
            slot.last_status = make_text(&key);
            slot.last_status_key = key;
            let prev = self.status_gen.fetch_add(1, Ordering::AcqRel);
            if prev == u64::MAX {
                let _ = self
                    .status_gen
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }

    /// Lock-free generation counter bumped whenever [`Self::status_summary`] changes.
    pub fn status_gen(&self) -> u64 {
        self.status_gen.load(Ordering::Acquire)
    }

    /// Evicts a large staging texture on the active window session while leaving it open.
    pub fn release_large_staging(&self, min_pixels: usize) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut slot) = self.slot.lock()
            && let Some(ref mut sess) = slot.session
        {
            sess.release_large_staging(min_pixels);
        }
    }

    /// Clears the cached CPU readback key on the active window session so reusing a caller
    /// `FrameBuf` allocation across capture paths can never alias stale pixels.
    pub fn invalidate_readback_cache(&self) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut slot) = self.slot.lock()
            && let Some(ref mut sess) = slot.session
        {
            sess.invalidate_readback_cache();
        }
    }

    /// Returns a human-readable diagnostic status string for the per-window WGC capture session.
    pub fn status_summary(&self) -> String {
        self.slot
            .lock()
            .map(|s| s.last_status.clone())
            .unwrap_or_else(|_| "lock_poisoned".to_owned())
    }

    /// Non-blocking per-tick window capture reusing `dst.data`.
    #[allow(clippy::too_many_arguments)]
    pub fn try_capture_window_client_outcome_into(
        &self,
        hwnd: isize,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
        dst: &mut FrameBuf,
    ) -> WgcWindowCaptureOutcome {
        if hwnd == 0 || width <= 0 || height <= 0 {
            return WgcWindowCaptureOutcome::Failed;
        }
        let (Ok(cw), Ok(ch)) = (u32::try_from(width), u32::try_from(height)) else {
            return WgcWindowCaptureOutcome::Failed;
        };
        let hdr_info = probe_hdr_monitor_for_region(left, top, width, height);
        let is_hdr = hdr_info.is_some();
        let sdr_white_nits = hdr_info.map_or(DEFAULT_SDR_WHITE_LEVEL_NITS, |m| m.sdr_white_nits);
        let want_key = (hwnd, is_hdr);

        let Ok(mut slot) = self.slot.lock() else {
            return WgcWindowCaptureOutcome::Failed;
        };
        if slot.key != Some(want_key) {
            if let Some(mut old) = slot.session.take() {
                old.close();
            }
            self.active.store(false, Ordering::Release);
            slot.key = Some(want_key);
            slot.retry_after = None;
        }
        if slot.session.is_none() {
            if slot
                .retry_after
                .is_some_and(|until| Instant::now() < until)
            {
                return WgcWindowCaptureOutcome::Failed;
            }
            match WgcWindowSession::try_open_window_detailed(hwnd, is_hdr) {
                Ok(sess) => {
                    slot.session = Some(sess);
                    slot.retry_after = None;
                    self.set_status_if_changed(
                        &mut slot,
                        WgcWindowStatusKey::WarmingUp { is_hdr },
                        |_| format!("warming_up(hdr={is_hdr})"),
                    );
                    self.active.store(true, Ordering::Release);
                }
                Err(reason) => {
                    self.set_status_if_changed(
                        &mut slot,
                        WgcWindowStatusKey::OpenFailed(reason),
                        |k| match k {
                            WgcWindowStatusKey::OpenFailed(r) => format!("open_failed:{r}"),
                            _ => unreachable!(),
                        },
                    );
                    slot.retry_after = Some(Instant::now() + WGC_RETRY_COOLDOWN);
                    return WgcWindowCaptureOutcome::Failed;
                }
            }
        }

        let (outcome, first_ms, err_opt) = match slot.session.as_mut() {
            Some(sess) => {
                let out =
                    sess.capture_client_outcome_into(cw, ch, sdr_white_nits, bgra, false, dst);
                (out, sess.first_frame_ms, sess.last_error.clone())
            }
            None => (WgcWindowCaptureOutcome::Failed, None, Some("missing_session".to_owned())),
        };
        match outcome {
            WgcWindowCaptureOutcome::Frame(frame) => {
                let ff = first_ms.unwrap_or(0);
                self.set_status_if_changed(
                    &mut slot,
                    WgcWindowStatusKey::Active {
                        cw,
                        ch,
                        is_hdr,
                        first_ms: ff,
                    },
                    |_| format!("active({cw}x{ch},hdr={is_hdr},first_frame={ff}ms)"),
                );
                WgcWindowCaptureOutcome::Frame(frame)
            }
            WgcWindowCaptureOutcome::WarmingUp => {
                // Keep `slot.session` open while DWM delivers frame 1 (~120-260 ms on Win11).
                self.set_status_if_changed(
                    &mut slot,
                    WgcWindowStatusKey::WarmingUp { is_hdr },
                    |_| format!("warming_up(hdr={is_hdr})"),
                );
                WgcWindowCaptureOutcome::WarmingUp
            }
            WgcWindowCaptureOutcome::Failed => {
                if let Some(mut sess) = slot.session.take() {
                    sess.close();
                }
                self.active.store(false, Ordering::Release);
                slot.retry_after = Some(Instant::now() + WGC_RETRY_COOLDOWN);
                let err_str = err_opt.unwrap_or_else(|| "unknown".to_owned());
                self.set_status_if_changed(
                    &mut slot,
                    WgcWindowStatusKey::CaptureFailed(err_str),
                    |k| match k {
                        WgcWindowStatusKey::CaptureFailed(e) => format!("capture_failed:{e}"),
                        _ => unreachable!(),
                    },
                );
                WgcWindowCaptureOutcome::Failed
            }
        }
    }

    /// Non-blocking per-tick window capture: opens a borderless `CreateForWindow` session and keeps
    /// it alive while DWM delivers frame 1 (`WarmingUp`, up to `WGC_WINDOW_WARMUP_TIMEOUT`), so
    /// 60 Hz loops never stall or thrash on cold start.
    pub fn try_capture_window_client_outcome(
        &self,
        hwnd: isize,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
    ) -> WgcWindowCaptureOutcome {
        let mut scratch = FrameBuf::new_zeroed(
            0,
            0,
            if bgra {
                PixelFormat::Bgra8
            } else {
                PixelFormat::Bgr8
            },
        );
        self.try_capture_window_client_outcome_into(
            hwnd,
            left,
            top,
            width,
            height,
            bgra,
            &mut scratch,
        )
    }

    /// Captures `(width, height)` client pixels directly from `hwnd` (excluding all topmost
    /// overlays). Returns `None` while warming up or when borderless WGC is unavailable.
    pub fn try_capture_window_client(
        &self,
        hwnd: isize,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        match self.try_capture_window_client_outcome(hwnd, left, top, width, height, bgra) {
            WgcWindowCaptureOutcome::Frame(f) => Some(f),
            WgcWindowCaptureOutcome::WarmingUp | WgcWindowCaptureOutcome::Failed => None,
        }
    }

    pub fn close_if_active(&self) {
        self.close();
    }

    pub fn close(&self) {
        if !self.active.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut slot) = self.slot.lock() {
            if let Some(mut sess) = slot.session.take() {
                sess.close();
            }
            slot.key = None;
            slot.retry_after = None;
            self.set_status_if_changed(&mut slot, WgcWindowStatusKey::Idle, |_| "idle".to_owned());
        }
    }
}

impl Drop for WgcWindowManager {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_hdr_info_region_containment_handles_bounds_and_overflow() {
        let mon = MonitorHdrInfo {
            hmonitor: 1,
            rect: (1920, 0, 2560, 1440),
            is_hdr: true,
            sdr_white_nits: 240.0,
        };
        assert!(mon.contains_region(1920, 0, 2560, 1440));
        assert!(mon.contains_region(2000, 100, 218, 218));
        assert!(!mon.contains_region(1919, 0, 100, 100));
        assert!(!mon.contains_region(1920, 0, 2561, 1440));
        assert!(!mon.contains_region(1920, 0, 0, 100));
        assert!(!mon.contains_region(i32::MAX, 0, 10, 10));
    }

    #[test]
    fn enumerate_monitors_hdr_info_live_smoke_returns_valid_geometry_and_nits() {
        let monitors = enumerate_monitors_hdr_info();
        for m in &monitors {
            assert_ne!(m.hmonitor, 0);
            assert!(m.rect.2 > 0 && m.rect.3 > 0);
            assert!(
                m.sdr_white_nits.is_finite()
                    && (80.0..=1000.0).contains(&m.sdr_white_nits),
                "unexpected sdr_white_nits={}",
                m.sdr_white_nits
            );
        }
    }

    #[test]
    fn wgc_rgba16f_monitor_session_live_roundtrip_when_supported() {
        if !is_wgc_supported() {
            return;
        }
        let monitors = enumerate_monitors_hdr_info();
        let Some(mon) = monitors.first().copied() else {
            return;
        };
        let Some(mut sess) = WgcHdrMonitorSession::try_open_monitor(mon.hmonitor) else {
            // Headless / CI / RDP desktop without DWM hardware WGC: skip gracefully.
            return;
        };
        let rw = (mon.rect.2 as u32).min(128);
        let rh = (mon.rect.3 as u32).min(96);
        let bgra = sess.capture_roi(0, 0, rw, rh, mon.sdr_white_nits, true);
        let bgr = sess.capture_roi(0, 0, rw, rh, mon.sdr_white_nits, false);
        sess.close();
        if let Some(f) = bgra {
            assert_eq!((f.width, f.height, f.format), (rw, rh, PixelFormat::Bgra8));
            assert_eq!(f.data.len(), (rw * rh * 4) as usize);
            assert!(f.data.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        }
        if let Some(f) = bgr {
            assert_eq!((f.width, f.height, f.format), (rw, rh, PixelFormat::Bgr8));
            assert_eq!(f.data.len(), (rw * rh * 3) as usize);
        }
    }

    #[test]
    fn hdr_topology_ttl_and_async_refresh_do_not_block_capture_caller() {
        assert_eq!(HDR_TOPOLOGY_TTL, Duration::from_secs(15));
        let cache = HDR_TOPOLOGY_CACHE.get_or_init(|| Mutex::new(None));
        {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut monitors = HashMap::new();
            monitors.insert(
                42,
                MonitorHdrInfo {
                    hmonitor: 42,
                    rect: (0, 0, 1920, 1080),
                    is_hdr: false,
                    sdr_white_nits: 240.0,
                },
            );
            // Simulate an expired entry (older than 15s) to verify non-blocking serve-stale-while-revalidate.
            *guard = Some(CachedHdrTopology {
                last_refresh: Instant::now()
                    .checked_sub(Duration::from_secs(30))
                    .unwrap_or_else(Instant::now),
                monitors,
                any_hdr: false,
            });
        }
        let saw_cached = with_cached_hdr_topology(|topo| topo.monitors.contains_key(&42));
        assert!(saw_cached, "expired topology must return cached entry immediately while refreshing in background");
        // Wait briefly for the spawned refresh thread to finish cleanly.
        for _ in 0..100 {
            if !HDR_REFRESH_IN_FLIGHT.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn window_client_crop_handles_borderless_windowed_and_invalid_sizes() {
        // Borderless fullscreen: exact texture match -> (0, 0).
        assert_eq!(compute_window_client_crop(2560, 1440, 2560, 1440), Some((0, 0)));
        assert_eq!(compute_window_client_crop(1920, 1080, 1920, 1080), Some((0, 0)));

        // Windows 11 windowed DWM extended frame bounds (1px left/right/bottom border + titlebar).
        assert_eq!(compute_window_client_crop(1922, 1112, 1920, 1080), Some((1, 31)));
        assert_eq!(compute_window_client_crop(1922, 1126, 1920, 1080), Some((1, 45)));

        // Custom frame with zero side borders + 32px top bar.
        assert_eq!(compute_window_client_crop(1920, 1112, 1920, 1080), Some((0, 32)));

        // Invalid / undersized frames rejected cleanly.
        assert_eq!(compute_window_client_crop(1919, 1080, 1920, 1080), None);
        assert_eq!(compute_window_client_crop(1920, 1079, 1920, 1080), None);
        assert_eq!(compute_window_client_crop(1920, 1080, 0, 1080), None);
        assert_eq!(compute_window_client_crop(1920, 1080, 1920, 0), None);
    }

    #[test]
    fn wgc_window_manager_rejects_invalid_hwnd_and_closes_cleanly() {
        let mgr = WgcWindowManager::new();
        assert_eq!(mgr.status_summary(), "idle");
        assert!(matches!(
            mgr.try_capture_window_client_outcome(0, 0, 0, 1920, 1080, false),
            WgcWindowCaptureOutcome::Failed
        ));
        assert!(mgr.try_capture_window_client(1, 0, 0, 0, 1080, false).is_none());
        assert!(mgr.try_capture_window_client(1, 0, 0, 1920, -10, true).is_none());
        // Invalid non-zero HWND records a structured open failure reason without panicking.
        assert!(matches!(
            mgr.try_capture_window_client_outcome(-1, 0, 0, 1920, 1080, false),
            WgcWindowCaptureOutcome::Failed
        ));
        let st = mgr.status_summary();
        assert!(
            st.starts_with("open_failed:"),
            "expected structured open_failed status, got: {st}"
        );
        // Closing when idle is an atomic no-op and safe to call repeatedly.
        mgr.close();
        mgr.close();
    }

    #[test]
    fn software_adapter_flag_helper_detects_warp_and_accepts_hardware() {
        let sw_flag = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        assert!(!is_software_adapter_flags(0));
        assert!(is_software_adapter_flags(sw_flag));
        assert!(is_software_adapter_flags(sw_flag | 1));
    }

    #[test]
    fn scoped_worker_thread_wgc_probe_keeps_process_mta_anchored() {
        let first = std::thread::spawn(is_wgc_supported)
            .join()
            .expect("first worker thread panicked");
        let second = std::thread::spawn(is_wgc_supported)
            .join()
            .expect("second worker thread panicked");
        assert_eq!(first, second);
    }

    #[test]
    fn wgc_managers_invalidate_readback_cache_is_safe_when_idle() {
        let hdr_mgr = WgcHdrManager::new();
        hdr_mgr.invalidate_readback_cache();
        let win_mgr = WgcWindowManager::new();
        win_mgr.invalidate_readback_cache();
    }
}
