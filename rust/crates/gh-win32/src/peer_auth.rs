//! Windows loopback peer process identity and integrity-level inspection.
//!
//! Used by `gh-net::sync_server` (via callback injection from `gh-app`) to prevent
//! Medium-IL, Low-IL, AppContainer, or cross-user loopback peers from invoking
//! privileged routes when the desktop server is elevated or bound locally.

use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::Security::{
    EqualSid, GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    IsValidSid, PSID, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenIntegrityLevel, TokenIsAppContainer, TokenUser,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW,
    WTSFreeMemory,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;

/// Security identity attributes of a local process connecting over loopback TCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackPeerInfo {
    pub pid: u32,
    pub same_user_sid: bool,
    pub is_app_container: bool,
    pub is_low_integrity: bool,
    /// True when this process is a Chromium `NetworkServiceSandbox` LPAC child spawned from a
    /// non-sandboxed same-user parent running the exact same executable on disk.
    pub is_browser_network_service: bool,
    pub is_elevated: bool,
    pub exe_path: Option<PathBuf>,
    pub creation_time_100ns: Option<u64>,
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned Win32 kernel/token handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn query_token_info_words(
    token: HANDLE,
    class: windows::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> Option<Vec<u64>> {
    let mut needed = 0u32;
    // SAFETY: Queries exact byte length required for token information class.
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut needed) };
    if needed == 0 || needed > 64 * 1024 {
        return None;
    }
    let word_len = (needed as usize).div_ceil(size_of::<u64>()).max(1);
    let mut words = vec![0u64; word_len];
    let mut actual = 0u32;
    // SAFETY: `words` is 8-byte aligned (`Vec<u64>`) and provides at least `needed` writable bytes.
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some(words.as_mut_ptr().cast()),
            (words.len() * size_of::<u64>()) as u32,
            &mut actual,
        )
    }
    .ok()?;
    Some(words)
}

fn copy_sid_bytes(psid: PSID) -> Option<Vec<u8>> {
    if psid.0.is_null() {
        return None;
    }
    // SAFETY: Caller obtained `psid` from valid `TOKEN_USER` / `TOKEN_MANDATORY_LABEL`.
    if !unsafe { IsValidSid(psid) }.as_bool() {
        return None;
    }
    // SAFETY: `psid` was just verified valid by `IsValidSid`.
    let sid_len = unsafe { GetLengthSid(psid) } as usize;
    if sid_len == 0 || sid_len > 1024 {
        return None;
    }
    let mut out = vec![0u8; sid_len];
    // SAFETY: `psid` points to `sid_len` readable bytes inside `GetLengthSid` bounds.
    unsafe {
        std::ptr::copy_nonoverlapping(psid.0.cast::<u8>(), out.as_mut_ptr(), sid_len);
    }
    Some(out)
}

fn current_process_user_sid() -> Option<&'static [u8]> {
    static SELF_USER_SID: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    SELF_USER_SID
        .get_or_init(|| {
            let mut tok = HANDLE::default();
            // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for this process.
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) }.ok()?;
            let _tok_guard = HandleGuard(tok);
            let words = query_token_info_words(tok, TokenUser)?;
            // SAFETY: `words` is `Vec<u64>` populated by `GetTokenInformation(TokenUser)`.
            let tu = unsafe { &*(words.as_ptr().cast::<TOKEN_USER>()) };
            copy_sid_bytes(tu.User.Sid)
        })
        .as_deref()
}

fn query_handle_creation_time(proc_handle: HANDLE) -> Option<u64> {
    let mut ct = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `proc_handle` has `PROCESS_QUERY_LIMITED_INFORMATION` and pointers reference valid stack `FILETIME`s.
    unsafe { GetProcessTimes(proc_handle, &mut ct, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some((u64::from(ct.dwHighDateTime) << 32) | u64::from(ct.dwLowDateTime))
}

/// Queries the process creation timestamp in 100-nanosecond intervals since 1601-01-01 UTC
/// for PID-reuse validation in loopback peer verdict caches.
pub fn query_process_creation_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    // SAFETY: Opens read-only metadata handle; wrapped in `HandleGuard`.
    let proc_handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _proc_guard = HandleGuard(proc_handle);
    query_handle_creation_time(proc_handle)
}

fn query_process_exe_path(proc_handle: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is valid for `len` UTF-16 code units.
    unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    let actual = len as usize;
    if actual == 0 || actual > buf.len() {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..actual])))
}

fn same_canonical_exe(a: &Path, b: &Path) -> bool {
    if !a.is_file() || !b.is_file() {
        return false;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => {
            ca == cb
                || ca
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&cb.to_string_lossy())
        }
        _ => false,
    }
}

