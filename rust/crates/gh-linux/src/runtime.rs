//! Process runtime helpers: single-instance lock (flock on a per-user file) and env flags.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;

pub const DESKTOP_SANDBOX_ENV: &str = "GH_DESKTOP_SANDBOX";
pub const AUDIO_MUTE_ENV: &str = "GH_MUTE_AUDIO";

fn truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

pub fn desktop_sandbox_flag(raw: Option<&str>) -> bool {
    truthy(raw)
}

pub fn is_desktop_sandbox_env() -> bool {
    desktop_sandbox_flag(std::env::var(DESKTOP_SANDBOX_ENV).ok().as_deref())
}

pub fn audio_muted_flag(sandbox_raw: Option<&str>, mute_raw: Option<&str>) -> bool {
    truthy(sandbox_raw) || truthy(mute_raw)
}

pub fn is_audio_muted_env() -> bool {
    audio_muted_flag(
        std::env::var(DESKTOP_SANDBOX_ENV).ok().as_deref(),
        std::env::var(AUDIO_MUTE_ENV).ok().as_deref(),
    )
}

/// Lowers thread scheduling priority on Linux (`PRIO_PROCESS` with `who = 0` adjusts the
/// calling thread's nice value under Linux NPTL).
pub fn set_current_thread_priority(prio: gh_core::WorkerPriority) {
    let nice = match prio {
        gh_core::WorkerPriority::Normal => return,
        gh_core::WorkerPriority::BelowNormal => 5,
        gh_core::WorkerPriority::Lowest => 10,
    };
    // SAFETY: `setpriority(PRIO_PROCESS, 0, nice)` targets only the calling thread on Linux.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, nice);
    }
}

/// Windows needs a high-resolution timer period; Linux timers are already fine-grained.
#[derive(Debug, Default)]
pub struct HighResTimer {
    active: bool,
}

impl HighResTimer {
    pub const fn new() -> Self {
        Self { active: false }
    }
    pub const fn is_active(&self) -> bool {
        self.active
    }
    pub fn set(&mut self, on: bool) {
        self.active = on;
    }
}

