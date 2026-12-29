//! UIPI elevation checks, HoYoPlay registry lookup, borderless launch, and
//! `SetWindowDisplayAffinity` helpers (`src/game_settings.py`).

use crate::authenticode::{AuthenticodeStatus, verify_authenticode_file_handle};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::io::Read;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED, ERROR_MORE_DATA,
    ERROR_NO_MORE_ITEMS, GetLastError, HANDLE, HWND, VARIANT_BOOL,
};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY,
    TokenElevation, TokenPrimary,
};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
    DISPATCH_PROPERTYPUT, DISPPARAMS, IDispatch, IServiceProvider,
};
use windows::Win32::System::Ole::DISPID_PROPERTYPUT;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_BINARY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    CreateProcessWithTokenW, GetCurrentProcess, INFINITE, LOGON_WITH_PROFILE, OpenProcess,
    OpenProcessToken, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_MITIGATION_POLICY,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, ProcessRedirectionTrustPolicy,
    STARTUPINFOW, SetProcessMitigationPolicy, WaitForSingleObject,
};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I2, VT_I4,
    VT_UI4, VariantClear,
};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellView, IShellWindows,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteW,
    ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetShellWindow, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowThreadProcessId,
    IsWindow, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNORMAL, SetWindowDisplayAffinity,
    WINDOW_DISPLAY_AFFINITY,
};
use windows::core::{BSTR, GUID, HRESULT, Interface, PCWSTR, PWSTR, w};

pub use gh_core::ui_layout::{
    AspectLabel, HdrClippingReport, UiLayout, build_borderless_launch_args, compute_ui_layout,
    detect_hdr_clipping,
};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// `CreateProcessWithTokenW` implicitly enables `CREATE_NEW_CONSOLE`,
/// `CREATE_NEW_PROCESS_GROUP`, and `CREATE_DEFAULT_ERROR_MODE`; combining
/// `DETACHED_PROCESS` with `CREATE_NEW_CONSOLE` is illegal and fails with
/// `ERROR_INVALID_PARAMETER` (`0x80070057`).
const TOKEN_SPAWN_CREATION_FLAGS: PROCESS_CREATION_FLAGS =
    PROCESS_CREATION_FLAGS(CREATE_NEW_PROCESS_GROUP);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SCHTASKS_TIMEOUT: Duration = Duration::from_secs(3);
const SHELL_LAUNCH_LOCK_HOLD: Duration = Duration::from_secs(15);
const MAX_HKCU_STRING_BYTES: u32 = 32 * 1024;
const MAX_PLUGIN_SCAN_DEPTH: usize = 3;
const MAX_PLUGIN_DLL_LOCKS: usize = 256;
const MAX_GENERAL_DATA_BYTES: usize = 512 * 1024;
const MAX_GENERAL_DATA_ENUM_VALUES: u32 = 512;
const MAX_INPUT_DATA_BYTES: usize = 64 * 1024;
const MAX_OVERRIDE_CONTROLLER_ENTRIES: usize = 64;
const MAX_OVERRIDE_XML_BYTES: usize = 64 * 1024;
const MAX_ACTION_ELEMENT_MAPS: usize = 256;
const REWIRED_ACTION_ID_MAP: i32 = 2;
const GENSHIN_DEFAULT_GAMMA: f32 = 2.2;
const GENSHIN_GAMMA_MIN: f32 = 0.5;
const GENSHIN_GAMMA_MAX: f32 = 4.0;
const GENSHIN_GAMMA_NON_DEFAULT_EPS: f32 = 0.08;

/// Ordered HKCU registry subkeys holding Genshin Impact Unity PlayerPrefs (`GENERAL_DATA*`).
pub const GENSHIN_PREFS_REGISTRY_SUBKEYS: &[&str] = &[
    r"Software\Cognosphere\Genshin Impact",
    r"Software\miHoYo\Genshin Impact",
    r"Software\miHoYo\原神",
];

/// Ordered HoYoPlay HKCU registry subkeys and candidate executable names (`src/game_settings.py`).
pub const HOYOPLAY_REGISTRY_CANDIDATES: &[(&str, &[&str])] = &[
    (
        r"Software\Cognosphere\HYP\1_0\hk4e_global",
        &["GenshinImpact.exe", "YuanShen.exe"],
    ),
    (
        r"Software\Cognosphere\HYP\1_0\hk4e_cn",
        &["YuanShen.exe", "GenshinImpact.exe"],
    ),
    (
        r"Software\miHoYo\HYP\1_0\hk4e_cn",
        &["YuanShen.exe", "GenshinImpact.exe"],
    ),
];

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid owned Win32 kernel handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

struct HkeyGuard(HKEY);

impl Drop for HkeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid opened Win32 registry key handle.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
            self.0 = HKEY::default();
        }
    }
}

/// UIPI elevation comparison between the helper process and target game window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UipiStatus {
    pub self_elevated: bool,
    pub game_elevated: Option<bool>,
    pub uipi_blocked: bool,
    pub needs_elevation: bool,
    pub mismatch: bool,
    pub reason: String,
}

/// Borderless launch command & spawn outcome (`src/game_settings.py`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderlessLaunchResult {
    pub ok: bool,
    pub dry_run: bool,
    pub exe_path: Option<String>,
    pub cmd: Vec<String>,
    pub pid: Option<u32>,
    pub error: Option<String>,
}

fn is_access_denied_error(err: &windows::core::Error) -> bool {
    // SAFETY: `GetLastError` is safe to call from any thread.
    let last = unsafe { GetLastError() };
    err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) || last == ERROR_ACCESS_DENIED
}

fn query_token_elevated(h_process: HANDLE) -> Result<bool, windows::core::Error> {
    let mut h_token = HANDLE::default();
    // SAFETY: `h_process` is a valid process handle and `h_token` is initialized on success.
    unsafe { OpenProcessToken(h_process, TOKEN_QUERY, &mut h_token)? };
    let _token_guard = HandleGuard(h_token);

    let mut elev = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    // SAFETY: `elev` buffer matches `size_of::<TOKEN_ELEVATION>()` for `TokenElevation`.
    unsafe {
        GetTokenInformation(
            h_token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )?;
    }
    Ok(elev.TokenIsElevated != 0)
}

/// Returns `true` if the current helper process holds an elevated Administrator token.
pub fn is_process_elevated() -> bool {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not need closing.
    let current = unsafe { GetCurrentProcess() };
    query_token_elevated(current).unwrap_or(false)
}

/// Probes whether the process owning `hwnd` is elevated.
/// Infers `Some(true)` when `OpenProcess`/`OpenProcessToken` fails with `ERROR_ACCESS_DENIED`
/// from a non-elevated caller (UIPI boundary).
pub fn is_hwnd_elevated(hwnd: isize) -> Option<bool> {
    if hwnd <= 0 {
        return None;
    }
    let target = HWND(hwnd as *mut c_void);
    // SAFETY: `IsWindow` safely validates arbitrary HWND values.
    if unsafe { !IsWindow(Some(target)).as_bool() } {
        return None;
    }

    let mut pid = 0u32;
    // SAFETY: `target` was validated by `IsWindow`.
    unsafe {
        GetWindowThreadProcessId(target, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }

    // SAFETY: Opening target process with minimal `PROCESS_QUERY_LIMITED_INFORMATION`.
    let h_proc = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(err) => {
            if is_access_denied_error(&err) && !is_process_elevated() {
                return Some(true);
            }
            return None;
        }
    };
    let _proc_guard = HandleGuard(h_proc);

    match query_token_elevated(h_proc) {
        Ok(elev) => Some(elev),
        Err(err) => {
            if is_access_denied_error(&err) && !is_process_elevated() {
                Some(true)
            } else {
                None
            }
        }
    }
}

/// Pure UIPI status evaluator matching exact `src/game_settings.py` reason strings.
pub fn evaluate_uipi_status(
    self_elevated: bool,
    game_hwnd: Option<isize>,
    game_elevated: Option<bool>,
) -> UipiStatus {
    let has_hwnd = game_hwnd.is_some_and(|h| h > 0);
    let uipi_blocked = game_elevated == Some(true) && !self_elevated;
    let reason = if uipi_blocked {
        "Game process is elevated (Administrator) while helper is standard user; UIPI may block hotkeys."
            .to_owned()
    } else if !has_hwnd {
        "No game window handle provided.".to_owned()
    } else if game_elevated.is_none() {
        "Unable to determine game process elevation.".to_owned()
    } else {
        "OK".to_owned()
    };

    UipiStatus {
        self_elevated,
        game_elevated,
        uipi_blocked,
        needs_elevation: uipi_blocked,
        mismatch: uipi_blocked,
        reason,
    }
}

/// Checks whether UIPI blocks low-level hotkeys against `game_hwnd`.
pub fn check_uipi_status(game_hwnd: Option<isize>) -> UipiStatus {
    let self_elevated = is_process_elevated();
    let game_elevated = game_hwnd.and_then(is_hwnd_elevated);
    evaluate_uipi_status(self_elevated, game_hwnd, game_elevated)
}

/// Quotes a single Windows command-line argument per MSVCRT `CommandLineToArgvW` rules.
pub fn quote_win32_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Returns `true` when existing CLI args can be faithfully satisfied by the fixed
/// `GenshinHelper_Elevated` scheduled task (which launches `"<app>\GenshinHelper.exe" --minimized`).
/// Any custom flag (e.g. `--port`, `--config`, `--lan-port`) forces the `runas` path so args are preserved.
pub fn can_use_elevated_task_for_args<S: AsRef<str>>(existing_args: &[S]) -> bool {
    existing_args
        .iter()
        .all(|a| a.as_ref().eq_ignore_ascii_case("--minimized"))
}

fn decode_schtasks_xml_bytes(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if raw.len() >= 4 && raw[1] == 0 && raw[3] == 0 {
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(raw).into_owned()
}

fn extract_xml_tag_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim())
}