fn query_parent_pid(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    // SAFETY: Snapshot of current system processes; closed on drop by `HandleGuard`.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    if snap.is_invalid() {
        return None;
    }
    let _snap_guard = HandleGuard(snap);

    let mut pe = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `pe.dwSize` initialized to `size_of::<PROCESSENTRY32W>()`.
    if unsafe { Process32FirstW(snap, &mut pe) }.is_err() {
        return None;
    }
    loop {
        if pe.th32ProcessID == pid {
            let ppid = pe.th32ParentProcessID;
            return (ppid != 0 && ppid != pid).then_some(ppid);
        }
        // SAFETY: Advancing valid Toolhelp32 process snapshot.
        if unsafe { Process32NextW(snap, &mut pe) }.is_err() {
            return None;
        }
    }
}

fn parent_matches_browser_network_service(
    child_same_user_sid: bool,
    child_is_app_container: bool,
    child_ct: Option<u64>,
    child_exe: &Path,
    parent: &LoopbackPeerInfo,
) -> bool {
    if !child_same_user_sid || !child_is_app_container {
        return false;
    }
    if !parent.same_user_sid || parent.is_app_container || parent.is_low_integrity {
        return false;
    }
    // Guard against parent PID reuse: the parent must not have been created after its child.
    if let (Some(p_ct), Some(c_ct)) = (parent.creation_time_100ns, child_ct)
        && p_ct > c_ct
    {
        return false;
    }
    parent
        .exe_path
        .as_deref()
        .is_some_and(|p_exe| same_canonical_exe(child_exe, p_exe))
}

fn detect_browser_network_service(
    pid: u32,
    same_user_sid: bool,
    is_app_container: bool,
    creation_time_100ns: Option<u64>,
    exe_path: Option<&Path>,
) -> bool {
    if !same_user_sid || !is_app_container {
        return false;
    }
    let Some(child_exe) = exe_path else {
        return false;
    };
    if !child_exe.is_file() {
        return false;
    }
    let Some(parent_pid) = query_parent_pid(pid) else {
        return false;
    };
    let Some(parent_info) = inspect_process_identity_inner(parent_pid, false) else {
        return false;
    };
    parent_matches_browser_network_service(
        same_user_sid,
        is_app_container,
        creation_time_100ns,
        child_exe,
        &parent_info,
    )
}

/// Inspects a live Windows process's user SID, AppContainer flag, integrity level, elevation, and executable path.
pub fn inspect_process_identity(pid: u32) -> Option<LoopbackPeerInfo> {
    inspect_process_identity_inner(pid, true)
}

