//! Minimal zero-dependency Win32 Common Dialogs (`GetOpenFileNameW` / `GetSaveFileNameW`)
//! for importing and exporting `.json` / `.ghroute.json` files from the pure-Rust World Map.
//! Guarded so headless/virtual-desktop automated tests never block on OS modal dialogs.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

struct DialogGuard;

impl DialogGuard {
    fn acquire() -> Option<Self> {
        DIALOG_OPEN
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for DialogGuard {
    fn drop(&mut self) {
        DIALOG_OPEN.store(false, Ordering::Release);
    }
}

/// Strips path separators, traversal sequences, drive colons, wildcards, control characters,
/// alternating whitespace/dot suffixes, and all 24 Windows reserved device names from a suggested
/// filename passed to `GetSaveFileNameW`.
pub fn sanitize_default_filename(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if cleaned.len() >= 96 {
            break;
        }
        if ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
        {
            continue;
        }
        cleaned.push(ch);
    }
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() || trimmed.contains("..") {
        return "route.ghroute.json".to_owned();
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(|c: char| c.is_whitespace());
    if is_windows_reserved_device_stem(stem) {
        return "route.ghroute.json".to_owned();
    }
    trimmed.to_owned()
}

fn is_windows_reserved_device_stem(stem: &str) -> bool {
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

const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_EXPLORER: u32 = 0x0008_0000;

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: *mut c_void,
    h_instance: *mut c_void,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: *mut c_void,
    lp_template_name: *const u16,
    pv_reserved: *mut c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

#[link(name = "comdlg32")]
unsafe extern "system" {
    fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
}

#[link(name = "user32")]
unsafe extern "system" {
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

struct ComStaGuard {
    should_uninit: bool,
}

impl ComStaGuard {
    /// Initializes COM STA for Common File Dialogs. Returns `None` if the calling thread is
    /// already initialized as MTA (`RPC_E_CHANGED_MODE`) or initialization failed.
    fn acquire() -> Option<Self> {
        let hr = unsafe {
            CoInitializeEx(
                std::ptr::null_mut(),
                COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
            )
        };
        if hr == S_OK || hr == S_FALSE {
            Some(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE || hr < 0 {
            None
        } else {
            Some(Self { should_uninit: false })
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Only passes `hwnd_owner` to modal Common Dialogs when it is a live window owned by the
/// calling thread, preventing cross-thread modal deadlock and stale-HWND TOCTOU bugs.
fn sanitize_same_thread_owner(hwnd_owner: Option<isize>) -> *mut c_void {
    let Some(raw) = hwnd_owner.filter(|&h| h != 0) else {
        return std::ptr::null_mut();
    };
    let hwnd = raw as *mut c_void;
    unsafe {
        if IsWindow(hwnd) == 0 {
            return std::ptr::null_mut();
        }
        let owner_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        if owner_tid != 0 && owner_tid == GetCurrentThreadId() {
            hwnd
        } else {
            std::ptr::null_mut()
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn route_filter_wide() -> Vec<u16> {
    "Route JSON (*.ghroute.json; *.json)\0*.ghroute.json;*.json\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect()
}

fn parse_multi_select_buffer(buf: &[u16]) -> Vec<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let Some(rel_end) = buf[start..].iter().position(|&c| c == 0) else {
            break;
        };
        if rel_end == 0 {
            break;
        }
        parts.push(String::from_utf16_lossy(&buf[start..start + rel_end]));
        start += rel_end + 1;
    }
    if parts.is_empty() {
        return Vec::new();
    }
    if parts.len() == 1 {
        return vec![PathBuf::from(&parts[0])];
    }
    let dir = PathBuf::from(&parts[0]);
    parts[1..].iter().map(|name| dir.join(name)).collect()
}

fn is_sandboxed() -> bool {
    crate::virtual_desktop::active().is_some() || crate::runtime::is_desktop_sandbox_env()
}

/// Opens a native multi-select file picker for `.json` / `.ghroute.json` route files.
/// Returns `None` when cancelled, another dialog is already open, or inside headless/virtual-desktop runs.
pub fn open_route_json_files_dialog(title: &str, hwnd_owner: Option<isize>) -> Option<Vec<PathBuf>> {
    if is_sandboxed() {
        return None;
    }
    let _guard = DialogGuard::acquire()?;
    let _com = ComStaGuard::acquire()?;
    let filter = route_filter_wide();
    let title_w = wide_nul(title);
    let mut buf = vec![0u16; 32_768];
    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: sanitize_same_thread_owner(hwnd_owner),
        h_instance: std::ptr::null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: buf.as_mut_ptr(),
        n_max_file: buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title_w.as_ptr(),
        flags: OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: std::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: std::ptr::null_mut(),
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let paths = parse_multi_select_buffer(&buf);
    (!paths.is_empty()).then_some(paths)
}

/// Opens a native Save dialog for exporting a `.ghroute.json` file.
/// Returns `None` when cancelled, another dialog is already open, or inside headless/virtual-desktop runs.
pub fn save_route_json_dialog(
    default_filename: &str,
    title: &str,
    hwnd_owner: Option<isize>,
) -> Option<PathBuf> {
    if is_sandboxed() {
        return None;
    }
    let _guard = DialogGuard::acquire()?;
    let _com = ComStaGuard::acquire()?;
    let safe_name = sanitize_default_filename(default_filename);
    let filter = route_filter_wide();
    let title_w = wide_nul(title);
    let def_ext = wide_nul("json");
    let mut buf = vec![0u16; 4_096];
    for (i, ch) in safe_name.encode_utf16().take(buf.len() - 1).enumerate() {
        buf[i] = ch;
    }
    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: sanitize_same_thread_owner(hwnd_owner),
        h_instance: std::ptr::null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: std::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: buf.as_mut_ptr(),
        n_max_file: buf.len() as u32,
        lpstr_file_title: std::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: std::ptr::null(),
        lpstr_title: title_w.as_ptr(),
        flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: def_ext.as_ptr(),
        l_cust_data: 0,
        lpfn_hook: std::ptr::null_mut(),
        lp_template_name: std::ptr::null(),
        pv_reserved: std::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };
    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    (!s.trim().is_empty()).then(|| PathBuf::from(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_multi_select_single_and_multiple_paths() {
        let single = "C:\\Routes\\a.ghroute.json\0\0"
            .encode_utf16()
            .collect::<Vec<_>>();
        assert_eq!(
            parse_multi_select_buffer(&single),
            vec![PathBuf::from("C:\\Routes\\a.ghroute.json")]
        );
        let multi = "C:\\Routes\0a.json\0b.ghroute.json\0\0"
            .encode_utf16()
            .collect::<Vec<_>>();
        assert_eq!(
            parse_multi_select_buffer(&multi),
            vec![
                PathBuf::from("C:\\Routes\\a.json"),
                PathBuf::from("C:\\Routes\\b.ghroute.json"),
            ]
        );
    }

    #[test]
    fn sanitize_default_filename_strips_traversal_and_reserved() {
        assert_eq!(sanitize_default_filename("..\\evil/a:b*?.json"), "evilab.json");
        assert_eq!(sanitize_default_filename("CON"), "route.ghroute.json");
        assert_eq!(sanitize_default_filename("COM1.ghroute.json"), "route.ghroute.json");
        assert_eq!(sanitize_default_filename("lpt9 .json"), "route.ghroute.json");
        assert_eq!(sanitize_default_filename("CONIN$.json"), "route.ghroute.json");
        assert_eq!(sanitize_default_filename("CONOUT$"), "route.ghroute.json");
        assert_eq!(sanitize_default_filename(" . . "), "route.ghroute.json");
        assert_eq!(sanitize_default_filename("foo. . "), "foo");
        assert_eq!(sanitize_default_filename("   "), "route.ghroute.json");
        assert_eq!(
            sanitize_default_filename("Liyue Chests.ghroute.json"),
            "Liyue Chests.ghroute.json"
        );
    }

    #[test]
    fn sanitize_same_thread_owner_rejects_null_and_invalid() {
        assert!(sanitize_same_thread_owner(None).is_null());
        assert!(sanitize_same_thread_owner(Some(0)).is_null());
        assert!(sanitize_same_thread_owner(Some(0x7FFF_1234)).is_null());
    }
}