fn unescape_xml_entities(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn normalize_windows_path_for_compare(path: &str) -> String {
    let stripped = path
        .trim()
        .trim_matches('"')
        .strip_prefix(r"\\?\")
        .unwrap_or_else(|| path.trim().trim_matches('"'));
    stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// State of the Windows Scheduled Task `<LogonTrigger>` controlling auto-launch at sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub reason: Option<String>,
}

impl AutostartStatus {
    pub fn unsupported(reason: &str) -> Self {
        Self {
            supported: false,
            enabled: false,
            reason: Some(reason.to_owned()),
        }
    }
}

/// Checks whether a Task Scheduler XML payload contains at least one enabled `<LogonTrigger>`
/// inside `<Triggers>...</Triggers>`. Omitted `<Enabled>` defaults to `true` per schema.
pub fn scheduled_task_xml_has_enabled_logon_trigger(xml_bytes: &[u8]) -> bool {
    let xml = decode_schtasks_xml_bytes(xml_bytes);
    let Some(triggers) = extract_xml_tag_value(&xml, "Triggers") else {
        return false;
    };
    let mut rest = triggers;
    while let Some(pos) = rest.find("<LogonTrigger") {
        let after_name = &rest[pos + "<LogonTrigger".len()..];
        let Some(first_ch) = after_name.chars().next() else {
            return false;
        };
        if !matches!(first_ch, '>' | '/' | ' ' | '\t' | '\r' | '\n') {
            rest = after_name;
            continue;
        }
        let Some(open_end) = after_name.find('>') else {
            return false;
        };
        let open_tail = after_name[..open_end].trim_end();
        if open_tail.ends_with('/') {
            return true;
        }
        let body_start = &after_name[open_end + 1..];
        let Some(close_idx) = body_start.find("</LogonTrigger>") else {
            return true;
        };
        let block = &body_start[..close_idx];
        let disabled = extract_xml_tag_value(block, "Enabled")
            .is_some_and(|v| v.eq_ignore_ascii_case("false"));
        if !disabled {
            return true;
        }
        rest = &body_start[close_idx + "</LogonTrigger>".len()..];
    }
    false
}

/// Returns whether a `schtasks /query /xml` payload defines a `HighestAvailable` task whose
/// `<Command>` points to `current_exe`. Prevents a dev or portable binary from accidentally
/// waking an older installed binary via `GenshinHelper_Elevated`.
pub fn scheduled_task_xml_matches_elevated_exe(xml_bytes: &[u8], current_exe: &Path) -> bool {
    let xml = decode_schtasks_xml_bytes(xml_bytes);
    let Some(run_level) = extract_xml_tag_value(&xml, "RunLevel") else {
        return false;
    };
    if !run_level.eq_ignore_ascii_case("HighestAvailable") {
        return false;
    }
    let Some(raw_cmd) = extract_xml_tag_value(&xml, "Command") else {
        return false;
    };
    let unescaped = unescape_xml_entities(raw_cmd);
    let cleaned_cmd = unescaped.trim().trim_matches('"').trim();
    if cleaned_cmd.is_empty() {
        return false;
    }

    if let (Ok(canon_task), Ok(canon_cur)) = (
        std::fs::canonicalize(cleaned_cmd),
        std::fs::canonicalize(current_exe),
    ) {
        return normalize_windows_path_for_compare(&canon_task.to_string_lossy())
            == normalize_windows_path_for_compare(&canon_cur.to_string_lossy());
    }

    normalize_windows_path_for_compare(cleaned_cmd)
        == normalize_windows_path_for_compare(&current_exe.to_string_lossy())
}

fn run_schtasks_bounded(args: &[&str], capture_stdout: bool) -> Option<Vec<u8>> {
    let sys_root = std::env::var_os("SystemRoot")
        .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    let sys32_dir = PathBuf::from(sys_root).join("System32");
    let mut cmd = Command::new(sys32_dir.join("schtasks.exe"));
    cmd.args(args)
        .current_dir(&sys32_dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().ok()?;
    let reader_handle = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + SCHTASKS_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader_handle
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                return status.success().then_some(output);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
}

/// Attempts a zero-UAC elevated relaunch via the installer-provisioned `GenshinHelper_Elevated`
/// scheduled task, only if the task runs at `HighestAvailable` and targets `current_exe`.
fn try_relaunch_via_elevated_task(current_exe: &Path, existing_args: &[String]) -> bool {
    if !can_use_elevated_task_for_args(existing_args) {
        return false;
    }
    let Some(xml_bytes) = run_schtasks_bounded(
        &["/query", "/tn", gh_core::ELEVATED_TASK_NAME, "/xml"],
        true,
    ) else {
        return false;
    };
    if !scheduled_task_xml_matches_elevated_exe(&xml_bytes, current_exe) {
        return false;
    }
    run_schtasks_bounded(&["/run", "/tn", gh_core::ELEVATED_TASK_NAME], false).is_some()
}

/// Relaunches the current executable elevated.
/// First tries the zero-UAC `GenshinHelper_Elevated` scheduled task when launching the exact
/// installed executable with default arguments (e.g. Desktop / Start Menu shortcuts), then
/// falls back to UAC (`ShellExecuteW("runas")`) preserving all CLI arguments and `extra_args`.
/// Returns `true` if Windows accepted the elevation request.
pub fn relaunch_current_exe_elevated(extra_args: &[&str]) -> bool {
    if let Some(desk) = crate::virtual_desktop::active() {
        desk.on_open("relaunch-elevated");
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let raw_args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    if try_relaunch_via_elevated_task(&exe, &raw_args) {
        return true;
    }

    let exe_w: Vec<u16> = exe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut quoted_args: Vec<String> = raw_args.iter().map(|a| quote_win32_arg(a)).collect();
    for &extra in extra_args {
        quoted_args.push(quote_win32_arg(extra));
    }
    let params_str = quoted_args.join(" ");
    let params_w: Option<Vec<u16>> = if params_str.is_empty() {
        None
    } else {
        Some(params_str.encode_utf16().chain(std::iter::once(0)).collect())
    };
    let cwd_w: Option<Vec<u16>> = std::env::current_dir().ok().map(|p| {
        p.as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    // SAFETY: `exe_w`, optional `params_w`, and optional `cwd_w` are NUL-terminated for `ShellExecuteW`.
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            params_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            cwd_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    res.0 as isize > 32
}

/// Enables Windows `ProcessRedirectionTrustPolicy` (`EnforceRedirectionTrust = 1`) when elevated
/// so Windows blocks non-admin NTFS junctions and reparse-point traversals across all Win32 I/O.
pub fn enable_redirection_trust_policy() -> bool {
    if !is_process_elevated() {
        return false;
    }
    #[repr(C)]
    struct RedirectionTrustPolicy {
        flags: u32,
    }
    let policy = RedirectionTrustPolicy { flags: 1 };
    let pid_policy: PROCESS_MITIGATION_POLICY = ProcessRedirectionTrustPolicy;
    // SAFETY: `policy` matches the 4-byte `PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY` layout
    // with bit 0 (`EnforceRedirectionTrust`) set to 1. Unsupported OS builds return Err cleanly.
    unsafe {
        SetProcessMitigationPolicy(
            pid_policy,
            (&raw const policy).cast::<c_void>(),
            size_of::<RedirectionTrustPolicy>(),
        )
        .is_ok()
    }
}

fn read_hkcu_string_value(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = HKEY::default();
    // SAFETY: `subkey_w` is NUL-terminated; `hkey` is closed by `HkeyGuard`.
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return None;
    }
    let _guard = HkeyGuard(hkey);

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    // SAFETY: First query with `None` data buffer obtains exact required byte length.
    let size_res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    };
    if size_res.is_err() || byte_len == 0 || byte_len > MAX_HKCU_STRING_BYTES {
        return None;
    }
    if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
        return None;
    }

    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` has capacity `actual_bytes` bytes.
    let read_res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual_bytes),
        )
    };
    if read_res.is_err() {
        return None;
    }

    let valid_u16 = (actual_bytes as usize) / 2;
    let slice = &buf[..valid_u16.min(buf.len())];
    let trimmed_len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..trimmed_len])
        .trim()
        .to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn is_unc_or_relative_install_dir(base: &Path) -> bool {
    let raw = base.to_string_lossy();
    let upper = raw.to_ascii_uppercase();
    upper.starts_with(r"\\?\UNC\")
        || upper.starts_with(r"\\.\")
        || (raw.starts_with(r"\\") && !raw.starts_with(r"\\?\"))
        || raw.starts_with("//")
        || base.components().any(|c| matches!(c, Component::ParentDir))
        || gh_core::atomic_io::ensure_no_reparse_in_path(base).is_err()
}

/// Testable HoYoPlay executable resolver using a caller-provided registry lookup closure.
pub fn find_genshin_executable_with<F>(mut read_install_path: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    for (subkey, exe_names) in HOYOPLAY_REGISTRY_CANDIDATES {
        if let Some(install_dir) = read_install_path(subkey) {
            let trimmed = install_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = Path::new(trimmed);
            if is_unc_or_relative_install_dir(base) {
                continue;
            }
            for exe_name in *exe_names {
                let candidate = base.join(exe_name);
                if gh_core::atomic_io::ensure_no_reparse_in_path(&candidate).is_ok()
                    && std::fs::symlink_metadata(&candidate).is_ok_and(|m| {
                        !gh_core::atomic_io::is_reparse_or_symlink(&m) && m.is_file()
                    })
                {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Discovers the Genshin Impact executable path from HoYoPlay HKCU registry entries.
pub fn find_genshin_executable() -> Option<PathBuf> {
    find_genshin_executable_with(|subkey| read_hkcu_string_value(subkey, "GameInstallPath"))
}

/// Discovers all existing HoYoPlay Genshin Impact install directories from HKCU registry entries,
/// tagged with `(is_china, install_dir)`.
pub(crate) fn find_all_genshin_install_dirs() -> Vec<(bool, PathBuf)> {
    let mut out = Vec::new();
    for (subkey, _) in HOYOPLAY_REGISTRY_CANDIDATES {
        if let Some(install_dir) = read_hkcu_string_value(subkey, "GameInstallPath") {
            let trimmed = install_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = PathBuf::from(trimmed);
            if !is_unc_or_relative_install_dir(&base)
                && std::fs::symlink_metadata(&base).is_ok_and(|m| {
                    !gh_core::atomic_io::is_reparse_or_symlink(&m) && m.is_dir()
                })
            {
                let is_china = subkey.ends_with("hk4e_cn");
                out.push((is_china, base));
            }
        }
    }
    out
}

fn parse_x500_rdn_fields(subject: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = subject.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            '\\' if in_quotes => {
                if let Some(next_ch) = chars.next() {
                    cur.push(next_ch);
                }
            }
            ',' if !in_quotes => {
                let seg = cur.trim();
                if let Some((k, v)) = seg.split_once('=') {
                    out.push((k.trim().to_ascii_uppercase(), v.trim().to_owned()));
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let seg = cur.trim();
    if let Some((k, v)) = seg.split_once('=') {
        out.push((k.trim().to_ascii_uppercase(), v.trim().to_owned()));
    }
    out
}

fn normalize_publisher_name(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_trusted_publisher_value(norm: &str) -> bool {
    norm == "cognosphere"
        || norm == "cognosphere pte. ltd."
        || norm.starts_with("cognosphere ")
        || norm.starts_with("cognosphere,")
        || norm == "mihoyo"
        || norm.starts_with("mihoyo ")
        || norm.starts_with("mihoyo,")
        || norm.starts_with("mihoyo.")
        || norm.starts_with("shanghai mihoyo")
        || norm == "hoyoverse"
        || norm.starts_with("hoyoverse ")
        || norm.starts_with("hoyoverse,")
}

/// Returns `true` if the X.500 Authenticode subject belongs to Cognosphere / miHoYo / HoYoverse.
pub fn is_trusted_genshin_publisher(signer_subject: &str) -> bool {
    let fields = parse_x500_rdn_fields(signer_subject);
    let cn_vals: Vec<String> = fields
        .iter()
        .filter(|(k, _)| k == "CN")
        .map(|(_, v)| normalize_publisher_name(v))
        .filter(|v| !v.is_empty())
        .collect();
    if !cn_vals.is_empty() {
        return cn_vals.iter().all(|v| is_trusted_publisher_value(v));
    }
    fields
        .iter()
        .filter(|(k, _)| k == "O")
        .map(|(_, v)| normalize_publisher_name(v))
        .any(|v| is_trusted_publisher_value(&v))
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn verify_and_lock_trusted_dll(path: &Path, context: &str) -> Result<std::fs::File, String> {
    let dll_lock = gh_core::atomic_io::open_file_no_follow_locked_read(path)
        .map_err(|e| format!("Failed to lock {context} DLL: {e}"))?;
    match verify_authenticode_file_handle(path, &dll_lock) {
        AuthenticodeStatus::Valid { signer_subject } => {
            if !is_trusted_genshin_publisher(&signer_subject) {
                return Err(format!(
                    "Refusing untrusted {context} DLL signer ({}): {signer_subject}",
                    path.file_name().and_then(|s| s.to_str()).unwrap_or("")
                ));
            }
            Ok(dll_lock)
        }
        other => Err(format!(
            "Refusing untrusted/unsigned DLL in {context} ({}): {other:?}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("")
        )),
    }
}

fn lock_and_verify_plugin_dlls(
    dir: &Path,
    depth: usize,
    locks: &mut Vec<std::fs::File>,
    plugin_count: &mut usize,
) -> Result<(), String> {
    if depth > MAX_PLUGIN_SCAN_DEPTH {
        return Err("Plugins directory exceeds maximum scan depth.".to_owned());
    }
    gh_core::atomic_io::ensure_no_reparse_in_path(dir)
        .map_err(|e| format!("Refusing reparse/junction in Plugins directory: {e}"))?;
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("Failed to inspect Plugins directory: {e}"))?;
    if gh_core::atomic_io::is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err("Refusing symlink/reparse Plugins directory.".to_owned());
    }

    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("Failed to inspect Plugins directory: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read Plugins entry: {e}"))?;
        let path = entry.path();
        let entry_meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("Failed to inspect Plugins entry metadata: {e}"))?;
        if gh_core::atomic_io::is_reparse_or_symlink(&entry_meta) {
            return Err("Refusing symlink/reparse entry inside Plugins directory.".to_owned());
        }
        if entry_meta.is_dir() {
            lock_and_verify_plugin_dlls(&path, depth + 1, locks, plugin_count)?;
            continue;
        }
        let is_dll = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));
        if !is_dll {
            continue;
        }
        *plugin_count += 1;
        if *plugin_count > MAX_PLUGIN_DLL_LOCKS {
            return Err("Plugins directory exceeds maximum DLL verification limit.".to_owned());
        }
        locks.push(verify_and_lock_trusted_dll(&path, "game Plugins")?);
    }
    Ok(())
}

/// Verifies and locks the target Genshin Impact executable, root-directory DLLs, and
/// `*_Data/Plugins` DLLs against tampering, HKCU hijack, UNC/WebDAV paths, sidecars, and
/// TOCTOU replacement prior to launching.
pub fn verify_and_lock_trusted_genshin_exe(
    exe: &Path,
) -> Result<(PathBuf, Vec<std::fs::File>), String> {
    if is_unc_or_relative_install_dir(exe) {
        return Err("Refusing UNC, relative traversal, or reparse path for Genshin executable.".to_owned());
    }
    gh_core::atomic_io::ensure_no_reparse_in_path(exe)
        .map_err(|e| format!("Refusing pre-canonical reparse/junction in Genshin executable path: {e}"))?;
    let pre_meta = std::fs::symlink_metadata(exe)
        .map_err(|e| format!("Failed to inspect Genshin executable: {e}"))?;
    if gh_core::atomic_io::is_reparse_or_symlink(&pre_meta) || !pre_meta.is_file() {
        return Err("Refusing symlink, reparse point, or non-regular Genshin executable.".to_owned());
    }

    let canon_exe = std::fs::canonicalize(exe)
        .map_err(|e| format!("Failed to canonicalize Genshin executable: {e}"))?;
    if is_unc_or_relative_install_dir(&canon_exe) {
        return Err("Refusing UNC/network path for Genshin executable.".to_owned());
    }

    let file_name = canon_exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if !file_name.eq_ignore_ascii_case("GenshinImpact.exe")
        && !file_name.eq_ignore_ascii_case("YuanShen.exe")
    {
        return Err(format!(
            "Refusing unexpected executable filename: {file_name:?}"
        ));
    }

    let Some(parent) = canon_exe.parent() else {
        return Err("Genshin executable missing parent directory.".to_owned());
    };
    gh_core::atomic_io::ensure_no_reparse_in_path(&canon_exe)
        .map_err(|e| format!("Refusing reparse/junction in Genshin executable path: {e}"))?;
    gh_core::atomic_io::ensure_no_reparse_in_path(parent)
        .map_err(|e| format!("Refusing reparse/junction in Genshin parent directory: {e}"))?;

    let mut matched_data_dir: Option<PathBuf> = None;
    for dir in ["GenshinImpact_Data", "YuanShen_Data"] {
        let candidate = parent.join(dir);
        if std::fs::symlink_metadata(&candidate)
            .is_ok_and(|m| !gh_core::atomic_io::is_reparse_or_symlink(&m) && m.is_dir())
        {
            gh_core::atomic_io::ensure_no_reparse_in_path(&candidate)
                .map_err(|e| format!("Refusing reparse/junction in {dir}: {e}"))?;
            let plugins = candidate.join("Plugins");
            if std::fs::symlink_metadata(&plugins).is_ok() {
                gh_core::atomic_io::ensure_no_reparse_in_path(&plugins)
                    .map_err(|e| format!("Refusing reparse/junction in {dir}/Plugins: {e}"))?;
            }
            matched_data_dir = Some(candidate);
            break;
        }
    }
    let Some(data_dir) = matched_data_dir else {
        return Err("Genshin game data directory (*_Data) not found next to executable.".to_owned());
    };

    if let Some(exe_name) = canon_exe.file_name().and_then(|s| s.to_str()) {
        for suffix in ["local", "manifest", "config"] {
            let sidecar = parent.join(format!("{exe_name}.{suffix}"));
            if std::fs::symlink_metadata(&sidecar).is_ok() {
                return Err(format!(
                    "Refusing executable with DLL/manifest redirection sidecar ({exe_name}.{suffix})."
                ));
            }
        }
    }

    // Lock executable read-share-only before signature verification to prevent TOCTOU swaps.
    let exe_lock = gh_core::atomic_io::open_file_no_follow_locked_read(&canon_exe)
        .map_err(|e| format!("Failed to lock Genshin executable: {e}"))?;

    match verify_authenticode_file_handle(&canon_exe, &exe_lock) {
        AuthenticodeStatus::Valid { signer_subject } => {
            if !is_trusted_genshin_publisher(&signer_subject) {
                return Err(format!(
                    "Refusing untrusted Genshin executable signer: {signer_subject}"
                ));
            }
        }
        AuthenticodeStatus::Unsigned => {
            return Err("Refusing unsigned Genshin executable.".to_owned());
        }
        AuthenticodeStatus::UnknownFormat => {
            return Err("Refusing unrecognized Genshin executable format.".to_owned());
        }
        AuthenticodeStatus::Invalid { reason, .. } => {
            return Err(format!(
                "Genshin executable Authenticode verification failed ({reason})."
            ));
        }
    }

    let mut locks = Vec::new();
    locks.push(exe_lock);

    let plugins_dir = data_dir.join("Plugins");
    if std::fs::symlink_metadata(&plugins_dir).is_ok() {
        let mut plugin_count = 0usize;
        lock_and_verify_plugin_dlls(&plugins_dir, 0, &mut locks, &mut plugin_count)?;
    }

    let entries = std::fs::read_dir(parent)
        .map_err(|e| format!("Failed to inspect Genshin directory for DLLs: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read Genshin directory entry: {e}"))?;
        let path = entry.path();
        let is_dll = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));
        if !is_dll {
            continue;
        }
        locks.push(verify_and_lock_trusted_dll(&path, "game directory")?);
    }

    Ok((canon_exe, locks))
}

struct ComApartmentGuard;

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        // SAFETY: Matches successful `CoInitializeEx` on this thread.
        unsafe {
            CoUninitialize();
        }
    }
}

#[repr(transparent)]
struct VariantGuard(VARIANT);

impl VariantGuard {
    fn empty() -> Self {
        Self(VARIANT::default())
    }

    fn bstr(text: &str) -> Self {
        let bstr = BSTR::from(text);
        let inner = VARIANT_0_0 {
            vt: VT_BSTR,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 {
                bstrVal: std::mem::ManuallyDrop::new(bstr),
            },
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(inner),
            },
        })
    }

    fn i4(val: i32) -> Self {
        let inner = VARIANT_0_0 {
            vt: VT_I4,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 { lVal: val },
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(inner),
            },
        })
    }

    fn bool_val(val: bool) -> Self {
        let inner = VARIANT_0_0 {
            vt: VT_BOOL,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 {
                boolVal: VARIANT_BOOL(if val { -1 } else { 0 }),
            },
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(inner),
            },
        })
    }

    fn dispatch(disp: IDispatch) -> Self {
        let inner = VARIANT_0_0 {
            vt: VT_DISPATCH,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 {
                pdispVal: std::mem::ManuallyDrop::new(Some(disp)),
            },
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(inner),
            },
        })
    }

    fn as_dispatch(&self) -> Option<IDispatch> {
        // SAFETY: Reading the active `VARIANT` union tag and cloning the COM pointer when `VT_DISPATCH`.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt == VT_DISPATCH {
                (*inner.Anonymous.pdispVal).clone()
            } else {
                None
            }
        }
    }

    fn as_bstr(&self) -> Option<String> {
        // SAFETY: Reading `bstrVal` strictly when `vt == VT_BSTR`.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt == VT_BSTR {
                Some((*inner.Anonymous.bstrVal).to_string())
            } else {
                None
            }
        }
    }

    fn as_i4(&self) -> Option<i32> {
        // SAFETY: Reading integer union arm strictly matching its active `vt` tag.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt == VT_I4 {
                Some(inner.Anonymous.lVal)
            } else if inner.vt == VT_I2 {
                Some(i32::from(inner.Anonymous.iVal))
            } else if inner.vt == VT_UI4 {
                i32::try_from(inner.Anonymous.ulVal).ok()
            } else {
                None
            }
        }
    }
}

impl Drop for VariantGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized as empty, `VT_I4`, `VT_BOOL`, `VT_DISPATCH`, or owned `VT_BSTR`.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

const LOCALE_USER_DEFAULT: u32 = 0x0400;
const TASK_TRIGGER_LOGON: i32 = 9;
const TASK_CREATE_OR_UPDATE: i32 = 6;
const TASK_LOGON_INTERACTIVE_TOKEN: i32 = 3;

unsafe fn disp_id(disp: &IDispatch, name: &str) -> Result<i32, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let names = [PCWSTR(wide.as_ptr())];
    let mut dispid = 0i32;
    // SAFETY: Caller holds a live COM apartment and valid `IDispatch` proxy.
    unsafe {
        disp.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LOCALE_USER_DEFAULT, &mut dispid)
            .map_err(|e| format!("GetIDsOfNames({name}) failed: {e}"))?;
    }
    Ok(dispid)
}

unsafe fn disp_call(
    disp: &IDispatch,
    name: &str,
    args: &mut [VariantGuard],
) -> Result<VariantGuard, String> {
    // SAFETY: Reverses natural left-to-right args into COM `rgvarg` order; `VariantGuard` is `#[repr(transparent)]`.
    unsafe {
        let id = disp_id(disp, name)?;
        args.reverse();
        let params = DISPPARAMS {
            rgvarg: if args.is_empty() {
                std::ptr::null_mut()
            } else {
                args.as_mut_ptr().cast::<VARIANT>()
            },
            rgdispidNamedArgs: std::ptr::null_mut(),
            cArgs: args.len() as u32,
            cNamedArgs: 0,
        };
        let mut out = VariantGuard::empty();
        disp.Invoke(
            id,
            &GUID::zeroed(),
            LOCALE_USER_DEFAULT,
            DISPATCH_METHOD,
            &params,
            Some(&mut out.0),
            None,
            None,
        )
        .map_err(|e| format!("Invoke({name}) failed: {e}"))?;
        Ok(out)
    }
}

unsafe fn disp_get_args(
    disp: &IDispatch,
    name: &str,
    args: &mut [VariantGuard],
) -> Result<VariantGuard, String> {
    // SAFETY: Reverses natural left-to-right args into COM `rgvarg` order; `VariantGuard` is `#[repr(transparent)]`.
    unsafe {
        let id = disp_id(disp, name)?;
        args.reverse();
        let params = DISPPARAMS {
            rgvarg: if args.is_empty() {
                std::ptr::null_mut()
            } else {
                args.as_mut_ptr().cast::<VARIANT>()
            },
            rgdispidNamedArgs: std::ptr::null_mut(),
            cArgs: args.len() as u32,
            cNamedArgs: 0,
        };
        let mut out = VariantGuard::empty();
        disp.Invoke(
            id,
            &GUID::zeroed(),
            LOCALE_USER_DEFAULT,
            DISPATCH_PROPERTYGET,
            &params,
            Some(&mut out.0),
            None,
            None,
        )
        .map_err(|e| format!("PropertyGet({name}) failed: {e}"))?;
        Ok(out)
    }
}

unsafe fn disp_get(disp: &IDispatch, name: &str) -> Result<VariantGuard, String> {
    // SAFETY: Caller holds a live COM apartment and valid `IDispatch` proxy.
    unsafe { disp_get_args(disp, name, &mut []) }
}

unsafe fn disp_put(disp: &IDispatch, name: &str, mut val: VariantGuard) -> Result<(), String> {
    // SAFETY: Caller holds a live COM apartment and valid `IDispatch` proxy.
    unsafe {
        let id = disp_id(disp, name)?;
        let mut named = DISPID_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: &mut val.0,
            rgdispidNamedArgs: &mut named,
            cArgs: 1,
            cNamedArgs: 1,
        };
        disp.Invoke(
            id,
            &GUID::zeroed(),
            LOCALE_USER_DEFAULT,
            DISPATCH_PROPERTYPUT,
            &params,
            None,
            None,
            None,
        )
        .map_err(|e| format!("PropertyPut({name}) failed: {e}"))
    }
}

fn with_schedule_service<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce(&IDispatch) -> Result<T, String>,
{
    // SAFETY: Initializes an STA COM apartment on this thread; released after all COM proxies drop.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com_guard = if hr.is_ok() {
        Some(ComApartmentGuard)
    } else {
        None
    };

    // Inner scope guarantees every COM proxy (including `root`) drops before `_com_guard` uninitializes COM.
    {
        // SAFETY: Standard Windows Task Scheduler automation object (`Schedule.Service`).
        let root = unsafe {
            let clsid = CLSIDFromProgID(w!("Schedule.Service"))
                .map_err(|e| format!("CLSIDFromProgID(Schedule.Service) failed: {e}"))?;
            let svc: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(Schedule.Service) failed: {e}"))?;
            let mut connect_args = [
                VariantGuard::empty(),
                VariantGuard::empty(),
                VariantGuard::empty(),
                VariantGuard::empty(),
            ];
            let _ = disp_call(&svc, "Connect", &mut connect_args)?;
            let mut folder_args = [VariantGuard::bstr(r"\")];
            let folder_var = disp_call(&svc, "GetFolder", &mut folder_args)?;
            folder_var
                .as_dispatch()
                .ok_or_else(|| "Schedule.Service GetFolder did not return IDispatch".to_owned())
        }?;
        f(&root)
    }
}

/// Queries whether the installed `GenshinHelper_Elevated` Scheduled Task has an enabled
/// `<LogonTrigger>` without ever spawning `schtasks.exe` or touching disk.
pub fn query_autostart_status(is_installed: bool) -> AutostartStatus {
    if let Some(desk) = crate::virtual_desktop::active() {
        let (supported, enabled) = desk.autostart_state();
        return AutostartStatus {
            supported,
            enabled,
            reason: (!supported).then(|| "unsupported".to_owned()),
        };
    }
    if !is_installed {
        return AutostartStatus::unsupported("not_installed");
    }
    let elevated = is_process_elevated();
    let Ok(current_exe) = std::env::current_exe() else {
        return AutostartStatus::unsupported("exe_unknown");
    };

    let res = with_schedule_service(|root| {
        // SAFETY: Valid COM apartment inside `with_schedule_service`.
        unsafe {
            let mut get_args = [VariantGuard::bstr(gh_core::ELEVATED_TASK_NAME)];
            let task_var = match disp_call(root, "GetTask", &mut get_args) {
                Ok(v) => v,
                Err(_) => return Ok(AutostartStatus::unsupported("task_not_found")),
            };
            let Some(task) = task_var.as_dispatch() else {
                return Ok(AutostartStatus::unsupported("task_not_found"));
            };
            let xml = disp_get(&task, "Xml")?
                .as_bstr()
                .unwrap_or_default();
            if !scheduled_task_xml_matches_elevated_exe(xml.as_bytes(), &current_exe) {
                return Ok(AutostartStatus::unsupported("task_mismatch"));
            }
            let enabled = scheduled_task_xml_has_enabled_logon_trigger(xml.as_bytes());
            Ok(AutostartStatus {
                supported: elevated,
                enabled,
                reason: (!elevated).then(|| "not_elevated".to_owned()),
            })
        }
    });
    res.unwrap_or_else(|_| AutostartStatus::unsupported("task_query_failed"))
}

/// Toggles ONLY `<LogonTrigger>` inside `GenshinHelper_Elevated` in memory via `Schedule.Service`
/// COM. Never writes temp XML and never deletes the task, preserving zero-UAC demand-start.
pub fn set_autostart_enabled(is_installed: bool, enable: bool) -> Result<AutostartStatus, String> {
    if let Some(desk) = crate::virtual_desktop::active() {
        let (supported, enabled) = desk.set_autostart_enabled(enable);
        return Ok(AutostartStatus {
            supported,
            enabled,
            reason: (!supported).then(|| "unsupported".to_owned()),
        });
    }
    if !is_installed {
        return Ok(AutostartStatus::unsupported("not_installed"));
    }
    if !is_process_elevated() {
        return Ok(AutostartStatus::unsupported("not_elevated"));
    }
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;

    with_schedule_service(|root| {
        // SAFETY: Valid COM apartment inside `with_schedule_service`.
        unsafe {
            let mut get_args = [VariantGuard::bstr(gh_core::ELEVATED_TASK_NAME)];
            let task_var = match disp_call(root, "GetTask", &mut get_args) {
                Ok(v) => v,
                Err(_) => return Ok(AutostartStatus::unsupported("task_not_found")),
            };
            let Some(task) = task_var.as_dispatch() else {
                return Ok(AutostartStatus::unsupported("task_not_found"));
            };
            let xml = disp_get(&task, "Xml")?
                .as_bstr()
                .unwrap_or_default();
            if !scheduled_task_xml_matches_elevated_exe(xml.as_bytes(), &current_exe) {
                return Ok(AutostartStatus::unsupported("task_mismatch"));
            }

            let def = disp_get(&task, "Definition")?
                .as_dispatch()
                .ok_or_else(|| "Task Definition missing".to_owned())?;
            let triggers = disp_get(&def, "Triggers")?
                .as_dispatch()
                .ok_or_else(|| "Task Triggers missing".to_owned())?;
            let count = disp_get(&triggers, "Count")?.as_i4().unwrap_or(0);
            for i in (1..=count).rev() {
                let mut item_args = [VariantGuard::i4(i)];
                if let Some(trig) = disp_get_args(&triggers, "Item", &mut item_args)?.as_dispatch()
                    && disp_get(&trig, "Type")?.as_i4() == Some(TASK_TRIGGER_LOGON)
                {
                    let mut rm_args = [VariantGuard::i4(i)];
                    let _ = disp_call(&triggers, "Remove", &mut rm_args)?;
                }
            }
            if enable {
                let mut create_args = [VariantGuard::i4(TASK_TRIGGER_LOGON)];
                let new_trig = disp_call(&triggers, "Create", &mut create_args)?
                    .as_dispatch()
                    .ok_or_else(|| "Triggers.Create returned null".to_owned())?;
                disp_put(&new_trig, "Enabled", VariantGuard::bool_val(true))?;
            }
            if let Some(settings) = disp_get(&def, "Settings")?.as_dispatch() {
                disp_put(&settings, "AllowDemandStart", VariantGuard::bool_val(true))?;
            }

            let mut reg_args = [
                VariantGuard::bstr(gh_core::ELEVATED_TASK_NAME),
                VariantGuard::dispatch(def),
                VariantGuard::i4(TASK_CREATE_OR_UPDATE),
                VariantGuard::bstr(""),
                VariantGuard::bstr(""),
                VariantGuard::i4(TASK_LOGON_INTERACTIVE_TOKEN),
                VariantGuard::bstr(""),
            ];
            let _ = disp_call(root, "RegisterTaskDefinition", &mut reg_args)?;

            let mut re_args = [VariantGuard::bstr(gh_core::ELEVATED_TASK_NAME)];
            let task2 = disp_call(root, "GetTask", &mut re_args)?
                .as_dispatch()
                .ok_or_else(|| "Re-query task failed".to_owned())?;
            let xml2 = disp_get(&task2, "Xml")?
                .as_bstr()
                .unwrap_or_default();
            let actual = scheduled_task_xml_has_enabled_logon_trigger(xml2.as_bytes());
            Ok(AutostartStatus {
                supported: true,
                enabled: actual,
                reason: None,
            })
        }
    })
}

fn extract_win32_error_code(err: &windows::core::Error) -> u32 {
    let hr = err.code().0 as u32;
    if (hr >> 16) == 0x8007 {
        hr & 0xFFFF
    } else {
        // SAFETY: `GetLastError` is safe on any thread as a fallback for non-Win32 HRESULTs.
        unsafe { GetLastError() }.0
    }
}

fn spawn_via_desktop_shell_token(
    exe: &str,
    cmd_args: &[String],
    cwd: Option<&Path>,
) -> Result<(u32, HANDLE), (Option<u32>, String)> {
    // SAFETY: `GetShellWindow` is thread-safe and returns explorer.exe desktop shell HWND.
    let shell_hwnd = unsafe { GetShellWindow() };
    if shell_hwnd.0.is_null() {
        return Err((
            None,
            "Desktop shell window is unavailable for de-elevated launch.".to_owned(),
        ));
    }

    let mut shell_pid = 0u32;
    // SAFETY: `shell_hwnd` was checked non-null.
    unsafe {
        GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
    }
    if shell_pid == 0 {
        return Err((
            None,
            "Failed to resolve desktop shell process for de-elevated launch.".to_owned(),
        ));
    }

    // SAFETY: Opening shell process read/query handle, wrapped in `HandleGuard`.
    let shell_proc = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, shell_pid) }.map_err(
        |e| (None, format!("Failed to inspect desktop shell process: {e}")),
    )?;
    let _proc_guard = HandleGuard(shell_proc);

    let mut shell_tok = HANDLE::default();
    // SAFETY: `shell_proc` is open with `PROCESS_QUERY_INFORMATION`.
    unsafe { OpenProcessToken(shell_proc, TOKEN_DUPLICATE | TOKEN_QUERY, &mut shell_tok) }
        .map_err(|e| (None, format!("Failed to open desktop shell token: {e}")))?;
    let _shell_tok_guard = HandleGuard(shell_tok);

    let mut primary_tok = HANDLE::default();
    // SAFETY: Duplicates Explorer's Medium-IL token as a primary token, wrapped in `HandleGuard`.
    unsafe {
        DuplicateTokenEx(
            shell_tok,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary_tok,
        )
    }
    .map_err(|e| (None, format!("Failed to duplicate desktop shell token: {e}")))?;
    let _primary_guard = HandleGuard(primary_tok);

    let exe_w: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
    let mut parts = Vec::with_capacity(1 + cmd_args.len());
    parts.push(quote_win32_arg(exe));
    for arg in cmd_args {
        parts.push(quote_win32_arg(arg));
    }
    let mut cmdline_w: Vec<u16> = parts
        .join(" ")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let cwd_w: Option<Vec<u16>> = cwd
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| {
            p.as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect()
        });

    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();
    // SAFETY: `exe_w`, `cmdline_w`, optional `cwd_w`, and `startup` are properly initialized.
    if let Err(err) = unsafe {
        CreateProcessWithTokenW(
            primary_tok,
            LOGON_WITH_PROFILE,
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmdline_w.as_mut_ptr())),
            TOKEN_SPAWN_CREATION_FLAGS,
            None,
            cwd_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            &startup,
            &mut proc_info,
        )
    } {
        let code = extract_win32_error_code(&err);
        return Err((Some(code), format!("CreateProcessWithTokenW failed: {err}")));
    }

    if !proc_info.hThread.is_invalid() {
        // SAFETY: `hThread` handle is owned by this caller and not needed once started.
        unsafe {
            let _ = CloseHandle(proc_info.hThread);
        }
    }
    Ok((proc_info.dwProcessId, proc_info.hProcess))
}