fn inspect_process_identity_inner(pid: u32, check_browser_ns: bool) -> Option<LoopbackPeerInfo> {
    if pid == 0 {
        return None;
    }

    // SAFETY: Opens read-only metadata handle; wrapped in `HandleGuard`.
    let proc_handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _proc_guard = HandleGuard(proc_handle);

    let creation_time_100ns = query_handle_creation_time(proc_handle);
    let exe_path = query_process_exe_path(proc_handle);

    let mut tok = HANDLE::default();
    // SAFETY: `proc_handle` is a valid process handle.
    unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut tok) }.ok()?;
    let _tok_guard = HandleGuard(tok);

    // 1. User SID comparison
    let self_sid = current_process_user_sid()?;
    let peer_user_words = query_token_info_words(tok, TokenUser)?;
    // SAFETY: `peer_user_words` was populated by `GetTokenInformation(TokenUser)`.
    let peer_tu = unsafe { &*(peer_user_words.as_ptr().cast::<TOKEN_USER>()) };
    let peer_sid = copy_sid_bytes(peer_tu.User.Sid)?;
    // SAFETY: Both SID byte slices were copied after `IsValidSid`.
    let same_user_sid = unsafe {
        EqualSid(
            PSID(self_sid.as_ptr() as *mut _),
            PSID(peer_sid.as_ptr() as *mut _),
        )
    }
    .is_ok();

    // 2. AppContainer check
    let mut app_container: u32 = 0;
    let mut ac_len: u32 = 0;
    // SAFETY: `app_container` is writable 4-byte `u32`.
    let is_app_container = unsafe {
        GetTokenInformation(
            tok,
            TokenIsAppContainer,
            Some((&mut app_container as *mut u32).cast()),
            size_of::<u32>() as u32,
            &mut ac_len,
        )
    }
    .is_ok()
        && app_container != 0;

    // 3. Integrity level (< Medium RID 0x2000 counts as low/untrusted integrity)
    let is_low_integrity = if let Some(il_words) = query_token_info_words(tok, TokenIntegrityLevel) {
        // SAFETY: `il_words` was populated by `GetTokenInformation(TokenIntegrityLevel)`.
        let tml = unsafe { &*(il_words.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
        let psid = tml.Label.Sid;
        if !psid.0.is_null() && unsafe { IsValidSid(psid) }.as_bool() {
            // SAFETY: `psid` is valid; count pointer points to at least 1 `u8`.
            let sub_count = unsafe { *GetSidSubAuthorityCount(psid) };
            if sub_count > 0 {
                // SAFETY: Index `sub_count - 1` is strictly within `0..sub_count`.
                let rid = unsafe { *GetSidSubAuthority(psid, u32::from(sub_count - 1)) };
                rid < SECURITY_MANDATORY_MEDIUM_RID
            } else {
                true
            }
        } else {
            true
        }
    } else {
        true
    };

    // 4. Elevation flag
    let mut elev = TOKEN_ELEVATION::default();
    let mut elev_len: u32 = 0;
    // SAFETY: `elev` matches `size_of::<TOKEN_ELEVATION>()` for `TokenElevation`.
    let is_elevated = unsafe {
        GetTokenInformation(
            tok,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut elev_len,
        )
    }
    .is_ok()
        && elev.TokenIsElevated != 0;

    let is_browser_network_service = check_browser_ns
        && detect_browser_network_service(
            pid,
            same_user_sid,
            is_app_container,
            creation_time_100ns,
            exe_path.as_deref(),
        );

    Some(LoopbackPeerInfo {
        pid,
        same_user_sid,
        is_app_container,
        is_low_integrity,
        is_browser_network_service,
        is_elevated,
        exe_path,
        creation_time_100ns,
    })
}

/// Logon session ids of `pids`, in the same order (`None` when a process is not listed).
///
/// Unlike `OpenProcess`, this also works for processes of another Windows account, which deny
/// `PROCESS_QUERY_LIMITED_INFORMATION` even to an elevated administrator without `SeDebugPrivilege`.
fn process_session_ids<const N: usize>(pids: [u32; N]) -> [Option<u32>; N] {
    let mut out = [None; N];
    // Fast in-kernel path: avoids TermService RPC for self and same-account processes.
    for (slot, &pid) in out.iter_mut().zip(pids.iter()) {
        if pid == 0 {
            continue;
        }
        let mut sid = 0u32;
        // SAFETY: `sid` is a valid writable `u32` out-parameter.
        if unsafe { ProcessIdToSessionId(pid, &mut sid) }.is_ok() {
            *slot = Some(sid);
        }
    }
    if out
        .iter()
        .zip(pids.iter())
        .all(|(slot, &pid)| pid == 0 || slot.is_some())
    {
        return out;
    }

    // Cross-account fallback (e.g. PID 4 System or a standard-user browser talking to an elevated
    // admin app): WTSEnumerateProcessesW talks to TermService and can fail transiently under heavy
    // process churn, so retry briefly only when the API call itself fails or returns empty.
    const MAX_WTS_ATTEMPTS: u32 = 5;
    for attempt in 0..MAX_WTS_ATTEMPTS {
        let mut info: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: On success `info` points to `count` entries owned by us until `WTSFreeMemory`.
        let ok = unsafe {
            WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count)
                .is_ok()
                && !info.is_null()
        };
        if ok && count > 0 {
            // SAFETY: `info` is non-null with `count` valid entries; freed right after the scan.
            unsafe {
                for entry in std::slice::from_raw_parts(info, count as usize) {
                    for (slot, &pid) in out.iter_mut().zip(pids.iter()) {
                        if slot.is_none() && pid != 0 && entry.ProcessId == pid {
                            *slot = Some(entry.SessionId);
                        }
                    }
                }
                WTSFreeMemory(info.cast());
            }
            break;
        }
        if !info.is_null() {
            // SAFETY: `WTSEnumerateProcessesW` allocated `info` even when `count == 0`.
            unsafe {
                WTSFreeMemory(info.cast());
            }
        }
        if attempt + 1 < MAX_WTS_ATTEMPTS {
            std::thread::sleep(std::time::Duration::from_millis(1u64 << attempt));
        }
    }
    out
}