/// `$XDG_RUNTIME_DIR` (per-user, 0700), else a private `genshin-helper` dir under
/// `$XDG_DATA_HOME` (`~/.local/share`) — never the shared, world-writable `/tmp`.
fn lock_dir() -> std::io::Result<PathBuf> {
    let env_dir = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = env_dir("XDG_RUNTIME_DIR") {
        return Ok(dir);
    }
    let data = env_dir("XDG_DATA_HOME")
        .or_else(|| env_dir("HOME").map(|h| h.join(".local/share")))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no XDG_RUNTIME_DIR or HOME"))?;
    let dir = data.join("genshin-helper");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

/// The lock name, honoring `GH_SINGLE_INSTANCE_MUTEX` for sandboxed black-box tests
/// (`tests/blackbox_contracts/sandbox.py`), like `gh-win32::runtime`.
pub fn resolve_mutex_name_from(env_override: Option<&str>) -> String {
    env_override
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(gh_core::SINGLE_INSTANCE_MUTEX)
        .to_owned()
}

pub fn resolve_mutex_name() -> String {
    resolve_mutex_name_from(std::env::var("GH_SINGLE_INSTANCE_MUTEX").ok().as_deref())
}

/// Single-instance guard: an exclusive `flock` on `<lock_dir>/<name>.lock`, released by the
/// kernel when the process exits, so a crash never leaves a stale lock.
#[derive(Debug)]
pub struct SingleInstanceMutex {
    _file: File,
    name: String,
}

impl SingleInstanceMutex {
    pub fn try_acquire(name: &str) -> std::io::Result<Option<Self>> {
        let safe: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        // No truncate (another instance holds it open) and no following a planted symlink.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(lock_dir()?.join(format!("{safe}.lock")))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file, name: name.to_owned() })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Up to 4 tries `retry_delay` apart plus a final one, calling `on_contended_first` once on
    /// the first contention (same schedule as `gh-win32::runtime`).
    pub fn acquire_with_takeover<F>(
        name: &str,
        retry_delay: Duration,
        mut on_contended_first: F,
    ) -> std::io::Result<Option<Self>>
    where
        F: FnMut(),
    {
        for attempt in 0..4 {
            if let Some(guard) = Self::try_acquire(name)? {
                return Ok(Some(guard));
            }
            if attempt == 0 {
                on_contended_first();
            }
            if !retry_delay.is_zero() {
                std::thread::sleep(retry_delay);
            }
        }
        Self::try_acquire(name)
    }

    /// Asks a running instance to quit (`POST /shutdown` on `127.0.0.1:{port}`), then retries.
    pub fn acquire_for_port(port: u16) -> std::io::Result<Option<Self>> {
        Self::acquire_with_takeover(&resolve_mutex_name(), Duration::from_millis(450), || {
            send_shutdown_post(port);
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn is_primary(&self) -> bool {
        true
    }
}

fn send_shutdown_post(port: u16) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_millis(1500);
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = stream.set_write_timeout(Some(timeout));
        let req = format!(
            "POST /shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        let _ = stream.write_all(req.as_bytes());
        let _ = stream.flush();
        let _ = stream.read(&mut [0u8; 256]);
    }
}

/// Local wall-clock time with the same field names as Win32 `SYSTEMTIME`, so formatting code
/// shared with Windows stays identical.
#[allow(non_snake_case)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSystemTime {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

/// Current local time (honours `TZ` and `/etc/localtime` via `localtime_r`).
pub fn get_local_time() -> LocalSystemTime {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = libc::time_t::try_from(now.as_secs()).unwrap_or(0);
    // SAFETY: `tm` is a plain C struct; zeroed bytes are valid before `localtime_r` populates it.
    let mut tm: libc::tm = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    let field = |v: libc::c_int| u16::try_from(v).unwrap_or(0);
    if !ok {
        return LocalSystemTime { wYear: 1970, wMonth: 1, wDay: 1, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    }
    LocalSystemTime {
        wYear: field(tm.tm_year + 1900),
        wMonth: field(tm.tm_mon + 1),
        wDay: field(tm.tm_mday),
        wHour: field(tm.tm_hour),
        wMinute: field(tm.tm_min),
        wSecond: field(tm.tm_sec),
        wMilliseconds: u16::try_from(now.subsec_millis()).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_fields_are_in_range() {
        let t = get_local_time();
        assert!(t.wYear >= 2024 && (1..=12).contains(&t.wMonth) && (1..=31).contains(&t.wDay));
        assert!(t.wHour < 24 && t.wMinute < 60 && t.wSecond <= 60 && t.wMilliseconds < 1000);
    }

    #[test]
    fn second_acquire_is_refused_until_first_drops() {
        let name = format!("gh-linux-test-{}", std::process::id());
        let first = SingleInstanceMutex::try_acquire(&name).unwrap().expect("first wins");
        assert!(SingleInstanceMutex::try_acquire(&name).unwrap().is_none());
        drop(first);
        assert!(SingleInstanceMutex::try_acquire(&name).unwrap().is_some());
    }

    #[test]
    fn mutex_name_env_override() {
        assert_eq!(resolve_mutex_name_from(Some("  sandbox_1 ")), "sandbox_1");
        assert_eq!(resolve_mutex_name_from(Some(" ")), gh_core::SINGLE_INSTANCE_MUTEX);
        assert_eq!(resolve_mutex_name_from(None), gh_core::SINGLE_INSTANCE_MUTEX);
    }

    #[test]
    fn takeover_asks_once_then_wins_when_holder_quits() {
        let name = format!("gh-linux-takeover-{}", std::process::id());
        let mut holder = Some(SingleInstanceMutex::try_acquire(&name).unwrap().expect("holder"));
        let mut asks = 0;
        let got = SingleInstanceMutex::acquire_with_takeover(&name, Duration::ZERO, || {
            asks += 1;
            holder.take(); // the running instance exits on /shutdown
        })
        .unwrap();
        assert!(got.is_some());
        assert_eq!(asks, 1);
    }

    #[test]
    fn shutdown_post_is_a_valid_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 512];
            let n = s.read(&mut buf).unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        send_shutdown_post(port);
        let req = server.join().unwrap();
        assert!(req.starts_with("POST /shutdown HTTP/1.1\r\n") && req.ends_with("\r\n\r\n{}"));
    }
}