/// Resolves Explorer's `IShellDispatch2` automation object for the active desktop shell.
///
/// # Safety
/// The caller must have an active COM apartment on the current thread and must drop the returned
/// `IShellDispatch2` before calling `CoUninitialize`.
unsafe fn acquire_explorer_shell_dispatch_in_apartment() -> Result<IShellDispatch2, String> {
    // SAFETY: Invokes standard Explorer `ShellWindows` COM objects within the caller's COM apartment.
    unsafe {
        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)
                .map_err(|e| format!("CoCreateInstance(ShellWindows) failed: {e}"))?;
        let empty1 = VariantGuard::empty();
        let empty2 = VariantGuard::empty();
        let mut hwnd = 0i32;
        let desktop_disp = shell_windows
            .FindWindowSW(&empty1.0, &empty2.0, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .map_err(|e| format!("IShellWindows::FindWindowSW failed: {e}"))?;
        let sp: IServiceProvider = desktop_disp
            .cast()
            .map_err(|e| format!("Desktop QueryInterface(IServiceProvider) failed: {e}"))?;
        let browser: IShellBrowser = sp
            .QueryService(&SID_STopLevelBrowser)
            .map_err(|e| format!("IServiceProvider::QueryService(SID_STopLevelBrowser) failed: {e}"))?;
        let view: IShellView = browser
            .QueryActiveShellView()
            .map_err(|e| format!("IShellBrowser::QueryActiveShellView failed: {e}"))?;
        let folder_disp: IDispatch = view
            .GetItemObject(SVGIO_BACKGROUND)
            .map_err(|e| format!("IShellView::GetItemObject failed: {e}"))?;
        let folder_view: IShellFolderViewDual = folder_disp
            .cast()
            .map_err(|e| format!("QueryInterface(IShellFolderViewDual) failed: {e}"))?;
        let app_disp = folder_view
            .Application()
            .map_err(|e| format!("IShellFolderViewDual::Application failed: {e}"))?;
        app_disp
            .cast()
            .map_err(|e| format!("QueryInterface(IShellDispatch2) failed: {e}"))
    }
}