/// True when `pid` runs in the same interactive logon session (same desktop) as this process,
/// whichever Windows account owns it.
pub fn is_process_in_current_session(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let [peer, own] = process_session_ids([pid, std::process::id()]);
    peer.is_some() && peer == own
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_lookup_covers_own_foreign_and_missing_processes() {
        let self_pid = std::process::id();
        assert!(is_process_in_current_session(self_pid));
        assert!(!is_process_in_current_session(0));
        assert!(!is_process_in_current_session(u32::MAX));

        // The System process (PID 4) belongs to another account and always lives in session 0.
        let [system, own] = process_session_ids([4, self_pid]);
        assert_eq!(system, Some(0));
        assert_eq!(is_process_in_current_session(4), own == Some(0));
    }

    #[test]
    fn session_lookup_remains_reliable_under_concurrent_load() {
        let self_pid = std::process::id();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        assert!(is_process_in_current_session(self_pid));
                        assert!(!is_process_in_current_session(u32::MAX));
                        let [system, own] = process_session_ids([4, self_pid]);
                        assert_eq!(system, Some(0));
                        assert!(own.is_some());
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("concurrent session lookup worker panicked");
        }
    }

    #[test]
    fn inspect_self_and_invalid_pids() {
        assert!(inspect_process_identity(0).is_none());
        assert!(inspect_process_identity(u32::MAX).is_none());

        let self_pid = std::process::id();
        let info = inspect_process_identity(self_pid).expect("current process inspectable");
        assert_eq!(info.pid, self_pid);
        assert!(info.same_user_sid);
        assert!(!info.is_app_container);
        assert!(!info.is_low_integrity);
        assert!(!info.is_browser_network_service);
        assert_eq!(
            info.is_elevated,
            crate::game_settings::is_process_elevated()
        );
        assert!(info.exe_path.is_some());
    }

    #[test]
    fn browser_network_service_parent_verification_rules() {
        let self_pid = std::process::id();
        let ppid = query_parent_pid(self_pid).expect("current test process has a parent PID");
        assert!(ppid != 0 && ppid != self_pid);
        assert_eq!(query_parent_pid(0), None);

        let self_exe = std::env::current_exe().expect("current exe");
        let other_exe = PathBuf::from(r"C:\Windows\System32\notepad.exe");
        let normal_parent = LoopbackPeerInfo {
            pid: 100,
            same_user_sid: true,
            is_app_container: false,
            is_low_integrity: false,
            is_browser_network_service: false,
            is_elevated: false,
            exe_path: Some(self_exe.clone()),
            creation_time_100ns: Some(1_000),
        };

        // Genuine LPAC NetworkService child (AppContainer + same user SID + matching Medium-IL parent)
        assert!(parent_matches_browser_network_service(
            true,
            true,
            Some(2_000),
            &self_exe,
            &normal_parent
        ));
        // Must never trust cross-user or non-AppContainer children
        assert!(!parent_matches_browser_network_service(
            false,
            true,
            Some(2_000),
            &self_exe,
            &normal_parent
        ));
        assert!(!parent_matches_browser_network_service(
            true,
            false,
            Some(2_000),
            &self_exe,
            &normal_parent
        ));
        // Sandboxed or cross-user parent must be rejected
        assert!(!parent_matches_browser_network_service(
            true,
            true,
            Some(2_000),
            &self_exe,
            &LoopbackPeerInfo {
                is_app_container: true,
                ..normal_parent.clone()
            }
        ));
        assert!(!parent_matches_browser_network_service(
            true,
            true,
            Some(2_000),
            &self_exe,
            &LoopbackPeerInfo {
                is_low_integrity: true,
                ..normal_parent.clone()
            }
        ));
        assert!(!parent_matches_browser_network_service(
            true,
            true,
            Some(2_000),
            &self_exe,
            &LoopbackPeerInfo {
                same_user_sid: false,
                ..normal_parent.clone()
            }
        ));
        // Parent created after child (PID reuse) must be rejected
        assert!(!parent_matches_browser_network_service(
            true,
            true,
            Some(500),
            &self_exe,
            &normal_parent
        ));
        // Different executable (e.g. UWP launched by svchost/explorer) must be rejected
        if other_exe.is_file() {
            assert!(!parent_matches_browser_network_service(
                true,
                true,
                Some(2_000),
                &self_exe,
                &LoopbackPeerInfo {
                    exe_path: Some(other_exe),
                    ..normal_parent
                }
            ));
        }
    }

    #[test]
    fn query_process_creation_time_returns_stable_nonzero_timestamp_for_self() {
        assert_eq!(query_process_creation_time(0), None);
        assert_eq!(query_process_creation_time(u32::MAX), None);

        let self_pid = std::process::id();
        let t1 = query_process_creation_time(self_pid).expect("self process creation time");
        let t2 = query_process_creation_time(self_pid).expect("repeated creation time");
        assert!(t1 > 0);
        assert_eq!(t1, t2);

        let info = inspect_process_identity(self_pid).expect("self identity");
        assert_eq!(info.creation_time_100ns, Some(t1));
    }
}