fn spawn_via_explorer_com(exe: &str, cmd_args: &[String], cwd: Option<&Path>) -> Result<(), String> {
    // SAFETY: Initializes STA COM apartment on this request thread, balanced by `ComApartmentGuard` when S_OK/S_FALSE.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com_guard = if hr.is_ok() {
        Some(ComApartmentGuard)
    } else {
        None
    };

    // Inner block ensures all COM proxies drop strictly before `ComApartmentGuard` uninitializes COM.
    {
        // SAFETY: COM apartment is initialized above and `shell_disp` drops before `_com_guard`.
        let shell_disp = unsafe { acquire_explorer_shell_dispatch_in_apartment()? };

        let args_str = cmd_args
            .iter()
            .map(|a| quote_win32_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let file_bstr = BSTR::from(exe);
        let v_args = if args_str.is_empty() {
            VariantGuard::empty()
        } else {
            VariantGuard::bstr(&args_str)
        };
        let cwd_text = cwd
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let v_dir = if cwd_text.is_empty() {
            VariantGuard::empty()
        } else {
            VariantGuard::bstr(&cwd_text)
        };
        let v_op = VariantGuard::bstr("open");
        let v_show = VariantGuard::i4(SW_SHOWNORMAL.0);

        // SAFETY: `shell_disp` belongs to the active COM apartment and all BSTR/VARIANT args are initialized.
        unsafe {
            shell_disp
                .ShellExecute(&file_bstr, &v_args.0, &v_dir.0, &v_op.0, &v_show.0)
                .map_err(|e| format!("IShellDispatch2::ShellExecute failed: {e}"))?;
        }
    }
    Ok(())
}

fn spawn_via_shell_execute(exe: &str, cmd_args: &[String], cwd: Option<&Path>) -> Result<(), String> {
    let exe_w: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
    let args_str = cmd_args
        .iter()
        .map(|a| quote_win32_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let params_w: Option<Vec<u16>> = if args_str.is_empty() {
        None
    } else {
        Some(args_str.encode_utf16().chain(std::iter::once(0)).collect())
    };
    let cwd_w: Option<Vec<u16>> = cwd
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| {
            p.as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect()
        });

    // SAFETY: `exe_w`, optional `params_w`, and optional `cwd_w` are NUL-terminated for `ShellExecuteW`.
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe_w.as_ptr()),
            params_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            cwd_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    let code = res.0 as isize;
    if code <= 32 {
        // SAFETY: `GetLastError` retrieves exact Win32 error after `ShellExecuteW` failure.
        let win32 = unsafe { GetLastError() }.0;
        return Err(format!("ShellExecuteW failed (code={code}, win32={win32})."));
    }
    Ok(())
}

#[derive(Debug)]
enum LaunchModeOutcome {
    Child(std::process::Child),
    WithHandle { pid: u32, handle_raw: usize },
    ExplorerShell,
}

fn spawn_trusted_genshin_process_with<FTok, FCom, FDir, FShell>(
    elevated: bool,
    mut token_spawn: FTok,
    mut explorer_com_spawn: FCom,
    mut direct_spawn: FDir,
    mut shell_execute_spawn: FShell,
) -> Result<LaunchModeOutcome, String>
where
    FTok: FnMut() -> Result<(u32, HANDLE), (Option<u32>, String)>,
    FCom: FnMut() -> Result<(), String>,
    FDir: FnMut() -> std::io::Result<std::process::Child>,
    FShell: FnMut() -> Result<(), String>,
{
    if elevated {
        match token_spawn() {
            Ok((pid, handle)) => {
                return Ok(LaunchModeOutcome::WithHandle {
                    pid,
                    handle_raw: handle.0 as usize,
                });
            }
            Err((code_opt, token_err)) => match explorer_com_spawn() {
                Ok(()) => return Ok(LaunchModeOutcome::ExplorerShell),
                Err(com_err) => {
                    if code_opt == Some(ERROR_ELEVATION_REQUIRED.0) {
                        return Err(com_err);
                    }
                    return Err(format!(
                        "{token_err}; Explorer shell fallback failed: {com_err}"
                    ));
                }
            },
        }
    }

    match direct_spawn() {
        Ok(child) => Ok(LaunchModeOutcome::Child(child)),
        Err(err) => {
            if err.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED.0 as i32) {
                shell_execute_spawn()?;
                return Ok(LaunchModeOutcome::ExplorerShell);
            }
            Err(format!("Failed to spawn Genshin executable: {err}"))
        }
    }
}

fn spawn_trusted_genshin_process(
    exe: &str,
    cmd_args: &[String],
    cwd: Option<&Path>,
) -> Result<LaunchModeOutcome, String> {
    spawn_trusted_genshin_process_with(
        is_process_elevated(),
        || spawn_via_desktop_shell_token(exe, cmd_args, cwd),
        || spawn_via_explorer_com(exe, cmd_args, cwd),
        || {
            let mut command = Command::new(exe);
            if !cmd_args.is_empty() {
                command.args(cmd_args);
            }
            if let Some(parent) = cwd
                && !parent.as_os_str().is_empty()
            {
                command.current_dir(parent);
            }
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
            command.spawn()
        },
        || spawn_via_shell_execute(exe, cmd_args, cwd),
    )
}

/// Launches (or dry-runs) Genshin Impact in Unity borderless windowed mode.
pub fn launch_genshin_borderless(
    width: Option<u32>,
    height: Option<u32>,
    exe_path: Option<&str>,
    dry_run: bool,
) -> BorderlessLaunchResult {
    // SAFETY: `GetSystemMetrics` with `SM_CXSCREEN` / `SM_CYSCREEN` is safe on any thread.
    let w = width.unwrap_or_else(|| unsafe { GetSystemMetrics(SM_CXSCREEN).max(1) as u32 });
    let h = height.unwrap_or_else(|| unsafe { GetSystemMetrics(SM_CYSCREEN).max(1) as u32 });

    if dry_run {
        let resolved_exe = exe_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| find_genshin_executable().map(|p| p.to_string_lossy().into_owned()));

        let Some(exe) = resolved_exe else {
            return BorderlessLaunchResult {
                ok: false,
                dry_run: true,
                exe_path: None,
                cmd: Vec::new(),
                pid: None,
                error: Some("Genshin Impact executable not found in HoYoPlay registry.".to_owned()),
            };
        };

        let cmd = match build_borderless_launch_args(w, h, Some(&exe)) {
            Ok(args) => args,
            Err(err) => {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: true,
                    exe_path: Some(exe),
                    cmd: Vec::new(),
                    pid: None,
                    error: Some(err.to_string()),
                };
            }
        };

        return BorderlessLaunchResult {
            ok: true,
            dry_run: true,
            exe_path: Some(exe),
            cmd,
            pid: None,
            error: None,
        };
    }

    if let Some(desk) = crate::virtual_desktop::active() {
        desk.on_open("genshin-borderless");
        return BorderlessLaunchResult {
            ok: true,
            dry_run: false,
            exe_path: None,
            cmd: Vec::new(),
            pid: None,
            error: None,
        };
    }

    let registry_exe = find_genshin_executable();
    let target_exe = match exe_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => {
            let Some(ref reg_exe) = registry_exe else {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: false,
                    exe_path: None,
                    cmd: Vec::new(),
                    pid: None,
                    error: Some(
                        "Refusing explicit exe_path: HoYoPlay executable not found.".to_owned(),
                    ),
                };
            };
            let Ok(canon_exp) = std::fs::canonicalize(explicit) else {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: false,
                    exe_path: None,
                    cmd: Vec::new(),
                    pid: None,
                    error: Some("Refusing invalid explicit exe_path.".to_owned()),
                };
            };
            let Ok(canon_reg) = std::fs::canonicalize(reg_exe) else {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: false,
                    exe_path: None,
                    cmd: Vec::new(),
                    pid: None,
                    error: Some("HoYoPlay executable could not be canonicalized.".to_owned()),
                };
            };
            if canon_exp != canon_reg {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: false,
                    exe_path: None,
                    cmd: Vec::new(),
                    pid: None,
                    error: Some(
                        "Refusing exe_path that does not match HoYoPlay registry executable."
                            .to_owned(),
                    ),
                };
            }
            canon_reg
        }
        None => match registry_exe {
            Some(p) => p,
            None => {
                return BorderlessLaunchResult {
                    ok: false,
                    dry_run: false,
                    exe_path: None,
                    cmd: Vec::new(),
                    pid: None,
                    error: Some(
                        "Genshin Impact executable not found in HoYoPlay registry.".to_owned(),
                    ),
                };
            }
        },
    };

    let (verified_exe, locks) = match verify_and_lock_trusted_genshin_exe(&target_exe) {
        Ok(pair) => pair,
        Err(err) => {
            return BorderlessLaunchResult {
                ok: false,
                dry_run: false,
                exe_path: None,
                cmd: Vec::new(),
                pid: None,
                error: Some(err),
            };
        }
    };

    let launch_path = strip_verbatim_prefix(&verified_exe);
    let exe = launch_path.to_string_lossy().into_owned();
    let cmd = match build_borderless_launch_args(w, h, Some(&exe)) {
        Ok(args) => args,
        Err(err) => {
            return BorderlessLaunchResult {
                ok: false,
                dry_run: false,
                exe_path: Some(exe),
                cmd: Vec::new(),
                pid: None,
                error: Some(err.to_string()),
            };
        }
    };

    let cmd_slice = if cmd.len() > 1 { &cmd[1..] } else { &[] };
    let parent_dir = Path::new(&exe).parent();

    match spawn_trusted_genshin_process(&exe, cmd_slice, parent_dir) {
        Ok(LaunchModeOutcome::Child(mut child)) => {
            let pid = child.id();
            let _ = std::thread::Builder::new()
                .name("gh-game-lock-hold".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                    drop(locks);
                });
            BorderlessLaunchResult {
                ok: true,
                dry_run: false,
                exe_path: Some(exe),
                cmd,
                pid: Some(pid),
                error: None,
            }
        }
        Ok(LaunchModeOutcome::WithHandle { pid, handle_raw }) => {
            let _ = std::thread::Builder::new()
                .name("gh-game-lock-hold".to_owned())
                .spawn(move || {
                    let h = HANDLE(handle_raw as *mut c_void);
                    if !h.is_invalid() {
                        // SAFETY: `h` is the owned child process handle returned by `CreateProcessWithTokenW`.
                        unsafe {
                            let _ = WaitForSingleObject(h, INFINITE);
                            let _ = CloseHandle(h);
                        }
                    }
                    drop(locks);
                });
            BorderlessLaunchResult {
                ok: true,
                dry_run: false,
                exe_path: Some(exe),
                cmd,
                pid: Some(pid),
                error: None,
            }
        }
        Ok(LaunchModeOutcome::ExplorerShell) => {
            let _ = std::thread::Builder::new()
                .name("gh-game-lock-hold".to_owned())
                .spawn(move || {
                    std::thread::sleep(SHELL_LAUNCH_LOCK_HOLD);
                    drop(locks);
                });
            BorderlessLaunchResult {
                ok: true,
                dry_run: false,
                exe_path: Some(exe),
                cmd,
                pid: None,
                error: None,
            }
        }
        Err(err) => BorderlessLaunchResult {
            ok: false,
            dry_run: false,
            exe_path: Some(exe),
            cmd,
            pid: None,
            error: Some(err),
        },
    }
}

/// Applies `WDA_EXCLUDEFROMCAPTURE` (`0x11`) or `WDA_NONE` (`0x00`) to `hwnd`
/// so GDI `BitBlt` never captures our own Mini-HUD overlay unless requested.
pub fn refresh_exclude_from_capture(hwnd: isize, exclude: bool) -> bool {
    if hwnd <= 0 {
        return false;
    }
    let target = HWND(hwnd as *mut c_void);
    // SAFETY: `IsWindow` safely checks validity before setting affinity.
    if unsafe { !IsWindow(Some(target)).as_bool() } {
        return false;
    }
    let affinity = if exclude {
        gh_core::WDA_EXCLUDEFROMCAPTURE
    } else {
        gh_core::WDA_NONE
    };
    let mut current = 0u32;
    // SAFETY: `target` is valid and `current` points to a stack `u32`; skip redundant DWM calls.
    if unsafe { GetWindowDisplayAffinity(target, &mut current).is_ok() } && current == affinity {
        return true;
    }
    // SAFETY: `target` is a valid HWND and `affinity` is a valid `WDA_*` flag.
    unsafe { SetWindowDisplayAffinity(target, WINDOW_DISPLAY_AFFINITY(affinity)).is_ok() }
}

/// Queries the current Win32 `GetWindowDisplayAffinity` value for `hwnd`.
pub fn get_window_display_affinity(hwnd: isize) -> Option<u32> {
    if hwnd <= 0 {
        return None;
    }
    let target = HWND(hwnd as *mut c_void);
    // SAFETY: `IsWindow` validates `target`.
    if unsafe { !IsWindow(Some(target)).as_bool() } {
        return None;
    }
    let mut affinity = 0u32;
    // SAFETY: `target` is valid and `affinity` points to a stack `u32`.
    unsafe { GetWindowDisplayAffinity(target, &mut affinity).ok()? };
    Some(affinity)
}

/// Non-PII technical display & keybind preferences read-only from Genshin Impact's
/// `GENERAL_DATA*` Unity PlayerPrefs payload.
///
/// Security invariant: allowlist-only technical fields; never stores, returns,
/// serializes, or logs `curAccountName`, `targetUID`, `deviceUUID`, `deviceID`,
/// or raw registry JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenshinDisplayPrefs {
    pub device_language_type: Option<i32>,
    /// `0` = Follow-View (minimap rotates with camera), `1` = Lock-North.
    pub minimap_config: Option<i32>,
    /// Game brightness gamma (`2.2` is Genshin's default).
    pub gamma_value: Option<f32>,
    /// Optional Win32 virtual-key code if a custom map-open keybind override is present.
    pub map_open_vk: Option<u32>,
}

impl GenshinDisplayPrefs {
    /// Maps Genshin Impact's `deviceLanguageType` enum integer to a WinRT/BCP-47 OCR tag.
    pub fn bcp47_ocr_tag(&self) -> Option<&'static str> {
        match self.device_language_type? {
            1 => Some("en-US"),
            2 => Some("zh-CN"),
            3 => Some("zh-TW"),
            4 => Some("fr-FR"),
            5 => Some("de-DE"),
            6 => Some("es-ES"),
            7 => Some("pt-PT"),
            8 => Some("ru-RU"),
            9 => Some("ja-JP"),
            10 => Some("ko-KR"),
            11 => Some("th-TH"),
            12 => Some("vi-VN"),
            13 => Some("id-ID"),
            14 => Some("tr-TR"),
            15 => Some("it-IT"),
            _ => None,
        }
    }

    /// Returns `Some(true)` for Follow-View (`0`), `Some(false)` for Lock-North (`1`),
    /// or `None` when absent or unknown.
    pub fn minimap_is_follow_view(&self) -> Option<bool> {
        match self.minimap_config {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        }
    }

    /// Returns `true` when `gamma_value` deviates materially from Genshin's `2.2` default.
    pub fn gamma_is_non_default(&self) -> bool {
        self.gamma_value.is_some_and(|g| {
            g.is_finite() && (g - GENSHIN_DEFAULT_GAMMA).abs() > GENSHIN_GAMMA_NON_DEFAULT_EPS
        })
    }

    fn has_any_field(&self) -> bool {
        self.device_language_type.is_some()
            || self.minimap_config.is_some()
            || self.gamma_value.is_some()
            || self.map_open_vk.is_some()
    }
}

fn validate_gamma_f64(v: f64) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    let f = v as f32;
    if f.is_finite() && (GENSHIN_GAMMA_MIN..=GENSHIN_GAMMA_MAX).contains(&f) {
        Some(f)
    } else {
        None
    }
}

#[derive(Default)]
struct SafeGammaField(Option<f32>);

impl<'de> Deserialize<'de> for SafeGammaField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct GammaVisitor;

        impl<'de> serde::de::Visitor<'de> for GammaVisitor {
            type Value = SafeGammaField;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a finite gamma number or numeric string in [0.5, 4.0]")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(SafeGammaField(None))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(SafeGammaField(None))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v as f64)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v as f64)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                let parsed = v.trim().parse::<f64>().ok().and_then(validate_gamma_f64);
                Ok(SafeGammaField(parsed))
            }
        }

        deserializer.deserialize_any(GammaVisitor)
    }
}

#[derive(Deserialize)]
struct RawGeneralDataAllowlist {
    #[serde(rename = "deviceLanguageType", default)]
    device_language_type: Option<i32>,
    #[serde(rename = "miniMapConfig", default)]
    minimap_config: Option<i32>,
    #[serde(rename = "gammaValue", default)]
    gamma_value: SafeGammaField,
    #[serde(rename = "inputData", default)]
    input_data: Option<String>,
    #[serde(rename = "_overrideControllerMapKeyList", default)]
    override_controller_keys: Option<Vec<String>>,
    #[serde(rename = "_overrideControllerMapValueList", default)]
    override_controller_values: Option<Vec<String>>,
}

fn rewired_keyboard_element_id_to_vk(elem_id: i32) -> Option<u32> {
    match elem_id {
        1..=26 => Some(0x40 + elem_id as u32),        // A..Z
        27..=36 => Some(0x30 + (elem_id - 27) as u32), // 0..9
        37..=46 => Some(0x60 + (elem_id - 37) as u32), // Numpad 0..9
        54 => Some(0x20),                              // Space
        55 => Some(0x08),                              // Backspace
        56 => Some(0x09),                              // Tab
        58 => Some(0x0D),                              // Enter
        60 => Some(0x1B),                              // Esc
        66 => Some(0xDE),                              // OEM_7 (')
        71 => Some(0xBC),                              // OEM_COMMA (,)
        72 => Some(0xBD),                              // OEM_MINUS (-)
        73 => Some(0xBE),                              // OEM_PERIOD (.)
        74 => Some(0xBF),                              // OEM_2 (/)
        76 => Some(0xBA),                              // OEM_1 (;)
        78 => Some(0xBB),                              // OEM_PLUS (=)
        82 => Some(0xDB),                              // OEM_4 ([)
        83 => Some(0xDC),                              // OEM_5 (\)
        84 => Some(0xDD),                              // OEM_6 (])
        87 => Some(0xC0),                              // OEM_3 (`)
        88 => Some(0x2E),                              // Delete
        89 => Some(0x26),                              // Up
        90 => Some(0x28),                              // Down
        91 => Some(0x27),                              // Right
        92 => Some(0x25),                              // Left
        93 => Some(0x2D),                              // Insert
        94 => Some(0x24),                              // Home
        95 => Some(0x23),                              // End
        96 => Some(0x21),                              // PageUp
        97 => Some(0x22),                              // PageDown
        98..=109 => Some(0x70 + (elem_id - 98) as u32), // F1..F12
        _ => None,
    }
}

fn parse_rewired_keyboard_map_open_vk(xml: &str) -> Option<u32> {
    let mut rest = xml;
    for _ in 0..MAX_ACTION_ELEMENT_MAPS {
        let start = rest.find("<ActionElementMap")?;
        rest = &rest[start + "<ActionElementMap".len()..];
        let end = rest.find("</ActionElementMap>")?;
        let block = &rest[..end];
        rest = &rest[end + "</ActionElementMap>".len()..];

        let action_id = extract_xml_tag_value(block, "actionId")
            .and_then(|s| s.parse::<i32>().ok());
        if action_id != Some(REWIRED_ACTION_ID_MAP) {
            continue;
        }
        if let Some(elem_id) = extract_xml_tag_value(block, "elementIdentifierId")
            .and_then(|s| s.parse::<i32>().ok())
            && let Some(vk) = rewired_keyboard_element_id_to_vk(elem_id)
        {
            return Some(vk);
        }
    }
    None
}

fn extract_map_open_vk_from_controller_overrides(
    keys: Option<&[String]>,
    values: Option<&[String]>,
) -> Option<u32> {
    let (keys, values) = (keys?, values?);
    if keys.len() != values.len() {
        return None;
    }
    let mut fallback_vk: Option<u32> = None;
    for (key, xml) in keys
        .iter()
        .zip(values.iter())
        .take(MAX_OVERRIDE_CONTROLLER_ENTRIES)
    {
        if !key.starts_with("OverrideControllerMap__")
            || xml.len() > MAX_OVERRIDE_XML_BYTES
            || !xml.contains("<KeyboardMap")
        {
            continue;
        }
        let Some(vk) = parse_rewired_keyboard_map_open_vk(xml) else {
            continue;
        };
        let is_primary = extract_xml_tag_value(xml, "enabled")
            .is_none_or(|v| !v.eq_ignore_ascii_case("false"))
            && extract_xml_tag_value(xml, "categoryId") == Some("0")
            && extract_xml_tag_value(xml, "layoutId") == Some("0");
        if is_primary {
            return Some(vk);
        }
        if fallback_vk.is_none() {
            fallback_vk = Some(vk);
        }
    }
    fallback_vk
}

fn extract_map_open_vk_from_input_data(input_data: Option<&str>) -> Option<u32> {
    let raw = input_data?;
    if raw.is_empty() || raw.len() > MAX_INPUT_DATA_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    #[derive(Deserialize)]
    struct RawInputDataAllowlist {
        #[serde(rename = "mapOpenVk", alias = "map_open_vk", default)]
        map_open_vk: Option<u32>,
    }
    let parsed: RawInputDataAllowlist = serde_json::from_str(raw).ok()?;
    parsed.map_open_vk.filter(|&vk| (0x08..=0xFE).contains(&vk))
}

/// Strictly parses allowlisted non-PII technical preferences from raw `GENERAL_DATA*` bytes.
///
/// Rejects empty or `> 512 KiB` buffers, strips trailing NULs, enforces strict UTF-8,
/// deserializes directly into an allowlist-only private struct, and discards all other keys.
pub fn parse_genshin_display_prefs_json(raw: &[u8]) -> Option<GenshinDisplayPrefs> {
    if raw.is_empty() || raw.len() > MAX_GENERAL_DATA_BYTES {
        return None;
    }
    let last_non_nul = raw.iter().rposition(|&b| b != 0)?;
    let text = std::str::from_utf8(&raw[..=last_non_nul]).ok()?;
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let parsed: RawGeneralDataAllowlist = serde_json::from_str(text).ok()?;
    let map_open_vk = extract_map_open_vk_from_controller_overrides(
        parsed.override_controller_keys.as_deref(),
        parsed.override_controller_values.as_deref(),
    )
    .or_else(|| extract_map_open_vk_from_input_data(parsed.input_data.as_deref()));

    Some(GenshinDisplayPrefs {
        device_language_type: parsed.device_language_type,
        minimap_config: parsed.minimap_config,
        gamma_value: parsed.gamma_value.0,
        map_open_vk,
    })
}

struct ZeroizingBytes(Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // SAFETY: `byte` is a valid aligned mutable reference inside `self.0`.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

fn read_general_data_from_hkcu_subkey(subkey: &str) -> Option<GenshinDisplayPrefs> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    // SAFETY: `subkey_w` is NUL-terminated; strictly read-only `KEY_READ`; closed by `HkeyGuard`.
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return None;
    }
    let _guard = HkeyGuard(hkey);

    let mut name_buf = [0u16; 256];
    for index in 0..MAX_GENERAL_DATA_ENUM_VALUES {
        let mut name_len = name_buf.len() as u32;
        let mut reg_type = 0u32;
        let mut data_len = 0u32;
        // SAFETY: `hkey` is open; querying value name, type, and byte length without reading data.
        let status = unsafe {
            RegEnumValueW(
                hkey,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut reg_type),
                None,
                Some(&mut data_len),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status == ERROR_MORE_DATA {
            continue;
        }
        if status.is_err() {
            break;
        }
        if reg_type != REG_BINARY.0
            || data_len == 0
            || (data_len as usize) > MAX_GENERAL_DATA_BYTES
        {
            continue;
        }

        let valid_name_len = (name_len as usize).min(name_buf.len() - 1);
        let value_name = String::from_utf16_lossy(&name_buf[..valid_name_len]);
        if !value_name.starts_with("GENERAL_DATA") {
            continue;
        }

        let mut val_w: Vec<u16> = Vec::with_capacity(valid_name_len + 1);
        val_w.extend_from_slice(&name_buf[..valid_name_len]);
        val_w.push(0);

        let mut query_type = REG_VALUE_TYPE::default();
        let mut exact_bytes = 0u32;
        // SAFETY: Re-querying exact size of the matched `GENERAL_DATA*` binary value.
        let size_res = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut query_type),
                None,
                Some(&mut exact_bytes),
            )
        };
        if size_res.is_err()
            || query_type != REG_BINARY
            || exact_bytes == 0
            || (exact_bytes as usize) > MAX_GENERAL_DATA_BYTES
        {
            continue;
        }

        let mut raw_buf = ZeroizingBytes(vec![0u8; exact_bytes as usize]);
        let mut actual_bytes = exact_bytes;
        // SAFETY: `raw_buf.0` has capacity `actual_bytes` bytes; `ZeroizingBytes` wipes on drop.
        let read_res = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut query_type),
                Some(raw_buf.0.as_mut_ptr()),
                Some(&mut actual_bytes),
            )
        };
        if read_res.is_err() || query_type != REG_BINARY {
            continue;
        }
        let used = (actual_bytes as usize).min(raw_buf.0.len());
        let parsed = parse_genshin_display_prefs_json(&raw_buf.0[..used]);
        drop(raw_buf);

        if let Some(prefs) = parsed
            && prefs.has_any_field()
        {
            return Some(prefs);
        }
    }
    None
}

/// Reads Genshin Impact's non-PII technical preferences (`GENERAL_DATA*`) read-only from HKCU.
///
/// Checks `Cognosphere\Genshin Impact`, `miHoYo\Genshin Impact`, and `miHoYo\原神` in order.
/// Raw registry bytes are wiped before deallocation and never logged or returned.
pub fn read_genshin_display_prefs() -> Option<GenshinDisplayPrefs> {
    for subkey in GENSHIN_PREFS_REGISTRY_SUBKEYS {
        if let Some(prefs) = read_general_data_from_hkcu_subkey(subkey) {
            return Some(prefs);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(tag: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_win32_gs_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn uipi_checks_handle_invalid_hwnd_and_all_reason_branches() {
        let _self_elev = is_process_elevated();
        assert_eq!(is_hwnd_elevated(0), None);
        assert_eq!(is_hwnd_elevated(-42), None);

        let none_status = check_uipi_status(None);
        assert!(!none_status.uipi_blocked);
        assert!(!none_status.needs_elevation);
        assert_eq!(none_status.reason, "No game window handle provided.");

        let zero_status = check_uipi_status(Some(0));
        assert!(!zero_status.uipi_blocked);
        assert_eq!(zero_status.reason, "No game window handle provided.");

        let mismatch = evaluate_uipi_status(false, Some(1234), Some(true));
        assert!(mismatch.uipi_blocked);
        assert!(mismatch.needs_elevation);
        assert!(mismatch.mismatch);
        assert!(mismatch.reason.contains("elevated (Administrator)"));

        let matching = evaluate_uipi_status(false, Some(1234), Some(false));
        assert!(!matching.uipi_blocked);
        assert!(!matching.needs_elevation);
        assert_eq!(matching.reason, "OK");

        let unknown = evaluate_uipi_status(false, Some(1234), None);
        assert!(!unknown.uipi_blocked);
        assert_eq!(unknown.reason, "Unable to determine game process elevation.");
    }

    #[test]
    fn find_genshin_executable_with_follows_priority_and_exe_order() {
        let base = make_temp_dir("hoyoplay");
        let global_dir = base.join("global");
        let cn_dir = base.join("cn");
        std::fs::create_dir_all(&global_dir).expect("global dir");
        std::fs::create_dir_all(&cn_dir).expect("cn dir");

        let global_exe = global_dir.join("GenshinImpact.exe");
        let cn_exe = cn_dir.join("YuanShen.exe");
        std::fs::write(&cn_exe, b"stub").expect("write cn");

        // When only hk4e_cn has a valid exe, fallback finds YuanShen.exe.
        let found_cn = find_genshin_executable_with(|subkey| match subkey {
            s if s.ends_with("hk4e_global") => Some(global_dir.to_string_lossy().into_owned()),
            s if s.ends_with("hk4e_cn") => Some(cn_dir.to_string_lossy().into_owned()),
            _ => None,
        });
        assert_eq!(found_cn.as_deref(), Some(cn_exe.as_path()));

        // When hk4e_global exists too, global wins priority.
        std::fs::write(&global_exe, b"stub").expect("write global");
        let found_global = find_genshin_executable_with(|subkey| match subkey {
            s if s.ends_with("hk4e_global") => Some(global_dir.to_string_lossy().into_owned()),
            s if s.ends_with("hk4e_cn") => Some(cn_dir.to_string_lossy().into_owned()),
            _ => None,
        });
        assert_eq!(found_global.as_deref(), Some(global_exe.as_path()));

        // Missing files return None cleanly.
        let found_none = find_genshin_executable_with(|_| Some(base.join("missing").to_string_lossy().into_owned()));
        assert_eq!(found_none, None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn launch_genshin_borderless_dry_run_and_reexports_work() {
        let layout = compute_ui_layout(1920, 1080, false).expect("reexported compute_ui_layout");
        assert_eq!(layout.aspect_label, AspectLabel::Ratio16x9);

        let fake_exe = r"D:\FakeGame\GenshinImpact.exe";
        let res = launch_genshin_borderless(Some(1920), Some(1080), Some(fake_exe), true);
        assert!(res.ok);
        assert!(res.dry_run);
        assert_eq!(res.exe_path.as_deref(), Some(fake_exe));
        assert_eq!(res.pid, None);
        assert_eq!(res.error, None);
        assert_eq!(
            res.cmd,
            vec![
                fake_exe,
                "-popupwindow",
                "-screen-fullscreen",
                "0",
                "-screen-width",
                "1920",
                "-screen-height",
                "1080",
            ]
        );

        let invalid_dims = launch_genshin_borderless(Some(0), Some(1080), Some(fake_exe), true);
        assert!(!invalid_dims.ok);
        assert!(invalid_dims.error.is_some());
    }

    #[test]
    fn refresh_exclude_from_capture_toggles_wda_on_real_window_and_rejects_zero() {
        assert!(!refresh_exclude_from_capture(0, true));
        assert!(!refresh_exclude_from_capture(-1, false));
        assert_eq!(get_window_display_affinity(0), None);

        let class_w: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let title_w: Vec<u16> = "gh_wda_test\0".encode_utf16().collect();
        // SAFETY: Creating a hidden top-level tool window owned by the current process for WDA test.
        let hmod = unsafe { GetModuleHandleW(None).expect("GetModuleHandleW") };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                0,
                0,
                16,
                16,
                None,
                None,
                Some(hmod.into()),
                Some(null_mut()),
            )
            .expect("CreateWindowExW")
        };
        let raw_hwnd = hwnd.0 as isize;

        assert!(refresh_exclude_from_capture(raw_hwnd, true));
        assert_eq!(
            get_window_display_affinity(raw_hwnd),
            Some(gh_core::WDA_EXCLUDEFROMCAPTURE)
        );

        assert!(refresh_exclude_from_capture(raw_hwnd, false));
        assert_eq!(
            get_window_display_affinity(raw_hwnd),
            Some(gh_core::WDA_NONE)
        );

        // SAFETY: Destroying the test window created above.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn quote_win32_arg_matches_msvcrt_rules() {
        assert_eq!(quote_win32_arg(""), r#""""#);
        assert_eq!(quote_win32_arg("--no-elevate"), "--no-elevate");
        assert_eq!(
            quote_win32_arg(r"C:\App Dir\cfg.json"),
            r#""C:\App Dir\cfg.json""#
        );
        assert_eq!(quote_win32_arg("tab\targ"), "\"tab\targ\"");
        assert_eq!(quote_win32_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_win32_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_win32_arg(r"C:\My Folder\"), r#""C:\My Folder\\""#);
    }

    #[test]
    fn elevated_task_relaunch_guards_args_run_level_and_exe_match() {
        assert!(can_use_elevated_task_for_args::<&str>(&[]));
        assert!(can_use_elevated_task_for_args(&["--minimized"]));
        assert!(can_use_elevated_task_for_args(&["--MINIMIZED"]));
        assert!(!can_use_elevated_task_for_args(&["--port", "9999"]));
        assert!(!can_use_elevated_task_for_args(&["--minimized", "--no-mutex"]));

        let installed = Path::new(r"C:\Program Files\Genshin Helper\GenshinHelper.exe");
        let dev_bin = Path::new(r"X:\CargoTarget\Genshin-Helper\release\GenshinHelper.exe");

        let xml_ok = br#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2">
  <Principals><Principal><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Actions><Exec>
    <Command>"C:\Program Files\Genshin Helper\GenshinHelper.exe"</Command>
    <Arguments>--minimized</Arguments>
  </Exec></Actions>
</Task>"#;
        assert!(scheduled_task_xml_matches_elevated_exe(xml_ok, installed));
        assert!(!scheduled_task_xml_matches_elevated_exe(xml_ok, dev_bin));

        // UTF-16LE with BOM + entity-escaped ampersand in path
        let utf16_str = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
            "<Task><Principals><Principal><RunLevel>HighestAvailable</RunLevel></Principal></Principals>",
            "<Actions><Exec><Command>&quot;C:\\Apps &amp; Tools\\GenshinHelper.exe&quot;</Command></Exec></Actions></Task>"
        );
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for u in utf16_str.encode_utf16() {
            utf16_bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert!(scheduled_task_xml_matches_elevated_exe(
            &utf16_bytes,
            Path::new(r"c:\apps & tools\genshinhelper.exe"),
        ));

        // Non-elevated LeastPrivilege task must be rejected
        let xml_least = br#"<Task>
  <Principals><Principal><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Actions><Exec><Command>"C:\Program Files\Genshin Helper\GenshinHelper.exe"</Command></Exec></Actions>
</Task>"#;
        assert!(!scheduled_task_xml_matches_elevated_exe(xml_least, installed));
    }

    #[test]
    fn trusted_genshin_publisher_and_exe_verification_reject_hijacks() {
        assert!(is_trusted_genshin_publisher(
            "CN=COGNOSPHERE PTE. LTD., O=COGNOSPHERE PTE. LTD., L=Singapore, C=SG"
        ));
        assert!(is_trusted_genshin_publisher(
            r#"CN="miHoYo Co.,Ltd.", O="miHoYo Co.,Ltd.", L=Shanghai, C=CN"#
        ));
        assert!(is_trusted_genshin_publisher(
            r#"CN="Shanghai miHoYo YingTie Technology Co., Ltd.""#
        ));
        assert!(!is_trusted_genshin_publisher("OU=Cognosphere, CN=Evil Signer"));
        assert!(!is_trusted_genshin_publisher("CN=Evil Cognosphere"));
        assert!(!is_trusted_genshin_publisher("CN=CognosphereEvil"));
        assert!(!is_trusted_genshin_publisher("CN=Microsoft Corporation"));
        assert!(!is_trusted_genshin_publisher(""));

        let base = make_temp_dir("trust_exe");
        let data_dir = base.join("GenshinImpact_Data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");

        // 1. Non-Genshin executable name rejected
        let notepad_fake = base.join("notepad.exe");
        std::fs::write(&notepad_fake, b"stub").expect("write notepad");
        let err_name = verify_and_lock_trusted_genshin_exe(&notepad_fake).unwrap_err();
        assert!(err_name.contains("filename"), "got {err_name}");

        // 2. Unsigned GenshinImpact.exe rejected
        let unsigned_exe = base.join("GenshinImpact.exe");
        std::fs::write(&unsigned_exe, b"MZ-not-signed").expect("write fake exe");
        let err_sig = verify_and_lock_trusted_genshin_exe(&unsigned_exe).unwrap_err();
        assert!(
            err_sig.contains("unsigned")
                || err_sig.contains("unrecognized")
                || err_sig.contains("Authenticode"),
            "got {err_sig}"
        );

        // 3. Missing *_Data directory rejected
        let isolated = make_temp_dir("no_data");
        let isolated_exe = isolated.join("GenshinImpact.exe");
        std::fs::write(&isolated_exe, b"MZ-stub").expect("write isolated");
        let err_data = verify_and_lock_trusted_genshin_exe(&isolated_exe).unwrap_err();
        assert!(err_data.contains("_Data"), "got {err_data}");

        // 4. Explicit notepad.exe via live launch_genshin_borderless is rejected without spawning
        let res_notepad = launch_genshin_borderless(
            Some(1920),
            Some(1080),
            Some(r"C:\Windows\System32\notepad.exe"),
            false,
        );
        assert!(!res_notepad.ok);
        assert!(res_notepad.pid.is_none());
        assert!(res_notepad.exe_path.is_none());
        assert!(res_notepad.error.is_some());

        // 5. Embedded-signed non-Cognosphere binary disguised as GenshinImpact.exe fails publisher check
        let signed_non_genshin = [
            Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            Path::new(r"C:\Windows\explorer.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file() && matches!(crate::authenticode::verify_authenticode_signature(p), AuthenticodeStatus::Valid { .. }));
        if let Some(src_exe) = signed_non_genshin {
            let copy_dir = make_temp_dir("signed_disguise");
            std::fs::create_dir_all(copy_dir.join("GenshinImpact_Data")).unwrap();
            let disguised = copy_dir.join("GenshinImpact.exe");
            std::fs::copy(src_exe, &disguised).unwrap();
            let err_pub = verify_and_lock_trusted_genshin_exe(&disguised).unwrap_err();
            assert!(
                err_pub.contains("untrusted Genshin executable signer"),
                "expected untrusted signer error, got {err_pub}"
            );
            let _ = std::fs::remove_dir_all(&copy_dir);
        }

        // 6. If a real Genshin Impact installation is present on this machine, verify it passes read-only
        if let Some(real_exe) = find_genshin_executable() {
            let (_canon, locks) = verify_and_lock_trusted_genshin_exe(&real_exe)
                .expect("installed real Genshin executable should pass verification");
            drop(locks);
        }

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&isolated);
    }

    #[test]
    fn verify_and_lock_rejects_junctions_sidecars_and_untrusted_plugin_dlls() {
        let root = make_temp_dir("verify_extras");

        // 1. Pre-canonical junction in path must fail before canonicalize() strips it.
        let real_game = root.join("real_game");
        std::fs::create_dir_all(real_game.join("GenshinImpact_Data")).unwrap();
        std::fs::write(real_game.join("GenshinImpact.exe"), b"MZ-unsigned").unwrap();
        let junction_game = root.join("junction_game");
        let j_status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction_game)
            .arg(&real_game)
            .output()
            .expect("mklink /J");
        assert!(j_status.status.success(), "mklink failed: {j_status:?}");
        let err_j = verify_and_lock_trusted_genshin_exe(&junction_game.join("GenshinImpact.exe"))
            .unwrap_err();
        assert!(
            err_j.contains("reparse") || err_j.contains("junction"),
            "expected pre-canonical junction rejection, got {err_j}"
        );
        let _ = std::fs::remove_dir(&junction_game);

        // 2. Redirection sidecars (.local, .manifest, .config) rejected.
        for suffix in ["local", "manifest", "config"] {
            let sidecar_dir = root.join(format!("sidecar_{suffix}"));
            std::fs::create_dir_all(sidecar_dir.join("GenshinImpact_Data")).unwrap();
            let exe = sidecar_dir.join("GenshinImpact.exe");
            std::fs::write(&exe, b"MZ-stub").unwrap();
            std::fs::write(sidecar_dir.join(format!("GenshinImpact.exe.{suffix}")), b"<cfg/>")
                .unwrap();
            let err = verify_and_lock_trusted_genshin_exe(&exe).unwrap_err();
            assert!(
                err.contains("sidecar"),
                "expected sidecar error for .{suffix}, got {err}"
            );
        }

        // 3. Direct verify_and_lock_trusted_dll rejects unsigned and non-HoYoverse signed DLLs.
        let unsigned_dll = root.join("unsigned_plugin.dll");
        std::fs::write(&unsigned_dll, b"MZ-not-signed").unwrap();
        let err_u = verify_and_lock_trusted_dll(&unsigned_dll, "game Plugins").unwrap_err();
        assert!(
            err_u.contains("unsigned") || err_u.contains("untrusted"),
            "got {err_u}"
        );

        let signed_non_genshin = [
            Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            Path::new(r"C:\Windows\explorer.exe"),
        ]
        .into_iter()
        .find(|p| {
            p.is_file()
                && matches!(
                    crate::authenticode::verify_authenticode_signature(p),
                    AuthenticodeStatus::Valid { .. }
                )
        });
        if let Some(src_bin) = signed_non_genshin {
            let disguised_dll = root.join("dxgi.dll");
            std::fs::copy(src_bin, &disguised_dll).unwrap();
            let err_pub = verify_and_lock_trusted_dll(&disguised_dll, "game directory")
                .unwrap_err();
            assert!(
                err_pub.contains("untrusted game directory DLL signer"),
                "got {err_pub}"
            );
        }

        // 4. find_genshin_executable_with ignores UNC paths.
        assert!(
            find_genshin_executable_with(|_| Some(r"\\attacker\share\Genshin".to_owned()))
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn token_spawn_flags_and_win32_error_extraction() {
        const CREATE_NEW_CONSOLE_BIT: u32 = 0x0000_0010;
        assert_eq!(TOKEN_SPAWN_CREATION_FLAGS.0 & DETACHED_PROCESS, 0);
        assert_eq!(TOKEN_SPAWN_CREATION_FLAGS.0 & CREATE_NEW_CONSOLE_BIT, 0);

        let err_invalid_param = windows::core::Error::from_hresult(HRESULT::from_win32(87));
        assert_eq!(extract_win32_error_code(&err_invalid_param), 87);

        let err_elev = windows::core::Error::from_hresult(HRESULT::from_win32(
            ERROR_ELEVATION_REQUIRED.0,
        ));
        assert_eq!(extract_win32_error_code(&err_elev), 740);
    }

    #[test]
    fn spawn_trusted_genshin_process_with_fallback_matrix() {
        // 1. Elevated + token spawn succeeds -> returns WithHandle, COM fallback skipped.
        let mut com_called = false;
        let out = spawn_trusted_genshin_process_with(
            true,
            || Ok((4242, HANDLE(0x1234 as *mut c_void))),
            || {
                com_called = true;
                Ok(())
            },
            || unreachable!("direct spawn must not run when elevated"),
            || unreachable!("shell execute must not run when elevated"),
        )
        .expect("elevated token ok");
        assert!(!com_called);
        assert!(matches!(
            out,
            LaunchModeOutcome::WithHandle {
                pid: 4242,
                handle_raw: 0x1234
            }
        ));

        // 2. Elevated + ERROR_ELEVATION_REQUIRED (740) -> Explorer COM -> ExplorerShell.
        let mut com_called = false;
        let out = spawn_trusted_genshin_process_with(
            true,
            || Err((Some(ERROR_ELEVATION_REQUIRED.0), "need elevation".to_owned())),
            || {
                com_called = true;
                Ok(())
            },
            || unreachable!(),
            || unreachable!(),
        )
        .expect("elevated 740 com fallback");
        assert!(com_called);
        assert!(matches!(out, LaunchModeOutcome::ExplorerShell));

        // 3. Elevated + ERROR_SERVICE_DISABLED (1058, seclogon off) -> Explorer COM -> ExplorerShell.
        let mut com_called = false;
        let out = spawn_trusted_genshin_process_with(
            true,
            || Err((Some(1058), "seclogon disabled".to_owned())),
            || {
                com_called = true;
                Ok(())
            },
            || unreachable!(),
            || unreachable!(),
        )
        .expect("elevated 1058 com fallback");
        assert!(com_called);
        assert!(matches!(out, LaunchModeOutcome::ExplorerShell));

        // 4. Elevated + ERROR_ELEVATION_REQUIRED + COM fails -> returns com_err directly.
        let err = spawn_trusted_genshin_process_with(
            true,
            || Err((Some(ERROR_ELEVATION_REQUIRED.0), "need elevation".to_owned())),
            || Err("com broken".to_owned()),
            || unreachable!(),
            || unreachable!(),
        )
        .expect_err("elevated 740 com error");
        assert_eq!(err, "com broken");

        // 5. Elevated + non-740 error + COM fails -> returns combined error with both messages.
        let err = spawn_trusted_genshin_process_with(
            true,
            || Err((Some(87), "token invalid param".to_owned())),
            || Err("com broken".to_owned()),
            || unreachable!(),
            || unreachable!(),
        )
        .expect_err("elevated non-740 + com error");
        assert!(err.contains("token invalid param"), "got {err}");
        assert!(err.contains("com broken"), "got {err}");

        // 6. Non-elevated + direct spawn hits 740 -> ShellExecuteW -> ExplorerShell.
        let mut shell_called = false;
        let out = spawn_trusted_genshin_process_with(
            false,
            || unreachable!("token spawn must not run when non-elevated"),
            || unreachable!("explorer COM must not run when non-elevated"),
            || Err(std::io::Error::from_raw_os_error(
                ERROR_ELEVATION_REQUIRED.0 as i32,
            )),
            || {
                shell_called = true;
                Ok(())
            },
        )
        .expect("non-elevated 740 shell fallback");
        assert!(shell_called);
        assert!(matches!(out, LaunchModeOutcome::ExplorerShell));

        // 7. Non-elevated + direct spawn hits ENOENT (2) -> returns direct error, skips ShellExecuteW.
        let mut shell_called = false;
        let err = spawn_trusted_genshin_process_with(
            false,
            || unreachable!(),
            || unreachable!(),
            || Err(std::io::Error::from_raw_os_error(2)),
            || {
                shell_called = true;
                Ok(())
            },
        )
        .expect_err("non-elevated enoent error");
        assert!(!shell_called);
        assert!(err.contains("Failed to spawn Genshin executable:"), "got {err}");
    }

    #[test]
    fn explorer_shell_dispatch_com_chain_resolves_when_desktop_present() {
        // SAFETY: `GetShellWindow` is thread-safe and returns null when no desktop shell is present.
        if unsafe { GetShellWindow() }.0.is_null() {
            return;
        }
        // SAFETY: Initializes STA COM for this test thread; balanced by `ComApartmentGuard` on S_OK/S_FALSE.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let _com_guard = if hr.is_ok() {
            Some(ComApartmentGuard)
        } else {
            None
        };
        {
            // SAFETY: COM apartment is active above and any returned `IShellDispatch2` drops before `_com_guard`.
            let res = unsafe { acquire_explorer_shell_dispatch_in_apartment() };
            if let Err(err) = res {
                panic!("Explorer ShellWindows -> IShellDispatch2 COM chain failed: {err}");
            }
        }
    }

    #[test]
    fn parse_genshin_display_prefs_strips_pii_and_extracts_technical_fields() {
        let payload = concat!(
            r#"{"curAccountName":"secret_user@example.com","#,
            r#""targetUID":"899999999","#,
            r#""deviceUUID":"uuid-sensitive-1234","#,
            r#""deviceID":"dev-sensitive-5678","#,
            r#""deviceLanguageType":12,"#,
            r#""miniMapConfig":0,"#,
            r#""gammaValue":"2.200000047683716","#,
            r#""inputData":"{\"mouseSenseIndex\":2}"}"#,
            "\0\0\0"
        );
        let prefs = parse_genshin_display_prefs_json(payload.as_bytes())
            .expect("valid GENERAL_DATA payload must parse");
        assert_eq!(prefs.device_language_type, Some(12));
        assert_eq!(prefs.bcp47_ocr_tag(), Some("vi-VN"));
        assert_eq!(prefs.minimap_config, Some(0));
        assert_eq!(prefs.minimap_is_follow_view(), Some(true));
        assert!(prefs.gamma_value.is_some_and(|g| (g - 2.2).abs() < 1e-4));
        assert!(!prefs.gamma_is_non_default());
        assert_eq!(prefs.map_open_vk, None);

        let dbg = format!("{prefs:?}");
        let ser = serde_json::to_string(&prefs).expect("serialize prefs");
        for needle in [
            "secret_user",
            "899999999",
            "uuid-sensitive",
            "dev-sensitive",
            "curAccountName",
            "targetUID",
            "deviceUUID",
            "deviceID",
        ] {
            assert!(!dbg.contains(needle), "Debug leaked PII marker {needle}");
            assert!(!ser.contains(needle), "JSON leaked PII marker {needle}");
        }
    }

    #[test]
    fn parse_genshin_display_prefs_validates_gamma_bounds_sizes_and_utf8() {
        // Numeric gamma (default vs non-default)
        let num_default = parse_genshin_display_prefs_json(br#"{"gammaValue":2.2}"#).unwrap();
        assert!(!num_default.gamma_is_non_default());
        let num_high = parse_genshin_display_prefs_json(br#"{"gammaValue":2.5}"#).unwrap();
        assert!(num_high.gamma_is_non_default());
        let int_gamma = parse_genshin_display_prefs_json(br#"{"gammaValue":2}"#).unwrap();
        assert_eq!(int_gamma.gamma_value, Some(2.0));
        assert!(int_gamma.gamma_is_non_default());

        // Inclusive range endpoints [0.5, 4.0]
        assert_eq!(
            parse_genshin_display_prefs_json(br#"{"gammaValue":0.5}"#)
                .unwrap()
                .gamma_value,
            Some(0.5)
        );
        assert_eq!(
            parse_genshin_display_prefs_json(br#"{"gammaValue":"4.0"}"#)
                .unwrap()
                .gamma_value,
            Some(4.0)
        );

        // NaN / Inf / out-of-range / non-numeric string rejected cleanly without dropping other fields
        for bad_gamma in [
            br#"{"deviceLanguageType":1,"gammaValue":"NaN"}"#.as_slice(),
            br#"{"deviceLanguageType":1,"gammaValue":"Infinity"}"#.as_slice(),
            br#"{"deviceLanguageType":1,"gammaValue":"-inf"}"#.as_slice(),
            br#"{"deviceLanguageType":1,"gammaValue":0.49}"#.as_slice(),
            br#"{"deviceLanguageType":1,"gammaValue":4.01}"#.as_slice(),
            br#"{"deviceLanguageType":1,"gammaValue":"not-a-float"}"#.as_slice(),
        ] {
            let p = parse_genshin_display_prefs_json(bad_gamma).expect("struct still parses");
            assert_eq!(p.device_language_type, Some(1));
            assert_eq!(p.gamma_value, None, "bad gamma must become None");
            assert!(!p.gamma_is_non_default());
        }

        // Empty, all-NUL, invalid UTF-8, invalid JSON, and > 512 KiB rejected
        assert_eq!(parse_genshin_display_prefs_json(b""), None);
        assert_eq!(parse_genshin_display_prefs_json(b"\0\0\0"), None);
        assert_eq!(parse_genshin_display_prefs_json(&[0xFF, 0xFE, 0xFD]), None);
        assert_eq!(parse_genshin_display_prefs_json(b"{not json"), None);
        assert_eq!(parse_genshin_display_prefs_json(b"[1,2,3]"), None);

        let mut oversized = vec![b' '; MAX_GENERAL_DATA_BYTES + 1];
        oversized[0] = b'{';
        oversized[MAX_GENERAL_DATA_BYTES] = b'}';
        assert_eq!(parse_genshin_display_prefs_json(&oversized), None);
    }

    #[test]
    fn genshin_display_prefs_language_minimap_and_map_key_override_helpers() {
        let expected_langs = [
            (1, "en-US"),
            (2, "zh-CN"),
            (3, "zh-TW"),
            (4, "fr-FR"),
            (5, "de-DE"),
            (6, "es-ES"),
            (7, "pt-PT"),
            (8, "ru-RU"),
            (9, "ja-JP"),
            (10, "ko-KR"),
            (11, "th-TH"),
            (12, "vi-VN"),
            (13, "id-ID"),
            (14, "tr-TR"),
            (15, "it-IT"),
        ];
        for (code, tag) in expected_langs {
            let p = GenshinDisplayPrefs {
                device_language_type: Some(code),
                minimap_config: None,
                gamma_value: None,
                map_open_vk: None,
            };
            assert_eq!(p.bcp47_ocr_tag(), Some(tag));
        }
        for unknown in [None, Some(0), Some(-1), Some(99)] {
            let p = GenshinDisplayPrefs {
                device_language_type: unknown,
                minimap_config: unknown,
                gamma_value: None,
                map_open_vk: None,
            };
            assert_eq!(p.bcp47_ocr_tag(), None);
            if unknown == Some(0) {
                assert_eq!(p.minimap_is_follow_view(), Some(true));
            } else {
                assert_eq!(p.minimap_is_follow_view(), None);
            }
        }
        let lock_north = GenshinDisplayPrefs {
            device_language_type: None,
            minimap_config: Some(1),
            gamma_value: None,
            map_open_vk: None,
        };
        assert_eq!(lock_north.minimap_is_follow_view(), Some(false));

        // Rewired KeyboardMap override for ActionId::Map (2) -> Tab (elem 56 -> VK 0x09)
        let xml = r#"<KeyboardMap><enabled>true</enabled><categoryId>0</categoryId><layoutId>0</layoutId><ActionElementMap><actionId>2</actionId><elementIdentifierId>56</elementIdentifierId></ActionElementMap></KeyboardMap>"#;
        let with_override = serde_json::json!({
            "deviceLanguageType": 9,
            "miniMapConfig": 1,
            "_overrideControllerMapKeyList": ["OverrideControllerMap__Keyboard_0"],
            "_overrideControllerMapValueList": [xml],
        });
        let p_xml = parse_genshin_display_prefs_json(with_override.to_string().as_bytes())
            .expect("override xml");
        assert_eq!(p_xml.bcp47_ocr_tag(), Some("ja-JP"));
        assert_eq!(p_xml.minimap_is_follow_view(), Some(false));
        assert_eq!(p_xml.map_open_vk, Some(0x09));

        // Fallback inputData allowlist + >64 KiB cap safely ignored
        let with_input = serde_json::json!({
            "inputData": r#"{"mapOpenVk":77,"ignoredSecret":"x"}"#
        });
        let p_in = parse_genshin_display_prefs_json(with_input.to_string().as_bytes()).unwrap();
        assert_eq!(p_in.map_open_vk, Some(0x4D));

        let huge_input = serde_json::json!({
            "deviceLanguageType": 1,
            "inputData": "x".repeat(MAX_INPUT_DATA_BYTES + 16),
        });
        let p_huge = parse_genshin_display_prefs_json(huge_input.to_string().as_bytes()).unwrap();
        assert_eq!(p_huge.device_language_type, Some(1));
        assert_eq!(p_huge.map_open_vk, None);
    }

    #[test]
    fn scheduled_task_xml_has_enabled_logon_trigger_handles_variants() {
        let on = br#"<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers></Task>"#;
        assert!(scheduled_task_xml_has_enabled_logon_trigger(on));

        let off = br#"<Task><Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers></Task>"#;
        assert!(!scheduled_task_xml_has_enabled_logon_trigger(off));

        let self_close = br#"<Task><Triggers><LogonTrigger /></Triggers></Task>"#;
        assert!(scheduled_task_xml_has_enabled_logon_trigger(self_close));

        let omitted_enabled = br#"<Task><Triggers><LogonTrigger></LogonTrigger></Triggers></Task>"#;
        assert!(scheduled_task_xml_has_enabled_logon_trigger(omitted_enabled));

        let empty_triggers = br#"<Task><Triggers /></Task>"#;
        assert!(!scheduled_task_xml_has_enabled_logon_trigger(empty_triggers));

        let boot_only = br#"<Task><Triggers><BootTrigger><Enabled>true</Enabled></BootTrigger></Triggers></Task>"#;
        assert!(!scheduled_task_xml_has_enabled_logon_trigger(boot_only));

        let multi = br#"<Task><Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers></Task>"#;
        assert!(scheduled_task_xml_has_enabled_logon_trigger(multi));

        let mut utf16 = vec![0xFFu8, 0xFE];
        for unit in "<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers></Task>"
            .encode_utf16()
        {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(scheduled_task_xml_has_enabled_logon_trigger(&utf16));
    }

    #[test]
    fn autostart_reports_unsupported_when_not_installed() {
        let q = query_autostart_status(false);
        assert!(!q.supported);
        assert!(!q.enabled);
        assert_eq!(q.reason.as_deref(), Some("not_installed"));

        let s = set_autostart_enabled(false, true).expect("unsupported must return Ok");
        assert!(!s.supported);
        assert!(!s.enabled);
        assert_eq!(s.reason.as_deref(), Some("not_installed"));
    }

    #[test]
    fn schedule_service_com_read_only_smoke() {
        let res = with_schedule_service(|root| {
            // SAFETY: Valid COM apartment inside `with_schedule_service`; strictly read-only queries.
            unsafe {
                let mut tasks_args = [VariantGuard::i4(0)];
                let tasks = disp_call(root, "GetTasks", &mut tasks_args)?
                    .as_dispatch()
                    .ok_or_else(|| "GetTasks did not return IDispatch".to_owned())?;
                let count = disp_get(&tasks, "Count")?
                    .as_i4()
                    .ok_or_else(|| "Tasks.Count did not return integer".to_owned())?;
                if count >= 1 {
                    let mut item_args = [VariantGuard::i4(1)];
                    let first = disp_get_args(&tasks, "Item", &mut item_args)?
                        .as_dispatch()
                        .ok_or_else(|| "Tasks.Item(1) did not return IDispatch".to_owned())?;
                    let name = disp_get(&first, "Name")?.as_bstr().unwrap_or_default();
                    assert!(!name.is_empty(), "expected non-empty task name");
                }
                Ok(count)
            }
        });
        assert!(res.is_ok(), "Schedule.Service read-only COM smoke failed: {res:?}");
    }
}
