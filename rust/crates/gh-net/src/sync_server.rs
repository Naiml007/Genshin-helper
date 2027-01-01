//! Localhost Sync Server (`127.0.0.1:<port>`) matching `src/server.py` 100%.
//!
//! Invariants:
//! - Lossless multi-tab `/poll?since=<seq>` backed by monotonic `_event_seq` + durable
//!   `_event_log` ring buffer (`maxlen = 128`) + separate per-type `_ephemeral_events`.
//! - Request body limit >= 32 MiB for `/cross_map_export`.
//! - `/shutdown` enforces `POST` + loopback (`403 Forbidden`, never `405`).
//! - CORS & Private Network Access + `Connection: close` on every HTTP response, except accepted
//!   video pictures (`/guide_video_frame`, 30 per second), which share one connection.

use crate::guide_video::{GUIDE_VIDEO_FRAME_MAX_BYTES, VIDEO_FOLLOW_FRAME_MAX_BYTES};
use crate::lan_companion::{LanCompanionConfig, LanCompanionServer};
use axum::body::Bytes;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message as WsMessage, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use gh_core::atomic_io::{write_json_atomic, write_str_atomic};
use gh_core::config::{AppConfig, VALID_LANGUAGES, VALID_MMAP_OVERLAY_MODES};
use gh_core::i18n::{resolve_language, set_language};
use gh_core::map_bridge::{execute_cross_map_export, execute_provider_calibration};
use gh_core::nav_controller::{
    NavAction, NavPin, NavigationController, normalize_raw_nav_pin,
};
use gh_core::protocol::{StatusResponse, format_hotkey_display_name};
use gh_core::route_doc::{parse_hoyolab_route_share_url, parse_route_auto};
use gh_core::traits::{ConflictAdvisor, DiagnosticService, ServerCallbacks};
use gh_core::tsp_route::{
    DEFAULT_TELEPORT_PENALTY, TspCoordInput, TspPinInput, TspPlanOptions, TspWaypoint,
    TspWaypointInput, load_waypoints_for_map, normalize_waypoints, plan_route,
};
use gh_core::{CoreError, CoreResult, DEFAULT_SYNC_HOST, DEFAULT_SYNC_PORT};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;
use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};

pub const EVENT_LOG_MAXLEN: usize = 128;
pub const EVENT_QUEUE_MAXLEN: usize = 64;
pub const POLL_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_HTTP_BODY_BYTES: usize = 1024 * 1024;
pub const MEDIUM_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const LARGE_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;
const HEAVY_JOB_CONCURRENCY: usize = 2;
pub const FEEDBACK_DEDUP_WINDOW_SECS: f64 = 3.0;
pub const FEEDBACK_SEEN_MAXLEN: usize = 24;
/// A `visible: true` report from a HoYoLAB tab counts only while fresh: tabs re-report every
/// ~5 s while open, so a crashed/closed tab can never pin feedback to the web forever.
pub const TAB_VISIBLE_TTL_SECS: f64 = 20.0;
/// Upper bound on tracked tab ids (oldest entries are pruned first).
pub const TAB_VISIBILITY_MAXLEN: usize = 16;

pub const HOTKEY_ACTIONS: [&str; 17] = [
    "debug",
    "switch",
    "nav_mark",
    "nav_undo",
    "nav_guide",
    "nav_guide_next",
    "nav_next",
    "nav_layout",
    "nav_toggle",
    "nav_unlock",
    "radar_toggle",
    "route_prev",
    "route_next",
    "route_stop",
    "nav_detour",
    "nav_floor",
    "world_map_toggle",
];

const HEADER_ALLOW_PRIVATE_NETWORK: HeaderName =
    HeaderName::from_static("access-control-allow-private-network");
const HEADER_SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const HEADER_SEC_FETCH_MODE: HeaderName = HeaderName::from_static("sec-fetch-mode");
const HEADER_SEC_FETCH_DEST: HeaderName = HeaderName::from_static("sec-fetch-dest");
const HEADER_ACRM: HeaderName = HeaderName::from_static("access-control-request-method");
const HEADER_FIREFOX_TOKEN: HeaderName = HeaderName::from_static("x-gh-firefox-token");
const HEADER_CALLER_TIER: HeaderName = HeaderName::from_static("x-gh-caller-tier");
const DOCS_ALLOWED_ORIGIN: &str = "https://tuanminh26596.github.io";
const FORBIDDEN_JSON_BODY: &str = r#"{"ok":false,"error":"Forbidden"}"#;
const DIAG_TOKEN_TTL_SECS: u64 = 15 * 60;
const DIAG_TOKEN_MAX_ENTRIES: usize = 16;
const DIAG_OPEN_COOLDOWN_SECS: u64 = 3;

/// Security verdict for a loopback TCP client process (supplied by desktop binary via Win32 peer inspection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopbackPeerVerdict {
    pub pid: u32,
    pub same_pid: bool,
    pub same_user_sid: bool,
    /// Peer runs in the same interactive logon session (same desktop), whichever account owns it.
    pub same_session: bool,
    pub is_app_container: bool,
    pub is_low_integrity: bool,
    /// True when the peer is a genuine Chromium `NetworkServiceSandbox` LPAC child spawned by a
    /// non-sandboxed same-user browser parent running the same executable.
    pub is_browser_network_service: bool,
    pub peer_is_elevated: bool,
    pub server_is_elevated: bool,
    pub peer_is_sibling_host_exe: bool,
}

pub type LoopbackPeerInspector =
    Arc<dyn Fn(u32) -> Option<LoopbackPeerVerdict> + Send + Sync>;

fn generate_hex_token_32() -> String {
    let mut raw = [0u8; 32];
    rand::rng().fill(&mut raw);
    let mut out = String::with_capacity(64);
    for b in raw {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn generate_firefox_auth_token() -> String {
    generate_hex_token_32()
}

fn is_map_tab_caller(headers: &HeaderMap) -> bool {
    let mut all = headers.get_all(&HEADER_CALLER_TIER).iter();
    let Some(first) = all.next() else {
        return false;
    };
    if all.next().is_some() {
        return false;
    }
    first
        .to_str()
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("map-tab"))
}

// ---------------------------------------------------------------------------
// Config & Shared State
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct SyncServerConfig {
    pub host: String,
    pub port: u16,
    pub poll_timeout: Duration,
    pub config: AppConfig,
    pub config_path: Option<PathBuf>,
    pub diagnostics_dir: Option<PathBuf>,
    pub callbacks: Option<Arc<dyn ServerCallbacks>>,
    pub conflict_advisor: Option<Arc<dyn ConflictAdvisor>>,
    pub diagnostic_service: Option<Arc<dyn DiagnosticService>>,
    pub lan_companion: Option<Arc<LanCompanionServer>>,
    pub peer_inspector: Option<LoopbackPeerInspector>,
}

impl Default for SyncServerConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_SYNC_HOST.to_owned(),
            port: DEFAULT_SYNC_PORT,
            poll_timeout: Duration::from_secs(POLL_TIMEOUT_SECS),
            config: AppConfig::default(),
            config_path: None,
            diagnostics_dir: None,
            callbacks: None,
            conflict_advisor: None,
            diagnostic_service: None,
            lan_companion: None,
            peer_inspector: None,
        }
    }
}

/// Bounded grace windows for delivering `SHUTDOWN` to waiting and arriving `/poll` clients
/// before closing the HTTP listener (stays well inside the app's 1.5 s shutdown budget).
const SHUTDOWN_POST_NO_POLL_CAP: Duration = Duration::from_millis(750);
const SHUTDOWN_POST_QUIET_TAIL: Duration = Duration::from_millis(300);
const SHUTDOWN_POST_TOTAL_CAP: Duration = Duration::from_millis(900);
const SHUTDOWN_STOP_QUIET_TAIL: Duration = Duration::from_millis(250);
const SHUTDOWN_STOP_TOTAL_CAP: Duration = Duration::from_millis(550);
const SHUTDOWN_PRE_ACCEPT_DRAIN_CAP: Duration = Duration::from_millis(150);

struct PollState {
    event_seq: u64,
    event_log: VecDeque<(u64, Bytes)>,
    ephemeral_events: HashMap<String, (u64, Bytes)>,
    event_queue: VecDeque<(String, Bytes)>,
    active_waiters: usize,
    last_sync_info: Option<Value>,
    last_client_poll_ts: Option<Instant>,
    last_map_tab_poll_ts: Option<Instant>,
    shutdown_requested: bool,
    shutdown_since: Option<Instant>,
    last_shutdown_poll_at: Option<Instant>,
}

impl PollState {
    fn new() -> Self {
        Self {
            event_seq: 0,
            event_log: VecDeque::with_capacity(EVENT_LOG_MAXLEN),
            ephemeral_events: HashMap::new(),
            event_queue: VecDeque::with_capacity(EVENT_QUEUE_MAXLEN),
            active_waiters: 0,
            last_sync_info: None,
            last_client_poll_ts: None,
            last_map_tab_poll_ts: None,
            shutdown_requested: false,
            shutdown_since: None,
            last_shutdown_poll_at: None,
        }
    }

    fn next_event_since(&self, since_seq: u64) -> Option<Bytes> {
        let mut best_seq: Option<u64> = None;
        let mut best_payload: Option<&Bytes> = None;

        let idx = self.event_log.partition_point(|(seq, _)| *seq <= since_seq);
        if let Some((seq, payload)) = self.event_log.get(idx) {
            best_seq = Some(*seq);
            best_payload = Some(payload);
        }

        for (seq, payload) in self.ephemeral_events.values() {
            if *seq > since_seq && best_seq.is_none_or(|b| *seq < b) {
                best_seq = Some(*seq);
                best_payload = Some(payload);
            }
        }

        best_payload.cloned()
    }

    fn drain_events_since(&self, since_seq: u64, max_events: usize) -> Option<(u64, Vec<Bytes>)> {
        if max_events == 0 {
            return None;
        }
        let mut items: Vec<(u64, &Bytes)> = Vec::new();
        let idx = self.event_log.partition_point(|(seq, _)| *seq <= since_seq);
        for (seq, payload) in self.event_log.iter().skip(idx) {
            items.push((*seq, payload));
        }
        for (seq, payload) in self.ephemeral_events.values() {
            if *seq > since_seq {
                items.push((*seq, payload));
            }
        }
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|(seq, _)| *seq);
        items.truncate(max_events);
        let max_seq = items.last().map_or(since_seq, |(seq, _)| *seq);
        let payloads = items.into_iter().map(|(_, p)| p.clone()).collect();
        Some((max_seq, payloads))
    }
}

const MAX_POLL_BATCH_EVENTS: usize = 32;

fn encode_batch_events_bytes(max_seq: u64, events: &[Bytes]) -> Bytes {
    if events.len() == 1 {
        return events[0].clone();
    }
    let extra: usize = events.iter().map(|b| b.len() + 1).sum();
    let mut out = Vec::with_capacity(48 + extra);
    out.extend_from_slice(br#"{"type":"BATCH","_seq":"#);
    out.extend_from_slice(max_seq.to_string().as_bytes());
    out.extend_from_slice(br#","events":["#);
    for (i, ev) in events.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(ev);
    }
    out.extend_from_slice(b"]}");
    Bytes::from(out)
}

#[derive(Deserialize)]
struct PollQuery {
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    batch: Option<String>,
}

fn heartbeat_bytes(seq: u64) -> Bytes {
    Bytes::from(
        format!(
            "{{\"type\":\"HEARTBEAT\",\"_seq\":{seq},\"script_version\":\"{}\"}}",
            gh_core::SCRIPT_VERSION
        )
        .into_bytes(),
    )
}

fn ephemeral_bytes_with_seq(payload: &Bytes, payload_seq: u64, target_seq: u64) -> Bytes {
    if payload_seq == target_seq {
        return payload.clone();
    }
    if let Ok(mut val) = serde_json::from_slice::<Value>(payload)
        && let Some(obj) = val.as_object_mut()
    {
        obj.insert("_seq".to_owned(), json!(target_seq));
        if let Ok(encoded) = serde_json::to_vec(&val) {
            return Bytes::from(encoded);
        }
    }
    payload.clone()
}

struct FeedbackSeenEntry {
    seq: i64,
    event_type: String,
    status: String,
    ts: Instant,
}

struct StandaloneNavState {
    controller: NavigationController,
    route_legs: Vec<Value>,
    guide_open: bool,
    edit_mode: bool,
}

struct ServerLifecycle {
    accept_stop_tx: Option<watch::Sender<bool>>,
    accept_closed_rx: Option<oneshot::Receiver<()>>,
    shutdown_tx: Option<watch::Sender<bool>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
    bg_stop_tx: Option<oneshot::Sender<()>>,
    bg_thread: Option<std::thread::JoinHandle<()>>,
}

struct DiagTokenEntry {
    token: String,
    minted_at: Instant,
    last_opened: Option<Instant>,
}

struct SyncInner {
    host: String,
    port: AtomicU16,
    poll_timeout: Duration,
    is_running: AtomicBool,
    engine_active: AtomicBool,
    skip_exit_update: AtomicBool,
    firefox_auth_token: String,

    config: RwLock<AppConfig>,
    config_path: Option<PathBuf>,
    diagnostics_dir: Option<PathBuf>,

    callbacks: RwLock<Option<Arc<dyn ServerCallbacks>>>,
    conflict_advisor: RwLock<Option<Arc<dyn ConflictAdvisor>>>,
    diagnostic_service: RwLock<Option<Arc<dyn DiagnosticService>>>,
    lan_companion: Arc<LanCompanionServer>,
    peer_inspector: Option<LoopbackPeerInspector>,
    diag_tokens: Mutex<HashMap<String, DiagTokenEntry>>,
    heavy_job_sem: Arc<tokio::sync::Semaphore>,

    poll_state: Mutex<PollState>,
    poll_notify: Notify,
    shutdown_drain_notify: Notify,
    pending_pre_accepts: std::sync::atomic::AtomicUsize,
    browser_state: Mutex<Map<String, Value>>,
    feedback_seen: Mutex<VecDeque<FeedbackSeenEntry>>,
    tab_visibility: Mutex<HashMap<String, TabVisibility>>,
    pin_owner: Mutex<Option<PinOwnerState>>,
    active_provider: Mutex<String>,
    nav_state: Mutex<StandaloneNavState>,
    vf_ws_tx: broadcast::Sender<String>,
    vf_ws_active: AtomicUsize,
    lifecycle: Mutex<ServerLifecycle>,
}

impl SyncInner {
    fn mint_diag_token(&self, folder_name: &str) -> String {
        let now = Instant::now();
        let token = generate_hex_token_32();
        let mut guard = self.diag_tokens.lock().expect("diag_tokens lock poisoned");
        guard.retain(|_, v| {
            now.saturating_duration_since(v.minted_at) <= Duration::from_secs(DIAG_TOKEN_TTL_SECS)
        });
        while guard.len() >= DIAG_TOKEN_MAX_ENTRIES {
            let oldest_key = guard
                .iter()
                .min_by_key(|(_, v)| v.minted_at)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_key {
                guard.remove(&k);
            } else {
                break;
            }
        }
        guard.insert(
            folder_name.to_owned(),
            DiagTokenEntry {
                token: token.clone(),
                minted_at: now,
                last_opened: None,
            },
        );
        token
    }

    fn verify_diag_token(
        &self,
        folder_name: &str,
        provided_token: &str,
        record_open_cooldown: bool,
    ) -> Result<(), (StatusCode, &'static str)> {
        let now = Instant::now();
        let mut guard = self.diag_tokens.lock().expect("diag_tokens lock poisoned");
        guard.retain(|_, v| {
            now.saturating_duration_since(v.minted_at) <= Duration::from_secs(DIAG_TOKEN_TTL_SECS)
        });
        let Some(entry) = guard.get_mut(folder_name) else {
            return Err((StatusCode::FORBIDDEN, "Invalid or expired diagnostic token"));
        };
        let expected = entry.token.as_bytes();
        let provided = provided_token.trim().as_bytes();
        if expected.is_empty()
            || provided.len() != expected.len()
            || !bool::from(provided.ct_eq(expected))
        {
            return Err((StatusCode::FORBIDDEN, "Invalid or expired diagnostic token"));
        }
        if record_open_cooldown {
            if entry
                .last_opened
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(DIAG_OPEN_COOLDOWN_SECS))
            {
                return Err((StatusCode::TOO_MANY_REQUESTS, "Diagnostic open cooldown active"));
            }
            entry.last_opened = Some(now);
        }
        Ok(())
    }

    fn resolve_peer_verdict(&self, peer_addr: SocketAddr, expected_port: u16) -> Option<LoopbackPeerVerdict> {
        let inspector = self.peer_inspector.as_ref()?;
        let pid = resolve_loopback_peer_pid(peer_addr, expected_port)?;
        inspector(pid)
    }
}

const PIN_OWNER_TTL_SECS: f64 = 22.0;

fn normalize_provider_opt(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.len() <= 32)
}

fn infer_provider_from_pin_id(pin_id: &str) -> Option<String> {
    let trimmed = pin_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let p = prefix.trim().to_ascii_lowercase();
        if !p.is_empty()
            && p.len() <= 32
            && !rest.trim().is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Some(p);
        }
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Some("hoyolab".to_owned());
    }
    None
}

/// Tracks the single authoritative map tab across ALL connected browsers/profiles
/// (e.g. Chrome + Edge open simultaneously, same or different providers) so a background
/// tab/browser cannot silently overwrite the active browser's `/nearby_pins`, `/lan_pins`,
/// or steal `NAV_MARK_PIN` execution.
#[derive(Debug, Clone)]
struct PinOwnerState {
    tab_id: String,
    provider: Option<String>,
    last_seen: Instant,
    visible: bool,
    focused: bool,
}

struct VisibilityOwnerUpdate<'a> {
    tab_id: &'a str,
    provider: Option<&'a str>,
    visible: bool,
    focused: Option<bool>,
    interacted: bool,
    closing: bool,
    now: Instant,
}

impl SyncInner {
    #[cfg(test)]
    fn claim_or_check_pin_owner(
        &self,
        tab_id: Option<&str>,
        provider: Option<&str>,
        visible: Option<bool>,
        focused: Option<bool>,
        user_initiated: bool,
        now: Instant,
    ) -> bool {
        self.claim_or_check_pin_owner_with_tier(
            tab_id,
            provider,
            visible,
            focused,
            user_initiated,
            now,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_or_check_pin_owner_with_tier(
        &self,
        tab_id: Option<&str>,
        provider: Option<&str>,
        visible: Option<bool>,
        focused: Option<bool>,
        user_initiated: bool,
        now: Instant,
        caller_is_map_tab: bool,
    ) -> bool {
        let tid = match tab_id {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() || t.len() > 64 {
                    return false;
                }
                t
            }
            None => {
                let guard = self.pin_owner.lock().expect("pin_owner lock poisoned");
                let active_owner_present = guard.as_ref().is_some_and(|o| {
                    now.saturating_duration_since(o.last_seen).as_secs_f64() <= PIN_OWNER_TTL_SECS
                });
                // Fail closed when a map tab omits `tab_id` or when an active owner exists;
                // only single-client non-map-tab legacy callers without an owner proceed.
                return !caller_is_map_tab && !active_owner_present;
            }
        };
        let norm_prov = normalize_provider_opt(provider);
        let mut guard = self.pin_owner.lock().expect("pin_owner lock poisoned");
        if let Some(ref mut cur) = *guard
            && cur.tab_id == tid
        {
            cur.last_seen = now;
            if let Some(p) = norm_prov {
                cur.provider = Some(p);
            }
            if let Some(v) = visible {
                cur.visible = v;
            }
            if let Some(f) = focused {
                cur.focused = f;
            }
            return true;
        }
        let owner_stale = guard
            .as_ref()
            .is_none_or(|o| now.saturating_duration_since(o.last_seen).as_secs_f64() > PIN_OWNER_TTL_SECS);
        let owner_hidden_and_new_visible =
            guard.as_ref().is_some_and(|o| !o.visible) && visible == Some(true);
        let new_focused = focused == Some(true);
        if owner_stale || user_initiated || new_focused || owner_hidden_and_new_visible {
            *guard = Some(PinOwnerState {
                tab_id: tid.to_owned(),
                provider: norm_prov,
                last_seen: now,
                visible: visible.unwrap_or_else(|| focused.unwrap_or(user_initiated)),
                focused: focused.unwrap_or(user_initiated),
            });
            true
        } else {
            false
        }
    }

    fn update_pin_owner_from_visibility(&self, upd: VisibilityOwnerUpdate<'_>) -> bool {
        let norm_prov = normalize_provider_opt(upd.provider);
        let mut guard = self.pin_owner.lock().expect("pin_owner lock poisoned");
        if upd.closing {
            if guard.as_ref().is_some_and(|o| o.tab_id == upd.tab_id) {
                *guard = None;
            }
            return false;
        }
        let owner_stale = guard
            .as_ref()
            .is_none_or(|o| upd.now.saturating_duration_since(o.last_seen).as_secs_f64() > PIN_OWNER_TTL_SECS);
        let owner_hidden_and_new_visible =
            guard.as_ref().is_some_and(|o| !o.visible) && upd.visible;
        if upd.interacted
            || upd.focused == Some(true)
            || (upd.visible && (owner_stale || owner_hidden_and_new_visible))
        {
            let prev_prov = guard
                .as_ref()
                .filter(|o| o.tab_id == upd.tab_id)
                .and_then(|o| o.provider.clone());
            *guard = Some(PinOwnerState {
                tab_id: upd.tab_id.to_owned(),
                provider: norm_prov.or(prev_prov),
                last_seen: upd.now,
                visible: upd.visible,
                focused: upd.focused.unwrap_or(upd.interacted),
            });
            return true;
        }
        if let Some(ref mut cur) = *guard
            && cur.tab_id == upd.tab_id
        {
            cur.visible = upd.visible;
            cur.last_seen = upd.now;
            if let Some(p) = norm_prov {
                cur.provider = Some(p);
            }
            if let Some(f) = upd.focused {
                cur.focused = f;
            }
            return true;
        }
        false
    }

    fn current_owner_snapshot(&self, now: Instant) -> Option<(String, Option<String>)> {
        let guard = self.pin_owner.lock().expect("pin_owner lock poisoned");
        guard
            .as_ref()
            .filter(|o| now.saturating_duration_since(o.last_seen).as_secs_f64() <= PIN_OWNER_TTL_SECS)
            .map(|o| (o.tab_id.clone(), o.provider.clone()))
    }

    /// Updates the active map provider if `raw_provider` differs from the current one.
    /// Returns `Some((new_provider, had_standalone_lock))` when switched.
    fn update_active_provider(&self, raw_provider: Option<&str>) -> Option<(String, bool)> {
        let norm = raw_provider
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s.len() <= 32)?;
        let mut guard = self
            .active_provider
            .lock()
            .expect("active_provider lock poisoned");
        if *guard == norm {
            return None;
        }
        *guard = norm.clone();
        drop(guard);
        let had_lock = self
            .nav_state
            .lock()
            .expect("nav_state lock poisoned")
            .controller
            .clear_for_provider_switch();
        Some((norm, had_lock))
    }

    /// Provider that owns `pin_id`. HoYoLAB and Miyoushe share the same numeric ids, so a bare number
    /// belongs to Miyoushe while that map is the active one.
    fn provider_of_pin_id(&self, pin_id: &str) -> Option<String> {
        let inferred = infer_provider_from_pin_id(pin_id)?;
        if !pin_id.contains(':') {
            let current = self.current_provider();
            if current == "miyoushe" {
                return Some(current);
            }
        }
        Some(inferred)
    }

    fn current_provider(&self) -> String {
        self.active_provider
            .lock()
            .expect("active_provider lock poisoned")
            .clone()
    }
}

async fn notify_provider_if_switched(inner: &Arc<SyncInner>, raw_provider: Option<&str>) {
    let Some((new_prov, had_lock)) = inner.update_active_provider(raw_provider) else {
        return;
    };
    if had_lock {
        let _ = broadcast_inner(
            inner,
            json!({"type": "TARGET_LOCK_UPDATED", "locked_target": Value::Null}),
            false,
            false,
        );
    }
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let _ = tokio::task::spawn_blocking(move || cb.on_active_provider_change(&new_prov)).await;
    }
}

async fn notify_owner_if_switched(
    inner: &Arc<SyncInner>,
    prev_owner: Option<&str>,
    next_owner: Option<&str>,
) {
    if prev_owner == next_owner {
        return;
    }
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let next_owned = next_owner.map(str::to_owned);
        let prov = inner.current_provider();
        let _ = tokio::task::spawn_blocking(move || {
            cb.on_active_owner_change(next_owned.as_deref(), &prov);
        })
        .await;
    }
}

fn strip_internal_owner_fields(map: &mut Map<String, Value>) {
    map.remove("_active_owner_tab_id");
    map.remove("_active_provider");
    map.remove("_caller_is_map_tab");
}

/// Last Page Visibility report (`document.hidden`) of one HoYoLAB map tab.
#[derive(Debug, Clone, Copy)]
struct TabVisibility {
    visible: bool,
    ts: Instant,
}

/// `true` when at least one tab reported `visible` within `ttl_s` before `now`.
fn any_tab_visible_at(tabs: &HashMap<String, TabVisibility>, now: Instant, ttl_s: f64) -> bool {
    tabs.values()
        .any(|t| t.visible && now.saturating_duration_since(t.ts).as_secs_f64() <= ttl_s)
}

/// `true` when at least one tab reported visibility (visible or hidden) within `ttl_s` before `now`.
fn has_reported_tab_visibility_at(
    tabs: &HashMap<String, TabVisibility>,
    now: Instant,
    ttl_s: f64,
) -> bool {
    tabs.values()
        .any(|t| now.saturating_duration_since(t.ts).as_secs_f64() <= ttl_s)
}

#[derive(Clone)]
pub struct SyncServer {
    inner: Arc<SyncInner>,
}

impl Default for SyncServer {
    fn default() -> Self {
        Self::new(SyncServerConfig::default())
    }
}

impl SyncServer {
    pub fn new(cfg: SyncServerConfig) -> Self {
        let lan = cfg.lan_companion.unwrap_or_else(|| {
            let host = crate::lan_companion::resolve_lan_bind_host(
                std::env::var("GH_LAN_BIND_HOST").ok().as_deref(),
            );
            Arc::new(LanCompanionServer::new(LanCompanionConfig {
                host,
                port: cfg.config.lan_companion_port,
                ..Default::default()
            }))
        });

        let (vf_ws_tx, _) = broadcast::channel::<String>(64);
        Self {
            inner: Arc::new(SyncInner {
                host: cfg.host,
                port: AtomicU16::new(cfg.port),
                poll_timeout: cfg.poll_timeout,
                is_running: AtomicBool::new(false),
                engine_active: AtomicBool::new(true),
                skip_exit_update: AtomicBool::new(false),
                firefox_auth_token: generate_firefox_auth_token(),
                config: RwLock::new(cfg.config),
                config_path: cfg.config_path,
                diagnostics_dir: cfg.diagnostics_dir,
                callbacks: RwLock::new(cfg.callbacks),
                conflict_advisor: RwLock::new(cfg.conflict_advisor),
                diagnostic_service: RwLock::new(cfg.diagnostic_service),
                lan_companion: lan,
                peer_inspector: cfg.peer_inspector,
                diag_tokens: Mutex::new(HashMap::new()),
                heavy_job_sem: Arc::new(tokio::sync::Semaphore::new(HEAVY_JOB_CONCURRENCY)),
                poll_state: Mutex::new(PollState::new()),
                poll_notify: Notify::new(),
                shutdown_drain_notify: Notify::new(),
                pending_pre_accepts: std::sync::atomic::AtomicUsize::new(0),
                browser_state: Mutex::new(Map::new()),
                feedback_seen: Mutex::new(VecDeque::with_capacity(FEEDBACK_SEEN_MAXLEN)),
                tab_visibility: Mutex::new(HashMap::new()),
                pin_owner: Mutex::new(None),
                active_provider: Mutex::new("hoyolab".to_owned()),
                nav_state: Mutex::new(StandaloneNavState {
                    controller: NavigationController::new(),
                    route_legs: Vec::new(),
                    guide_open: false,
                    edit_mode: false,
                }),
                vf_ws_tx,
                vf_ws_active: AtomicUsize::new(0),
                lifecycle: Mutex::new(ServerLifecycle {
                    accept_stop_tx: None,
                    accept_closed_rx: None,
                    shutdown_tx: None,
                    server_task: None,
                    bg_stop_tx: None,
                    bg_thread: None,
                }),
            }),
        }
    }

    pub fn host(&self) -> &str {
        &self.inner.host
    }

    pub fn port(&self) -> u16 {
        self.inner.port.load(Ordering::Acquire)
    }

    pub fn is_running(&self) -> bool {
        self.inner.is_running.load(Ordering::Acquire)
    }

    pub fn active_provider(&self) -> String {
        self.inner.current_provider()
    }

    pub fn active_owner_tab_id(&self) -> Option<String> {
        self.inner
            .current_owner_snapshot(Instant::now())
            .map(|(tid, _)| tid)
    }

    /// Pushes a real-time Video Follow-Play command directly to connected `/ws/video_follow`
    /// extension sockets (`< 1 ms` latency). Returns the number of live WS receivers notified.
    pub fn push_video_follow_ws_cmd(&self, payload: &Value) -> usize {
        if self.inner.vf_ws_active.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let Ok(txt) = serde_json::to_string(payload) else {
            return 0;
        };
        self.inner.vf_ws_tx.send(txt).unwrap_or(0)
    }

    /// Number of currently connected `/ws/video_follow` extension WebSocket clients.
    pub fn video_follow_ws_client_count(&self) -> usize {
        self.inner.vf_ws_active.load(Ordering::Acquire)
    }

    pub fn firefox_auth_token(&self) -> &str {
        &self.inner.firefox_auth_token
    }

    /// Returns `true` when `/shutdown` was initiated by a native Setup/Uninstaller process that
    /// requested skipping transparent install-on-exit (`skip_exit_update` or `uninstall_extension`).
    pub fn should_skip_exit_update(&self) -> bool {
        self.inner.skip_exit_update.load(Ordering::Acquire)
    }

    pub fn set_engine_active(&self, active: bool) {
        self.inner.engine_active.store(active, Ordering::Release);
    }

    pub fn lan_companion(&self) -> &Arc<LanCompanionServer> {
        &self.inner.lan_companion
    }

    pub fn set_callbacks(&self, cb: Option<Arc<dyn ServerCallbacks>>) {
        *self.inner.callbacks.write().expect("callbacks lock poisoned") = cb;
    }

    pub fn set_conflict_advisor(&self, adv: Option<Arc<dyn ConflictAdvisor>>) {
        *self
            .inner
            .conflict_advisor
            .write()
            .expect("advisor lock poisoned") = adv;
    }

    pub fn set_diagnostic_service(&self, svc: Option<Arc<dyn DiagnosticService>>) {
        *self
            .inner
            .diagnostic_service
            .write()
            .expect("diagnostic lock poisoned") = svc;
    }

    pub fn update_config(&self, cfg: AppConfig) {
        *self.inner.config.write().expect("config lock poisoned") = cfg;
    }

    pub fn latest_seq(&self) -> u64 {
        self.inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned")
            .event_seq
    }

    pub fn last_sync_info(&self) -> Option<Value> {
        self.inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned")
            .last_sync_info
            .clone()
    }

    pub fn update_last_sync_map_name(&self, map_id: i32, map_name: &str) {
        self.update_last_sync_localized(map_id, map_name, None, None);
    }

    pub fn update_last_sync_localized(
        &self,
        map_id: i32,
        map_name: &str,
        area_name: Option<&str>,
        floor: Option<&str>,
    ) {
        let mut st = self
            .inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned");
        if let Some(Value::Object(ref mut obj)) = st.last_sync_info
            && obj.get("map_id").and_then(Value::as_i64) == Some(map_id as i64)
        {
            obj.insert("map_name".to_owned(), Value::String(map_name.to_owned()));
            if let Some(area) = area_name {
                obj.insert("area_name".to_owned(), Value::String(area.to_owned()));
            }
            if let Some(fl) = floor {
                obj.insert("floor".to_owned(), Value::String(fl.to_owned()));
            }
        }
    }

    pub fn last_browser_state(&self) -> Map<String, Value> {
        self.inner
            .browser_state
            .lock()
            .expect("browser_state lock poisoned")
            .clone()
    }

    pub fn has_active_client(&self, max_age_s: f64) -> bool {
        let st = self
            .inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned");
        if st.active_waiters > 0 {
            return true;
        }
        match st.last_client_poll_ts {
            Some(ts) => ts.elapsed().as_secs_f64() <= max_age_s,
            None => false,
        }
    }

    /// True while a live map tab is connected (active `/poll` waiter or recent map-tab traffic).
    /// Popup-only `/status` probes do not refresh `last_map_tab_poll_ts`.
    pub fn has_active_map_client(&self, max_age_s: f64) -> bool {
        let st = self
            .inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned");
        if st.active_waiters > 0 {
            return true;
        }
        st.last_map_tab_poll_ts
            .is_some_and(|t| t.elapsed().as_secs_f64() < max_age_s)
    }

    /// Number of clients currently waiting inside a `/poll` long-poll request.
    pub fn active_poll_waiters(&self) -> usize {
        self.inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned")
            .active_waiters
    }

    /// Whether the user can currently see a HoYoLAB map tab (fresh `visible` report from any
    /// tab). Drives who owns sync feedback: the web page when visible, the in-game HUD otherwise.
    pub fn any_map_tab_visible(&self) -> bool {
        let tabs = self
            .inner
            .tab_visibility
            .lock()
            .expect("tab_visibility lock poisoned");
        any_tab_visible_at(&tabs, Instant::now(), TAB_VISIBLE_TTL_SECS)
    }

    /// Whether any map tab sent a fresh visibility report recently (visible or hidden).
    pub fn has_reported_tab_visibility(&self) -> bool {
        let tabs = self
            .inner
            .tab_visibility
            .lock()
            .expect("tab_visibility lock poisoned");
        has_reported_tab_visibility_at(&tabs, Instant::now(), TAB_VISIBLE_TTL_SECS * 2.0)
    }

    pub fn broadcast(&self, message: Value, feedback_handled: bool, ephemeral: bool) -> u64 {
        broadcast_inner(&self.inner, message, feedback_handled, ephemeral)
    }

    pub fn broadcast_ephemeral(&self, message: Value) -> u64 {
        broadcast_inner(&self.inner, message, false, true)
    }

    pub async fn start(&self) -> CoreResult<u16> {
        if self.is_running() {
            return Ok(self.port());
        }

        let target_port = self.port();
        #[cfg(test)]
        crate::assert_test_listener(&self.inner.host, target_port, DEFAULT_SYNC_PORT);
        let listener = bind_with_takeover(&self.inner.host, target_port).await?;
        let actual_port = listener.local_addr()?.port();
        self.inner.port.store(actual_port, Ordering::Release);

        {
            let mut st = self
                .inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            st.shutdown_requested = false;
            st.shutdown_since = None;
            st.last_shutdown_poll_at = None;
        }

        let (accept_stop_tx, accept_stop_rx) = watch::channel(false);
        let (accept_closed_tx, accept_closed_rx) = oneshot::channel::<()>();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let app = build_router(Arc::clone(&self.inner));
        let make_svc = app.into_make_service_with_connect_info::<PeerAddr>();
        let wrapped_listener = OptionsPreListener::new(
            listener,
            accept_stop_rx,
            accept_closed_tx,
            Arc::clone(&self.inner),
        );
        let server = axum::serve(wrapped_listener, make_svc).with_graceful_shutdown(async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        let task = tokio::spawn(async move {
            let _ = server.await;
        });

        {
            let mut lc = self.inner.lifecycle.lock().expect("lifecycle lock poisoned");
            lc.accept_stop_tx = Some(accept_stop_tx);
            lc.accept_closed_rx = Some(accept_closed_rx);
            lc.shutdown_tx = Some(shutdown_tx);
            lc.server_task = Some(task);
        }
        self.inner.is_running.store(true, Ordering::Release);
        Ok(actual_port)
    }

    pub async fn stop(&self) {
        self.inner.is_running.store(false, Ordering::Release);

        {
            let mut st = self
                .inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            st.shutdown_requested = true;
            st.shutdown_since.get_or_insert_with(Instant::now);
            st.event_queue.clear();
            st.event_log.clear();
            st.ephemeral_events.clear();
        }
        self.inner.poll_notify.notify_waiters();

        drain_shutdown_polls(
            &self.inner,
            SHUTDOWN_STOP_QUIET_TAIL,
            SHUTDOWN_STOP_TOTAL_CAP,
            SHUTDOWN_STOP_TOTAL_CAP,
            true,
        )
        .await;

        close_listener_and_serve(&self.inner).await;

        let server_task = {
            self.inner
                .lifecycle
                .lock()
                .expect("lifecycle lock poisoned")
                .server_task
                .take()
        };
        if let Some(mut task) = server_task
            && tokio::time::timeout(Duration::from_millis(800), &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
    }

    /// Synchronous starter running an isolated Tokio runtime on a background thread.
    pub fn start_in_background(&self) -> CoreResult<u16> {
        if self.is_running() {
            return Ok(self.port());
        }

        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<CoreResult<u16>>(1);
        let (bg_stop_tx, bg_stop_rx) = oneshot::channel::<()>();
        let srv_clone = self.clone();

        let join = std::thread::Builder::new()
            .name("GenshinHelper-SyncServer".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = init_tx.send(Err(CoreError::Io(e)));
                        return;
                    }
                };
                rt.block_on(async move {
                    match srv_clone.start().await {
                        Ok(port) => {
                            let _ = init_tx.send(Ok(port));
                        }
                        Err(e) => {
                            let _ = init_tx.send(Err(e));
                            return;
                        }
                    }
                    let mut shutdown_rx_poll = {
                        // Wait until either bg_stop_rx triggers or /shutdown closes the server task
                        bg_stop_rx
                    };
                    let task_opt = {
                        let mut lc = srv_clone.inner.lifecycle.lock().expect("lifecycle lock poisoned");
                        lc.server_task.take()
                    };
                    if let Some(task) = task_opt {
                        tokio::select! {
                            _ = &mut shutdown_rx_poll => {
                                srv_clone.stop().await;
                            }
                            _ = task => {}
                        }
                    } else {
                        let _ = shutdown_rx_poll.await;
                        srv_clone.stop().await;
                    }
                });
            })
            .map_err(CoreError::Io)?;

        {
            let mut lc = self.inner.lifecycle.lock().expect("lifecycle lock poisoned");
            lc.bg_stop_tx = Some(bg_stop_tx);
            lc.bg_thread = Some(join);
        }

        match init_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(port)) => Ok(port),
            Ok(Err(e)) => {
                self.stop_background();
                Err(e)
            }
            Err(_) => {
                self.stop_background();
                Err(CoreError::Sync("Timed out starting SyncServer".to_owned()))
            }
        }
    }

    pub fn stop_background(&self) {
        let (bg_stop_tx, bg_thread) = {
            let mut lc = self.inner.lifecycle.lock().expect("lifecycle lock poisoned");
            (lc.bg_stop_tx.take(), lc.bg_thread.take())
        };
        if let Some(tx) = bg_stop_tx {
            let _ = tx.send(());
        }
        if let Some(thread) = bg_thread {
            if thread.thread().id() == std::thread::current().id() {
                return;
            }
            let deadline = std::time::Instant::now() + Duration::from_millis(2000);
            while !thread.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PeerAddr(SocketAddr);

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, OptionsPreListener>>
    for PeerAddr
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, OptionsPreListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

struct PrefixedStream {
    prefix: [u8; 8],
    prefix_len: usize,
    prefix_pos: usize,
    inner: TcpStream,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.prefix_pos < self.prefix_len {
            let avail = &self.prefix[self.prefix_pos..self.prefix_len];
            let to_copy = avail.len().min(buf.remaining());
            buf.put_slice(&avail[..to_copy]);
            self.prefix_pos += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

struct PreAcceptGuard {
    inner: Arc<SyncInner>,
}

impl Drop for PreAcceptGuard {
    fn drop(&mut self) {
        if self
            .inner
            .pending_pre_accepts
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            self.inner.shutdown_drain_notify.notify_waiters();
        }
    }
}

async fn drain_shutdown_polls(
    inner: &Arc<SyncInner>,
    quiet_tail: Duration,
    no_poll_cap: Duration,
    total_cap: Duration,
    wait_only_if_recent_client: bool,
) {
    let start = {
        let st = inner.poll_state.lock().expect("poll_state lock poisoned");
        let has_waiters = st.active_waiters > 0;
        let has_recent = st
            .last_client_poll_ts
            .is_some_and(|ts| ts.elapsed().as_secs_f64() <= 20.0);
        if wait_only_if_recent_client && !has_waiters && !has_recent {
            return;
        }
        st.shutdown_since.unwrap_or_else(Instant::now)
    };
    let hard_deadline = tokio::time::Instant::from_std(start) + total_cap;
    loop {
        let notified = inner.shutdown_drain_notify.notified();
        tokio::pin!(notified);
        let next_wake = {
            let lc = inner.lifecycle.lock().expect("lifecycle lock poisoned");
            if lc.accept_stop_tx.is_none() && lc.shutdown_tx.is_none() {
                return;
            }
            drop(lc);
            let st = inner.poll_state.lock().expect("poll_state lock poisoned");
            let now_tok = tokio::time::Instant::now();
            if now_tok >= hard_deadline {
                return;
            }
            if st.active_waiters > 0 {
                notified.as_mut().enable();
                hard_deadline
            } else if let Some(last_served) = st.last_shutdown_poll_at {
                let target = (tokio::time::Instant::from_std(last_served) + quiet_tail)
                    .min(hard_deadline);
                if now_tok >= target {
                    return;
                }
                notified.as_mut().enable();
                target
            } else {
                let target = (tokio::time::Instant::from_std(start) + no_poll_cap)
                    .min(hard_deadline);
                if now_tok >= target {
                    return;
                }
                notified.as_mut().enable();
                target
            }
        };
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(next_wake) => {}
        }
    }
}

async fn close_listener_and_serve(inner: &Arc<SyncInner>) {
    let (accept_tx, accept_closed_rx) = {
        let mut lc = inner.lifecycle.lock().expect("lifecycle lock poisoned");
        (lc.accept_stop_tx.take(), lc.accept_closed_rx.take())
    };
    if let Some(tx) = accept_tx {
        let _ = tx.send(true);
    }
    let drain_deadline = tokio::time::Instant::now() + SHUTDOWN_PRE_ACCEPT_DRAIN_CAP;
    if let Some(closed_rx) = accept_closed_rx {
        let _ = tokio::time::timeout_at(drain_deadline, closed_rx).await;
    }
    loop {
        let notified = inner.shutdown_drain_notify.notified();
        tokio::pin!(notified);
        if inner.pending_pre_accepts.load(Ordering::Acquire) == 0 {
            break;
        }
        notified.as_mut().enable();
        if inner.pending_pre_accepts.load(Ordering::Acquire) == 0 {
            break;
        }
        if tokio::time::Instant::now() >= drain_deadline {
            break;
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(drain_deadline) => break,
        }
    }
    tokio::task::yield_now().await;
    let serve_tx = {
        inner
            .lifecycle
            .lock()
            .expect("lifecycle lock poisoned")
            .shutdown_tx
            .take()
    };
    if let Some(tx) = serve_tx {
        let _ = tx.send(true);
    }
    inner.shutdown_drain_notify.notify_waiters();
}

struct OptionsPreListener {
    local_addr: SocketAddr,
    rx: mpsc::Receiver<(PrefixedStream, SocketAddr, PreAcceptGuard)>,
}

impl OptionsPreListener {
    fn new(
        listener: TcpListener,
        mut shutdown_rx: watch::Receiver<bool>,
        accept_closed_tx: oneshot::Sender<()>,
        inner: Arc<SyncInner>,
    ) -> Self {
        let local_addr = listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 0)));
        let (tx, rx) = mpsc::channel::<(PrefixedStream, SocketAddr, PreAcceptGuard)>(64);

        tokio::spawn(async move {
            let expected_port = local_addr.port();
            let pre_accept_sem = Arc::new(tokio::sync::Semaphore::new(128));
            loop {
                tokio::select! {
                    biased;
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((mut stream, addr)) = accepted else {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            continue;
                        };
                        let Ok(pre_permit) = Arc::clone(&pre_accept_sem).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        inner.pending_pre_accepts.fetch_add(1, Ordering::AcqRel);
                        let pre_guard = PreAcceptGuard {
                            inner: Arc::clone(&inner),
                        };
                        let tx_conn = tx.clone();
                        let inner_conn = Arc::clone(&inner);
                        tokio::spawn(async move {
                            let _pre_permit = pre_permit;
                            let mut prefix = [0u8; 8];
                            let mut len = 0usize;
                            let total_deadline =
                                tokio::time::Instant::now() + Duration::from_millis(2000);
                            let mut is_options = false;

                            loop {
                                if len == 8 {
                                    is_options = prefix.eq_ignore_ascii_case(b"OPTIONS ");
                                    break;
                                }
                                let now = tokio::time::Instant::now();
                                if now >= total_deadline {
                                    break;
                                }
                                let read_budget =
                                    (total_deadline - now).min(Duration::from_millis(1000));
                                match tokio::time::timeout(
                                    read_budget,
                                    stream.read(&mut prefix[len..]),
                                )
                                .await
                                {
                                    Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                                    Ok(Ok(n)) => {
                                        len += n;
                                        if !prefix[..len]
                                            .eq_ignore_ascii_case(&b"OPTIONS "[..len])
                                        {
                                            break;
                                        }
                                    }
                                }
                            }

                            if is_options {
                                handle_raw_options(stream, addr, &prefix[..len], expected_port, inner_conn).await;
                                drop(pre_guard);
                            } else {
                                let prefixed = PrefixedStream {
                                    prefix,
                                    prefix_len: len,
                                    prefix_pos: 0,
                                    inner: stream,
                                };
                                let _ = tx_conn.send((prefixed, addr, pre_guard)).await;
                            }
                        });
                    }
                }
            }
            drop(listener);
            let _ = accept_closed_tx.send(());
        });

        Self { local_addr, rx }
    }
}

fn extract_raw_request_path(target: &str) -> &str {
    let clean = target.split('?').next().unwrap_or("");
    if clean.starts_with('/') {
        return clean;
    }
    if let Some(after_scheme) = clean
        .strip_prefix("http://")
        .or_else(|| clean.strip_prefix("https://"))
    {
        if let Some(slash_idx) = after_scheme.find('/') {
            return &after_scheme[slash_idx..];
        }
        return "/";
    }
    ""
}

async fn handle_raw_options(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    prefix: &[u8],
    expected_port: u16,
    inner: Arc<SyncInner>,
) {
    let mut buf = Vec::with_capacity(1024);
    buf.extend_from_slice(prefix);
    let mut chunk = [0u8; 512];
    if !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while buf.len() < 32 * 1024 {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
        })
        .await;
    }

    let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        const BAD_REQ: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(BAD_REQ).await;
        let _ = stream.shutdown().await;
        return;
    };

    let Ok(head_str) = std::str::from_utf8(&buf[..header_end]) else {
        const BAD_REQ: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(BAD_REQ).await;
        let _ = stream.shutdown().await;
        return;
    };

    if !peer_addr.ip().is_loopback() {
        let forbidden = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json; charset=utf-8\r\nVary: Origin\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{FORBIDDEN_JSON_BODY}",
            FORBIDDEN_JSON_BODY.len()
        );
        let _ = stream.write_all(forbidden.as_bytes()).await;
        let _ = stream.shutdown().await;
        return;
    }

    let mut lines = head_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        const BAD_REQ: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(BAD_REQ).await;
        let _ = stream.shutdown().await;
        return;
    };
    let mut parts = req_line.split_ascii_whitespace();
    let (Some(method_raw), Some(target_raw), Some(ver_raw), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        const BAD_REQ: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(BAD_REQ).await;
        let _ = stream.shutdown().await;
        return;
    };
    if !method_raw.eq_ignore_ascii_case("OPTIONS") || !ver_raw.starts_with("HTTP/1.") {
        const BAD_REQ: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(BAD_REQ).await;
        let _ = stream.shutdown().await;
        return;
    }
    let path = extract_raw_request_path(target_raw);

    let mut host_val: Option<&str> = None;
    let mut host_count = 0usize;
    let mut origin_val: Option<&str> = None;
    let mut origin_count = 0usize;
    let mut sec_fetch_site: Option<&str> = None;
    let mut sec_fetch_site_count = 0usize;
    let mut sec_fetch_mode: Option<&str> = None;
    let mut sec_fetch_mode_count = 0usize;
    let mut sec_fetch_dest: Option<&str> = None;
    let mut sec_fetch_dest_count = 0usize;
    let mut acrm: Option<&str> = None;
    let mut acrm_count = 0usize;
    let mut firefox_token_count = 0usize;
    let mut caller_tier: Option<&str> = None;
    let mut caller_tier_count = 0usize;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let name_trimmed = name.trim();
        let val_trimmed = val.trim();
        if name_trimmed.eq_ignore_ascii_case("host") {
            host_count += 1;
            host_val = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("origin") {
            origin_count += 1;
            origin_val = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("sec-fetch-site") {
            sec_fetch_site_count += 1;
            sec_fetch_site = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("sec-fetch-mode") {
            sec_fetch_mode_count += 1;
            sec_fetch_mode = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("sec-fetch-dest") {
            sec_fetch_dest_count += 1;
            sec_fetch_dest = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("access-control-request-method") {
            acrm_count += 1;
            acrm = Some(val_trimmed);
        } else if name_trimmed.eq_ignore_ascii_case("x-gh-firefox-token") {
            firefox_token_count += 1;
        } else if name_trimmed.eq_ignore_ascii_case("x-gh-caller-tier") {
            caller_tier_count += 1;
            caller_tier = Some(val_trimmed);
        }
    }

    let has_peer_inspector = inner.peer_inspector.is_some();
    let peer_verdict = if origin_val.is_none() && has_peer_inspector {
        inner.resolve_peer_verdict(peer_addr, expected_port)
    } else {
        None
    };

    let decision = evaluate_request_access(RequestAccessInput {
        host: host_val,
        host_count,
        origin: origin_val,
        origin_count,
        sec_fetch_site,
        sec_fetch_site_count,
        sec_fetch_mode,
        sec_fetch_mode_count,
        sec_fetch_dest,
        sec_fetch_dest_count,
        acrm,
        acrm_count,
        firefox_token: None,
        firefox_token_count,
        expected_firefox_token: "",
        caller_tier,
        caller_tier_count,
        method: &Method::OPTIONS,
        path,
        is_options: true,
        expected_port,
        peer_verdict,
        has_peer_inspector,
    });

    let resp = match decision {
        Ok(CorsGrant::Extension(orig)) => format!(
            "HTTP/1.1 204 No Content\r\n\
Access-Control-Allow-Origin: {orig}\r\n\
Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
Access-Control-Allow-Headers: Content-Type, Accept, X-GH-Firefox-Token, X-GH-Caller-Tier\r\n\
Access-Control-Allow-Private-Network: true\r\n\
Vary: Origin\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n"
        ),
        Ok(CorsGrant::DocsStatusOnly(orig)) => format!(
            "HTTP/1.1 204 No Content\r\n\
Access-Control-Allow-Origin: {orig}\r\n\
Access-Control-Allow-Methods: GET, OPTIONS\r\n\
Access-Control-Allow-Headers: Content-Type, Accept\r\n\
Access-Control-Allow-Private-Network: true\r\n\
Vary: Origin\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n"
        ),
        Ok(CorsGrant::None) => "HTTP/1.1 204 No Content\r\n\
Vary: Origin\r\n\
Connection: close\r\n\
Content-Length: 0\r\n\
\r\n"
            .to_owned(),
        Err(()) => format!(
            "HTTP/1.1 403 Forbidden\r\n\
Content-Type: application/json; charset=utf-8\r\n\
Vary: Origin\r\n\
Connection: close\r\n\
Content-Length: {}\r\n\
\r\n\
{FORBIDDEN_JSON_BODY}",
            FORBIDDEN_JSON_BODY.len()
        ),
    };

    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

impl axum::serve::Listener for OptionsPreListener {
    type Io = PrefixedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some((stream, addr, _guard)) => (stream, addr),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}

// ---------------------------------------------------------------------------
// Port Bind & WSAEADDRINUSE Takeover
// ---------------------------------------------------------------------------

async fn is_existing_genshin_helper_listener(target_host: &str, port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect((target_host, port)).await else {
        return false;
    };
    let probe = format!(
        "GET /status HTTP/1.1\r\nHost: {target_host}:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(probe.as_bytes()).await.is_err() {
        return false;
    }
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 512];
    while raw.len() < 16 * 1024 {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..sep]);
    let status_code: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if status_code != 200 {
        return false;
    }
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&raw[sep + 4..]) else {
        return false;
    };
    map.get("status").and_then(Value::as_str) == Some("connected")
        && map.contains_key("version")
        && map.contains_key("script_version")
}

async fn try_shutdown_existing(host: &str, port: u16) -> bool {
    let target_host = if host.trim().is_empty() || host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        host
    };
    let req_future = async {
        if !is_existing_genshin_helper_listener(target_host, port).await {
            return Some(false);
        }
        let mut stream = TcpStream::connect((target_host, port)).await.ok()?;
        let req = format!(
            "POST /shutdown HTTP/1.1\r\nHost: {target_host}:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await.ok()?;
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Some(code == 200)
    };

    matches!(
        tokio::time::timeout(Duration::from_millis(1500), req_future).await,
        Ok(Some(true))
    )
}

async fn bind_with_takeover(host: &str, port: u16) -> CoreResult<TcpListener> {
    let mut freed_existing = false;
    for attempt in 0..5usize {
        match TcpListener::bind((host, port)).await {
            Ok(listener) => return Ok(listener),
            Err(err) => {
                let is_addr_in_use =
                    err.kind() == ErrorKind::AddrInUse || err.raw_os_error() == Some(10048);
                if is_addr_in_use {
                    if !freed_existing && port != 0 {
                        freed_existing = true;
                        if try_shutdown_existing(host, port).await {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                        }
                        continue;
                    }
                    if attempt < 4 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                }
                return Err(CoreError::Io(err));
            }
        }
    }
    unreachable!("loop always returns")
}

// ---------------------------------------------------------------------------
// Broadcast Engine
// ---------------------------------------------------------------------------

fn broadcast_inner(
    inner: &Arc<SyncInner>,
    message: Value,
    feedback_handled: bool,
    ephemeral: bool,
) -> u64 {
    if !inner.is_running.load(Ordering::Acquire) {
        return 0;
    }

    let mut stamped = match message {
        Value::Object(map) => map,
        other => {
            let mut m = Map::new();
            m.insert("data".to_owned(), other);
            m
        }
    };

    let seq = {
        let mut st = inner.poll_state.lock().expect("poll_state lock poisoned");
        st.event_seq += 1;
        let seq = st.event_seq;
        stamped.insert("_seq".to_owned(), json!(seq));

        let msg_type = stamped
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("UNKNOWN")
            .to_owned();

        // Stamp target_provider & owner_tab_id on routed/side-effecting events so multiple
        // open tabs/browsers (same or different providers) never double-mark, cross-talk
        // target lock pills/TSP overlays, or steal window focus on Alt+Q.
        if matches!(
            msg_type.as_str(),
            "NAV_MARK_PIN"
                | "TARGET_LOCK_UPDATED"
                | "NAV_TARGET_UPDATED"
                | "TSP_ROUTE_UPDATED"
                | "FOCUS_MAP_TAB"
                | "LAN_FOCUS_PIN"
                | "LAN_SET_FLOOR"
        ) {
            let inferred_prov = match msg_type.as_str() {
                "NAV_MARK_PIN" => stamped
                    .get("pin_id")
                    .and_then(Value::as_str)
                    .and_then(|id| inner.provider_of_pin_id(id)),
                "TARGET_LOCK_UPDATED" => stamped
                    .get("locked_target")
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("id"))
                    .and_then(Value::as_str)
                    .and_then(|id| inner.provider_of_pin_id(id)),
                "NAV_TARGET_UPDATED" => stamped
                    .get("target")
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("id"))
                    .and_then(Value::as_str)
                    .and_then(|id| inner.provider_of_pin_id(id)),
                _ => None,
            };
            let target_prov = stamped
                .get("target_provider")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .or(inferred_prov)
                .unwrap_or_else(|| inner.current_provider());
            stamped
                .entry("target_provider".to_owned())
                .or_insert_with(|| Value::String(target_prov.clone()));
            if !stamped.contains_key("owner_tab_id")
                && let Some((owner_tid, owner_prov)) = inner.current_owner_snapshot(Instant::now())
                && owner_prov.as_deref().is_none_or(|p| p == target_prov)
            {
                stamped.insert("owner_tab_id".to_owned(), Value::String(owner_tid));
            }
        }

        if msg_type == "DIAGNOSTIC_CAPTURED"
            && let Some(folder_name) = stamped
                .get("folder_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_diag_folder_name(s))
                .map(str::to_owned)
        {
            let tok = inner.mint_diag_token(&folder_name);
            stamped.insert("diag_token".to_owned(), Value::String(tok));
        }

        if stamped.contains_key("error")
            && (stamped.get("ok") == Some(&Value::Bool(false))
                || stamped.get("success") == Some(&Value::Bool(false)))
            && let Some(Value::String(err_msg)) = stamped.get("error")
        {
            let scrubbed = sanitize_http_error_message(err_msg);
            stamped.insert("error".to_owned(), Value::String(scrubbed));
        }

        let stamped_val = Value::Object(stamped);
        let stamped_bytes = Bytes::from(
            serde_json::to_vec(&stamped_val).unwrap_or_else(|_| b"{}".to_vec()),
        );

        if ephemeral {
            st.ephemeral_events
                .insert(msg_type.clone(), (seq, stamped_bytes.clone()));
        } else {
            if st.event_log.len() >= EVENT_LOG_MAXLEN {
                st.event_log.pop_front();
            }
            st.event_log.push_back((seq, stamped_bytes.clone()));
        }

        if msg_type == "SYNC_POSITION_ONLY"
            && stamped_val.get("has_world_coords").and_then(Value::as_bool) == Some(true)
        {
            let floor_str = stamped_val
                .get("hoyolab_floor_name")
                .or_else(|| stamped_val.get("floor_short"))
                .or_else(|| stamped_val.get("floor_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("G");

            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();

            st.last_sync_info = Some(json!({
                "map_id": stamped_val.get("map_id").cloned().unwrap_or(Value::Null),
                "map_name": stamped_val.get("map_name").and_then(Value::as_str).unwrap_or(""),
                "area_id": stamped_val.get("area_id").cloned().unwrap_or(Value::Null),
                "area_name": stamped_val.get("area_name").and_then(Value::as_str).unwrap_or(""),
                "lat": stamped_val.get("lat").cloned().unwrap_or(Value::Null),
                "lng": stamped_val.get("lng").cloned().unwrap_or(Value::Null),
                "is_underground": stamped_val.get("is_underground").and_then(Value::as_bool).unwrap_or(false),
                "floor_id": stamped_val.get("floor_id").cloned().unwrap_or(Value::Null),
                "floor": floor_str,
                "ts": ts,
            }));
        }

        if feedback_handled && seq > 0 {
            let mut fb = inner
                .feedback_seen
                .lock()
                .expect("feedback_seen lock poisoned");
            if fb.len() >= FEEDBACK_SEEN_MAXLEN {
                fb.pop_front();
            }
            fb.push_back(FeedbackSeenEntry {
                seq: seq as i64,
                event_type: msg_type.clone(),
                status: "local_handled".to_owned(),
                ts: Instant::now(),
            });
        }

        if st.active_waiters == 0 {
            if ephemeral {
                let mut replaced = false;
                for (existing_type, existing_bytes) in st.event_queue.iter_mut() {
                    if existing_type == &msg_type {
                        *existing_bytes = stamped_bytes.clone();
                        replaced = true;
                        break;
                    }
                }
                if !replaced {
                    if st.event_queue.len() >= EVENT_QUEUE_MAXLEN {
                        st.event_queue.pop_front();
                    }
                    st.event_queue.push_back((msg_type, stamped_bytes));
                }
            } else {
                if st.event_queue.len() >= EVENT_QUEUE_MAXLEN {
                    st.event_queue.pop_front();
                }
                st.event_queue.push_back((msg_type, stamped_bytes));
            }
        }

        seq
    };

    inner.poll_notify.notify_waiters();
    seq
}

// ---------------------------------------------------------------------------
// Axum Router, CORS/PNA Middleware & Helpers
// ---------------------------------------------------------------------------

fn build_router(inner: Arc<SyncInner>) -> Router {
    Router::new()
        .route("/status", any(handle_status))
        .route("/internal/firefox_token", any(handle_internal_firefox_token))
        .route("/set_engine_state", any(handle_set_engine_state))
        .route("/set_auto_sync", any(handle_set_auto_sync))
        .route("/set_single_monitor", any(handle_set_single_monitor))
        .route("/set_autostart", any(handle_set_autostart))
        .route("/action_feedback", any(handle_action_feedback))
        .route("/tab_visibility", any(handle_tab_visibility))
        .route("/quick_switch", any(handle_quick_switch))
        .route("/shutdown", any(handle_shutdown))
        .route("/set_hotkey", any(handle_set_hotkey))
        .route("/set_hotkeys", any(handle_set_hotkey))
        .route("/check_hotkey_conflicts", any(handle_check_hotkey_conflicts))
        .route("/remap_external_hotkey", any(handle_remap_external_hotkey))
        .route("/restore_external_hotkey", any(handle_restore_external_hotkey))
        .route("/set_gamepad", any(handle_set_gamepad))
        .route("/gamepad/record/start", any(handle_gamepad_record_start))
        .route("/gamepad/record/status", any(handle_gamepad_record_status))
        .route("/gamepad/record/cancel", any(handle_gamepad_record_cancel))
        .route("/check_gamepad_conflicts", any(handle_check_gamepad_conflicts))
        .route("/report_state", any(handle_report_state))
        .route("/browser_state", any(handle_browser_state))
        .route(
            "/trigger_diagnostic",
            any(handle_trigger_diagnostic).layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES)),
        )
        .route("/save_diagnostic_note", any(handle_save_diagnostic_note))
        .route(
            "/attach_diagnostic_browser",
            any(handle_attach_diagnostic_browser)
                .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES)),
        )
        .route("/open_diagnostics", any(handle_open_diagnostics))
        .route("/minimap_preview", any(handle_minimap_preview))
        .route("/trigger_sync", any(handle_trigger_sync))
        .route("/set_language", any(handle_set_language))
        .route("/set_minimap_tracking", any(handle_set_minimap_tracking))
        .route("/set_nav_hud", any(handle_set_nav_hud))
        .route("/set_radar", any(handle_set_radar))
        .route("/set_audio", any(handle_set_audio))
        .route(
            "/nearby_pins",
            any(handle_nearby_pins).layer(DefaultBodyLimit::max(MEDIUM_HTTP_BODY_BYTES)),
        )
        .route("/nav_command", any(handle_nav_command))
        .route(
            "/route",
            any(handle_route).layer(DefaultBodyLimit::max(LARGE_HTTP_BODY_BYTES)),
        )
        .route(
            "/local_sync",
            any(handle_local_sync).layer(DefaultBodyLimit::max(LARGE_HTTP_BODY_BYTES)),
        )
        .route(
            "/plan_tsp_route",
            any(handle_plan_tsp_route).layer(DefaultBodyLimit::max(MEDIUM_HTTP_BODY_BYTES)),
        )
        .route("/lan_companion", any(handle_lan_companion))
        .route(
            "/lan_pins",
            any(handle_lan_pins).layer(DefaultBodyLimit::max(LARGE_HTTP_BODY_BYTES)),
        )
        .route("/launch_borderless", any(handle_launch_borderless))
        .route(
            "/cross_map_export",
            any(handle_cross_map_export).layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES)),
        )
        .route(
            "/calibrate_provider",
            any(handle_calibrate_provider).layer(DefaultBodyLimit::max(MEDIUM_HTTP_BODY_BYTES)),
        )
        .route(
            "/cross_map_import_preview",
            any(handle_cross_map_import_preview).layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES)),
        )
        .route(
            "/cross_map_import_history",
            any(handle_cross_map_import_history)
                .layer(DefaultBodyLimit::max(MEDIUM_HTTP_BODY_BYTES)),
        )
        .route("/app_update", any(handle_app_update))
        .route("/wish_url", any(handle_wish_url))
        .route(
            "/guide_video_frame",
            any(handle_guide_video_frame).layer(DefaultBodyLimit::max(GUIDE_VIDEO_FRAME_MAX_BYTES)),
        )
        .route(
            "/video_follow_frame",
            any(handle_video_follow_frame)
                .layer(DefaultBodyLimit::max(VIDEO_FOLLOW_FRAME_MAX_BYTES)),
        )
        .route("/ws/video_follow", any(handle_video_follow_ws))
        .route("/poll", any(handle_poll))
        .fallback(handle_not_found)
        .layer(DefaultBodyLimit::max(DEFAULT_HTTP_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&inner),
            cors_pna_middleware,
        ))
        .with_state(inner)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OriginPolicy {
    NoOrigin,
    ChromeExtension(String),
    FirefoxExtension(String),
    DocsStatusOnly(String),
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CorsGrant {
    None,
    Extension(String),
    DocsStatusOnly(String),
}

struct RequestAccessInput<'a> {
    host: Option<&'a str>,
    host_count: usize,
    origin: Option<&'a str>,
    origin_count: usize,
    sec_fetch_site: Option<&'a str>,
    sec_fetch_site_count: usize,
    sec_fetch_mode: Option<&'a str>,
    sec_fetch_mode_count: usize,
    sec_fetch_dest: Option<&'a str>,
    sec_fetch_dest_count: usize,
    acrm: Option<&'a str>,
    acrm_count: usize,
    firefox_token: Option<&'a str>,
    firefox_token_count: usize,
    expected_firefox_token: &'a str,
    caller_tier: Option<&'a str>,
    caller_tier_count: usize,
    method: &'a Method,
    path: &'a str,
    is_options: bool,
    expected_port: u16,
    peer_verdict: Option<LoopbackPeerVerdict>,
    has_peer_inspector: bool,
}

#[cfg(windows)]
fn resolve_loopback_peer_pid(peer_addr: SocketAddr, expected_server_port: u16) -> Option<u32> {
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
        MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };

    const AF_INET_V4: u32 = 2;
    const AF_INET_V6: u32 = 23;
    const INITIAL_WORDS: usize = 4096; // 16 KiB initial scratch buffer
    const MAX_RETAINED_WORDS: usize = 524_288; // Shrink back if > 2 MiB

    thread_local! {
        static TCP_TABLE_SCRATCH: std::cell::RefCell<Vec<u32>> =
            std::cell::RefCell::new(vec![0u32; INITIAL_WORDS]);
    }

    let client_port = peer_addr.port();

    TCP_TABLE_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        let res = match peer_addr {
            SocketAddr::V4(v4) => {
                let client_ip_ne = u32::from_ne_bytes(v4.ip().octets());
                let mut found_pid = None;
                for _ in 0..3 {
                    let mut size = (buf.len() * 4) as u32;
                    // SAFETY: `buf` is 4-byte aligned with `size` bytes available.
                    let ret = unsafe {
                        GetExtendedTcpTable(
                            Some(buf.as_mut_ptr().cast()),
                            &mut size,
                            false,
                            AF_INET_V4,
                            TCP_TABLE_OWNER_PID_CONNECTIONS,
                            0,
                        )
                    };
                    if ret == ERROR_INSUFFICIENT_BUFFER.0 {
                        let needed_words = (size as usize).div_ceil(4).max(INITIAL_WORDS);
                        buf.resize(needed_words, 0);
                        continue;
                    }
                    if ret != NO_ERROR.0 {
                        break;
                    }
                    let ptr = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
                    // SAFETY: `GetExtendedTcpTable` initialized `dwNumEntries`.
                    let num = unsafe { (*ptr).dwNumEntries as usize };
                    let header = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
                    let Some(needed) = num
                        .checked_mul(std::mem::size_of::<MIB_TCPROW_OWNER_PID>())
                        .and_then(|a| header.checked_add(a))
                    else {
                        break;
                    };
                    if needed > buf.len() * 4 || num == 0 {
                        break;
                    }
                    // SAFETY: `needed <= buf.len() * 4`.
                    let rows = unsafe { std::slice::from_raw_parts((*ptr).table.as_ptr(), num) };
                    for row in rows {
                        if row.dwState != MIB_TCP_STATE_ESTAB.0 as u32 {
                            continue;
                        }
                        let lport = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                        let rport = u16::from_be((row.dwRemotePort & 0xFFFF) as u16);
                        if row.dwLocalAddr == client_ip_ne
                            && lport == client_port
                            && (expected_server_port == 0 || rport == expected_server_port)
                            && row.dwOwningPid != 0
                        {
                            found_pid = Some(row.dwOwningPid);
                            break;
                        }
                    }
                    break;
                }
                found_pid
            }
            SocketAddr::V6(v6) => {
                let client_octets = v6.ip().octets();
                let mut found_pid = None;
                for _ in 0..3 {
                    let mut size = (buf.len() * 4) as u32;
                    // SAFETY: `buf` is 4-byte aligned with `size` bytes available.
                    let ret = unsafe {
                        GetExtendedTcpTable(
                            Some(buf.as_mut_ptr().cast()),
                            &mut size,
                            false,
                            AF_INET_V6,
                            TCP_TABLE_OWNER_PID_CONNECTIONS,
                            0,
                        )
                    };
                    if ret == ERROR_INSUFFICIENT_BUFFER.0 {
                        let needed_words = (size as usize).div_ceil(4).max(INITIAL_WORDS);
                        buf.resize(needed_words, 0);
                        continue;
                    }
                    if ret != NO_ERROR.0 {
                        break;
                    }
                    let ptr = buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
                    // SAFETY: `GetExtendedTcpTable` initialized `dwNumEntries`.
                    let num = unsafe { (*ptr).dwNumEntries as usize };
                    let header = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
                    let Some(needed) = num
                        .checked_mul(std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>())
                        .and_then(|a| header.checked_add(a))
                    else {
                        break;
                    };
                    if needed > buf.len() * 4 || num == 0 {
                        break;
                    }
                    // SAFETY: `needed <= buf.len() * 4`.
                    let rows = unsafe { std::slice::from_raw_parts((*ptr).table.as_ptr(), num) };
                    for row in rows {
                        if row.dwState != MIB_TCP_STATE_ESTAB.0 as u32 {
                            continue;
                        }
                        let lport = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                        let rport = u16::from_be((row.dwRemotePort & 0xFFFF) as u16);
                        if row.ucLocalAddr == client_octets
                            && lport == client_port
                            && (expected_server_port == 0 || rport == expected_server_port)
                            && row.dwOwningPid != 0
                        {
                            found_pid = Some(row.dwOwningPid);
                            break;
                        }
                    }
                    break;
                }
                found_pid
            }
        };
        if buf.len() > MAX_RETAINED_WORDS {
            buf.truncate(INITIAL_WORDS);
            buf.shrink_to(INITIAL_WORDS);
        }
        res
    })
}

#[cfg(target_os = "linux")]
fn resolve_loopback_peer_pid(peer_addr: SocketAddr, expected_server_port: u16) -> Option<u32> {
    gh_core::linux_procnet::resolve_loopback_peer_pid(peer_addr, expected_server_port)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn resolve_loopback_peer_pid(_peer_addr: SocketAddr, _expected_server_port: u16) -> Option<u32> {
    None
}

fn is_map_tab_route_allowed(path: &str, method: &Method, is_options: bool, acrm: Option<&str>) -> bool {
    let check_method = |allowed_get: bool, allowed_post: bool| -> bool {
        if is_options {
            match acrm.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
                Some("GET") => allowed_get,
                Some("POST") => allowed_post,
                None => allowed_get || allowed_post,
                Some(_) => false,
            }
        } else {
            (*method == Method::GET && allowed_get) || (*method == Method::POST && allowed_post)
        }
    };
    match path {
        "/status" | "/poll" => check_method(true, false),
        "/route" | "/local_sync" => check_method(true, true),
        "/report_state"
        | "/tab_visibility"
        | "/nearby_pins"
        | "/lan_pins"
        | "/nav_command"
        | "/action_feedback"
        | "/plan_tsp_route"
        | "/cross_map_export"
        | "/calibrate_provider"
        | "/save_diagnostic_note"
        | "/open_diagnostics" => check_method(false, true),
        _ => false,
    }
}

fn is_privileged_no_origin_route(path: &str, method: &Method) -> bool {
    if (path == "/app_update" || path == "/local_sync") && *method == Method::GET {
        return false;
    }
    matches!(
        path,
        "/wish_url"
            | "/launch_borderless"
            | "/set_autostart"
            | "/app_update"
            | "/local_sync"
            | "/lan_companion"
            | "/remap_external_hotkey"
            | "/restore_external_hotkey"
            | "/check_hotkey_conflicts"
            | "/cross_map_import_preview"
            | "/cross_map_import_history"
            | "/trigger_diagnostic"
            | "/attach_diagnostic_browser"
            | "/open_diagnostics"
            | "/save_diagnostic_note"
            | "/minimap_preview"
            | "/set_hotkey"
            | "/set_hotkeys"
            | "/set_gamepad"
            | "/shutdown"
    )
}

fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn classify_origin(origin_raw: Option<&str>) -> OriginPolicy {
    let Some(raw) = origin_raw else {
        return OriginPolicy::NoOrigin;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b < 0x20 || b == 0x7f)
    {
        return OriginPolicy::Rejected;
    }

    let expected_chrome = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);
    if trimmed.eq_ignore_ascii_case(&expected_chrome) {
        return OriginPolicy::ChromeExtension(expected_chrome);
    }

    if let Some((scheme, rest)) = trimmed.split_once("://")
        && scheme.eq_ignore_ascii_case("moz-extension")
        && is_valid_uuid(rest)
    {
        return OriginPolicy::FirefoxExtension(format!(
            "moz-extension://{}",
            rest.to_ascii_lowercase()
        ));
    }

    if trimmed.eq_ignore_ascii_case(DOCS_ALLOWED_ORIGIN) {
        return OriginPolicy::DocsStatusOnly(DOCS_ALLOWED_ORIGIN.to_owned());
    }

    OriginPolicy::Rejected
}

fn is_allowed_loopback_host(host_raw: Option<&str>, expected_port: u16) -> bool {
    let Some(raw) = host_raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if raw.bytes().any(|b| {
        b.is_ascii_whitespace() || b < 0x20 || b == 0x7f || matches!(b, b'@' | b'/' | b'\\')
    }) {
        return false;
    }

    let (host_part, port_opt) = if let Some(rest) = raw.strip_prefix('[') {
        let Some(end_bracket) = rest.find(']') else {
            return false;
        };
        let addr = &rest[..end_bracket];
        let tail = &rest[end_bracket + 1..];
        let port_str = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (addr, port_str)
    } else if let Some((h, p)) = raw.split_once(':') {
        if p.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (raw, None)
    };

    let host_ok = host_part == "127.0.0.1"
        || host_part.eq_ignore_ascii_case("localhost")
        || host_part == "::1";
    if !host_ok {
        return false;
    }

    if let Some(p_str) = port_opt {
        if p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(p) = p_str.parse::<u16>() else {
            return false;
        };
        if p == 0 || (expected_port != 0 && p != expected_port) {
            return false;
        }
    }
    true
}

fn is_rejected_fetch_metadata(
    method: &Method,
    path: &str,
    is_options: bool,
    sec_fetch_site: Option<&str>,
    sec_fetch_mode: Option<&str>,
    sec_fetch_dest: Option<&str>,
) -> bool {
    if sec_fetch_site.is_none() && sec_fetch_mode.is_none() && sec_fetch_dest.is_none() {
        return false;
    }
    if !is_options && (*method != Method::GET || path == "/internal/firefox_token") {
        return true;
    }
    let mode_ok = sec_fetch_mode
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|m| m == "cors");
    if !mode_ok {
        return true;
    }
    if let Some(dest) = sec_fetch_dest.map(|s| s.trim().to_ascii_lowercase())
        && dest != "empty"
    {
        return true;
    }
    // Chromium MV3 extension service workers with host_permissions omit `Origin` on `GET`
    // requests and send `Sec-Fetch-Site: none`, `Sec-Fetch-Mode: cors`, `Sec-Fetch-Dest: empty`.
    // Address-bar navigations send `Sec-Fetch-Mode: navigate` / `Sec-Fetch-Dest: document`
    // (already rejected above), and `POST` or `/internal/firefox_token` with Fetch Metadata
    // are also rejected above. Reject `same-origin` since this loopback API serves no HTML.
    if let Some(site) = sec_fetch_site.map(|s| s.trim().to_ascii_lowercase())
        && site == "same-origin"
    {
        return true;
    }
    false
}

fn is_mutating_route(path: &str) -> bool {
    matches!(
        path,
        "/set_engine_state"
            | "/set_auto_sync"
            | "/set_single_monitor"
            | "/set_autostart"
            | "/action_feedback"
            | "/tab_visibility"
            | "/quick_switch"
            | "/shutdown"
            | "/set_hotkey"
            | "/set_hotkeys"
            | "/check_hotkey_conflicts"
            | "/remap_external_hotkey"
            | "/restore_external_hotkey"
            | "/set_gamepad"
            | "/gamepad/record/start"
            | "/gamepad/record/cancel"
            | "/check_gamepad_conflicts"
            | "/report_state"
            | "/trigger_diagnostic"
            | "/save_diagnostic_note"
            | "/attach_diagnostic_browser"
            | "/open_diagnostics"
            | "/trigger_sync"
            | "/set_language"
            | "/set_minimap_tracking"
            | "/set_nav_hud"
            | "/set_radar"
            | "/set_audio"
            | "/nearby_pins"
            | "/nav_command"
            | "/plan_tsp_route"
            | "/lan_companion"
            | "/lan_pins"
            | "/launch_borderless"
            | "/cross_map_export"
            | "/calibrate_provider"
            | "/cross_map_import_preview"
            | "/wish_url"
            | "/guide_video_frame"
            | "/video_follow_frame"
    )
}

fn is_read_only_route(path: &str) -> bool {
    matches!(
        path,
        "/status"
            | "/poll"
            | "/browser_state"
            | "/minimap_preview"
            | "/gamepad/record/status"
            | "/internal/firefox_token"
            | "/ws/video_follow"
    )
}

fn is_dual_method_route(path: &str) -> bool {
    matches!(
        path,
        "/route" | "/local_sync" | "/app_update" | "/cross_map_import_history"
    )
}

/// Read-only routes a Chromium extension may `GET` from another Windows account on the same
/// desktop. This happens when a standard user starts the app through a separate admin account:
/// the browser and the app then run as different users. Chromium omits `Origin` on `GET`, so
/// without this the extension could send commands but never read `/status`, and showed Offline.
fn is_cross_account_read_route(path: &str) -> bool {
    matches!(
        path,
        "/status" | "/poll" | "/route" | "/local_sync" | "/app_update" | "/gamepad/record/status"
    )
}

/// `GET` with the exact Fetch Metadata of an MV3 extension service worker (`none`/`cors`/`empty`).
fn is_extension_worker_get(input: &RequestAccessInput<'_>) -> bool {
    let is = |v: Option<&str>, want: &str| v.is_some_and(|s| s.trim().eq_ignore_ascii_case(want));
    !input.is_options
        && *input.method == Method::GET
        && is(input.sec_fetch_site, "none")
        && is(input.sec_fetch_mode, "cors")
        && is(input.sec_fetch_dest, "empty")
}

fn evaluate_request_access(input: RequestAccessInput<'_>) -> Result<CorsGrant, ()> {
    if input.host_count != 1
        || input.origin_count > 1
        || input.sec_fetch_site_count > 1
        || input.sec_fetch_mode_count > 1
        || input.sec_fetch_dest_count > 1
        || input.acrm_count > 1
        || input.firefox_token_count > 1
        || input.caller_tier_count > 1
    {
        return Err(());
    }
    if !is_allowed_loopback_host(input.host, input.expected_port) {
        return Err(());
    }
    let caller_is_map_tab = input
        .caller_tier
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("map-tab"));
    if caller_is_map_tab
        && !is_map_tab_route_allowed(input.path, input.method, input.is_options, input.acrm)
    {
        return Err(());
    }
    match classify_origin(input.origin) {
        OriginPolicy::Rejected => Err(()),
        OriginPolicy::ChromeExtension(orig) => {
            if input.path == "/internal/firefox_token" {
                return Err(());
            }
            // The `Origin` header alone proves nothing: any native program can send it. Require a
            // normal process on this desktop (or a verified Chromium NetworkServiceSandbox LPAC
            // child of a normal same-user browser parent), so other logon sessions and arbitrary
            // sandboxed (AppContainer / Low-IL) programs cannot pose as the extension. The account
            // may differ (see `is_cross_account_read_route`).
            if !input.is_options
                && input.has_peer_inspector
                && !input.peer_verdict.is_some_and(|v| {
                    v.same_session
                        && ((!v.is_app_container && !v.is_low_integrity)
                            || v.is_browser_network_service)
                })
            {
                return Err(());
            }
            Ok(CorsGrant::Extension(orig))
        }
        OriginPolicy::FirefoxExtension(orig) => {
            if input.path == "/internal/firefox_token" {
                return Err(());
            }
            if !input.is_options {
                let expected = input.expected_firefox_token.as_bytes();
                let provided = input.firefox_token.map(str::trim).unwrap_or("").as_bytes();
                if expected.is_empty()
                    || provided.len() != expected.len()
                    || !bool::from(provided.ct_eq(expected))
                {
                    return Err(());
                }
            }
            Ok(CorsGrant::Extension(orig))
        }
        OriginPolicy::DocsStatusOnly(orig) => {
            let path_ok = input.path == "/status";
            let method_ok = if input.is_options {
                input
                    .acrm
                    .is_none_or(|m| m.trim().eq_ignore_ascii_case("GET"))
            } else {
                *input.method == Method::GET
            };
            if path_ok && method_ok {
                Ok(CorsGrant::DocsStatusOnly(orig))
            } else {
                Err(())
            }
        }
        OriginPolicy::NoOrigin => {
            if is_rejected_fetch_metadata(
                input.method,
                input.path,
                input.is_options,
                input.sec_fetch_site,
                input.sec_fetch_mode,
                input.sec_fetch_dest,
            ) {
                return Err(());
            }
            if input.has_peer_inspector {
                let Some(v) = input.peer_verdict else {
                    return Err(());
                };
                if v.is_app_container || v.is_low_integrity {
                    // Narrow exception for Chromium Windows `NetworkServiceSandbox` (LPAC
                    // AppContainer + Low-IL) MV3 service-worker GETs which omit `Origin`.
                    // Never allow arbitrary AppContainer/Low-IL, un-Origined POSTs,
                    // `/internal/firefox_token`, or `/shutdown`.
                    let allow_browser_ns = v.is_browser_network_service
                        && v.same_user_sid
                        && is_extension_worker_get(&input)
                        && input.path != "/internal/firefox_token";
                    if !allow_browser_ns {
                        return Err(());
                    }
                }
                if !v.same_user_sid {
                    let allow_cross_account_worker_get = v.same_session
                        && is_cross_account_read_route(input.path)
                        && is_extension_worker_get(&input);
                    let allow_cross_account_sibling_host = v.same_session
                        && v.peer_is_sibling_host_exe
                        && !input.is_options
                        && ((matches!(input.path, "/internal/firefox_token" | "/status")
                            && *input.method == Method::GET)
                            || (matches!(input.path, "/set_engine_state" | "/shutdown")
                                && *input.method == Method::POST));
                    return if allow_cross_account_worker_get || allow_cross_account_sibling_host {
                        Ok(CorsGrant::None)
                    } else {
                        Err(())
                    };
                }
                if v.server_is_elevated {
                    let full_privilege = v.same_pid || v.peer_is_elevated;
                    if input.path == "/internal/firefox_token" {
                        if !(full_privilege || v.peer_is_sibling_host_exe) {
                            return Err(());
                        }
                    } else if is_privileged_no_origin_route(input.path, input.method)
                        && !(full_privilege
                            || (v.peer_is_sibling_host_exe
                                && matches!(
                                    input.path,
                                    "/status"
                                        | "/internal/firefox_token"
                                        | "/set_engine_state"
                                        | "/shutdown"
                                )))
                    {
                        return Err(());
                    }
                }
            }
            Ok(CorsGrant::None)
        }
    }
}

fn attach_cors_pna_headers(resp: &mut Response, grant: &CorsGrant) {
    let is_ws_upgrade = resp.status() == StatusCode::SWITCHING_PROTOCOLS;
    let headers = resp.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if !is_ws_upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
    }

    match grant {
        CorsGrant::Extension(origin) => {
            if let Ok(origin_val) = HeaderValue::from_str(origin) {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin_val);
            }
            headers.insert(
                ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST, OPTIONS"),
            );
            headers.insert(
                ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static(
                    "Content-Type, Accept, X-GH-Firefox-Token, X-GH-Caller-Tier",
                ),
            );
            headers.insert(HEADER_ALLOW_PRIVATE_NETWORK, HeaderValue::from_static("true"));
        }
        CorsGrant::DocsStatusOnly(origin) => {
            if let Ok(origin_val) = HeaderValue::from_str(origin) {
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin_val);
            }
            headers.insert(
                ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, OPTIONS"),
            );
            headers.insert(
                ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Content-Type, Accept"),
            );
            headers.insert(HEADER_ALLOW_PRIVATE_NETWORK, HeaderValue::from_static("true"));
        }
        CorsGrant::None => {}
    }
}

fn forbidden_no_cors_response() -> Response {
    let mut resp = json_response(
        StatusCode::FORBIDDEN,
        &json!({"ok": false, "error": "Forbidden"}),
    );
    let headers = resp.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    resp
}

fn header_str_checked<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, ()> {
    match headers.get(name) {
        Some(v) => v.to_str().map(Some).map_err(|_| ()),
        None => Ok(None),
    }
}

async fn cors_pna_middleware(
    State(inner): State<Arc<SyncInner>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<PeerAddr>>()
        .map(|ConnectInfo(PeerAddr(addr))| *addr);
    if let Some(addr) = peer_addr
        && !addr.ip().is_loopback()
    {
        return forbidden_no_cors_response();
    }

    let headers = req.headers();
    let host_count = headers.get_all(HOST).iter().count();
    let origin_count = headers.get_all(ORIGIN).iter().count();
    let sec_fetch_site_count = headers.get_all(&HEADER_SEC_FETCH_SITE).iter().count();
    let sec_fetch_mode_count = headers.get_all(&HEADER_SEC_FETCH_MODE).iter().count();
    let sec_fetch_dest_count = headers.get_all(&HEADER_SEC_FETCH_DEST).iter().count();
    let acrm_count = headers.get_all(&HEADER_ACRM).iter().count();
    let firefox_token_count = headers.get_all(&HEADER_FIREFOX_TOKEN).iter().count();
    let caller_tier_count = headers.get_all(&HEADER_CALLER_TIER).iter().count();
    let Ok(host) = header_str_checked(headers, &HOST) else {
        return forbidden_no_cors_response();
    };
    let Ok(origin) = header_str_checked(headers, &ORIGIN) else {
        return forbidden_no_cors_response();
    };
    let Ok(sec_fetch_site) = header_str_checked(headers, &HEADER_SEC_FETCH_SITE) else {
        return forbidden_no_cors_response();
    };
    let Ok(sec_fetch_mode) = header_str_checked(headers, &HEADER_SEC_FETCH_MODE) else {
        return forbidden_no_cors_response();
    };
    let Ok(sec_fetch_dest) = header_str_checked(headers, &HEADER_SEC_FETCH_DEST) else {
        return forbidden_no_cors_response();
    };
    let Ok(acrm) = header_str_checked(headers, &HEADER_ACRM) else {
        return forbidden_no_cors_response();
    };
    let Ok(firefox_token_hdr) = header_str_checked(headers, &HEADER_FIREFOX_TOKEN) else {
        return forbidden_no_cors_response();
    };
    let Ok(caller_tier) = header_str_checked(headers, &HEADER_CALLER_TIER) else {
        return forbidden_no_cors_response();
    };

    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    // Browser WebSocket API cannot set custom headers; allow `?firefox_token=...` ONLY on
    // `/ws/video_follow` when `X-GH-Firefox-Token` header is absent (same constant-time check).
    let query_ff_tok = if path == "/ws/video_follow" && firefox_token_hdr.is_none() {
        req.uri().query().and_then(|q| {
            let mut found: Option<String> = None;
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k == "firefox_token"
                    && !v.is_empty()
                {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(v.to_owned());
                }
            }
            found
        })
    } else {
        None
    };
    let firefox_token = firefox_token_hdr.or(query_ff_tok.as_deref());
    let firefox_token_count = if firefox_token_count == 0 && query_ff_tok.is_some() {
        1
    } else {
        firefox_token_count
    };
    let expected_port = inner.port.load(Ordering::Acquire);
    let is_options = method == Method::OPTIONS;
    let is_sensitive_no_store = matches!(
        path.as_str(),
        "/wish_url"
            | "/internal/firefox_token"
            | "/lan_companion"
            | "/cross_map_import_history"
            | "/local_sync"
            | "/ws/video_follow"
    );

    let has_peer_inspector = inner.peer_inspector.is_some();
    let inspect_peer = match classify_origin(origin) {
        OriginPolicy::NoOrigin => true,
        OriginPolicy::ChromeExtension(_) => !is_options,
        _ => false,
    };
    let peer_verdict = if inspect_peer && has_peer_inspector {
        peer_addr.and_then(|addr| inner.resolve_peer_verdict(addr, expected_port))
    } else {
        None
    };

    let Ok(grant) = evaluate_request_access(RequestAccessInput {
        host,
        host_count,
        origin,
        origin_count,
        sec_fetch_site,
        sec_fetch_site_count,
        sec_fetch_mode,
        sec_fetch_mode_count,
        sec_fetch_dest,
        sec_fetch_dest_count,
        acrm,
        acrm_count,
        firefox_token,
        firefox_token_count,
        expected_firefox_token: &inner.firefox_auth_token,
        caller_tier,
        caller_tier_count,
        method: &method,
        path: &path,
        is_options,
        expected_port,
        peer_verdict,
        has_peer_inspector,
    }) else {
        let mut resp = forbidden_no_cors_response();
        if is_sensitive_no_store {
            attach_no_store_headers(&mut resp);
        }
        return resp;
    };

    if is_options {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        resp.headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
        attach_cors_pna_headers(&mut resp, &grant);
        if is_sensitive_no_store {
            attach_no_store_headers(&mut resp);
        }
        return resp;
    }

    let method_forbidden = (is_mutating_route(&path) && method != Method::POST)
        || (is_read_only_route(&path) && method != Method::GET)
        || (is_dual_method_route(&path) && !matches!(method, Method::GET | Method::POST));
    if method_forbidden {
        let mut resp = json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
        attach_cors_pna_headers(&mut resp, &grant);
        if is_sensitive_no_store {
            attach_no_store_headers(&mut resp);
        }
        return resp;
    }

    let mut resp = next.run(req).await;
    attach_cors_pna_headers(&mut resp, &grant);
    if path == "/guide_video_frame" && resp.status().is_success() {
        // A connection per picture leaves thousands of closed ones behind, and every now and then
        // opening the next one then hangs for 0.25-1 s: the video visibly froze. Access is still
        // checked for every request above.
        resp.headers_mut().remove(CONNECTION);
    }
    if is_sensitive_no_store {
        attach_no_store_headers(&mut resp);
    }
    resp
}

fn sanitize_http_error_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Request failed".to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("refusing symlink or ntfs reparse point")
        || lower.contains("reparse/junction")
    {
        return "Refusing unsafe reparse/symlink path".to_owned();
    }
    if lower.contains("non-directory component at") {
        return "Invalid non-directory path component".to_owned();
    }

    let mut out = String::with_capacity(trimmed.len());
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        // UNC / extended Windows prefix (`\\?\...`, `\\.\...`, `\\server\...`)
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '\\' {
            out.push_str("<local-path>");
            while i < chars.len()
                && !matches!(chars[i], '\r' | '\n' | '"' | '\'' | ',' | ';' | ')' | ']')
                && !(chars[i] == ':' && chars.get(i + 1).is_none_or(|c| c.is_whitespace()))
            {
                i += 1;
            }
            continue;
        }
        // Drive-letter Windows path (`C:\...` or `C:/...`), leaving `https://` untouched
        let prev_is_boundary = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        if prev_is_boundary
            && chars[i].is_ascii_alphabetic()
            && i + 2 < chars.len()
            && chars[i + 1] == ':'
            && matches!(chars[i + 2], '\\' | '/')
        {
            out.push_str("<local-path>");
            i += 3;
            while i < chars.len()
                && !matches!(chars[i], '\r' | '\n' | '"' | '\'' | ',' | ';' | ')' | ']')
                && !(chars[i] == ':' && chars.get(i + 1).is_none_or(|c| c.is_whitespace()))
            {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn bytes_json_response(status: StatusCode, body: Bytes) -> Response {
    let mut resp = (status, body).into_response();
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp
}

fn json_response(status: StatusCode, payload: &Value) -> Response {
    let maybe_scrubbed: Value;
    let payload_ref = match payload {
        Value::Object(obj)
            if (obj.contains_key("error") || obj.contains_key("message"))
                && (status != StatusCode::OK
                    || obj.get("ok") == Some(&Value::Bool(false))
                    || obj.get("success") == Some(&Value::Bool(false))) =>
        {
            let mut copy = obj.clone();
            for field in ["error", "message"] {
                if let Some(Value::String(err_msg)) = copy.get(field) {
                    copy.insert(
                        field.to_owned(),
                        Value::String(sanitize_http_error_message(err_msg)),
                    );
                }
            }
            maybe_scrubbed = Value::Object(copy);
            &maybe_scrubbed
        }
        _ => payload,
    };
    let body = serde_json::to_vec(payload_ref).unwrap_or_else(|_| b"{}".to_vec());
    bytes_json_response(status, Bytes::from(body))
}

fn parse_lenient_json_map(bytes: &Bytes) -> Map<String, Value> {
    if bytes.is_empty() {
        return Map::new();
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn mark_client_poll(inner: &SyncInner) {
    let mut st = inner.poll_state.lock().expect("poll_state lock poisoned");
    st.last_client_poll_ts = Some(Instant::now());
}

fn mark_map_tab_poll(inner: &SyncInner) {
    let now = Instant::now();
    let mut st = inner.poll_state.lock().expect("poll_state lock poisoned");
    st.last_client_poll_ts = Some(now);
    st.last_map_tab_poll_ts = Some(now);
}

fn clear_client_poll(inner: &SyncInner) {
    let mut st = inner.poll_state.lock().expect("poll_state lock poisoned");
    st.last_client_poll_ts = None;
    st.last_map_tab_poll_ts = None;
}

fn json_truthy(v: Option<&Value>, default: bool) -> bool {
    match v {
        None => default,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn json_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn json_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn json_str_trimmed(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

fn save_standalone_config(inner: &SyncInner, cfg: &AppConfig) {
    if let Some(ref path) = inner.config_path {
        let _ = cfg.save_to_file(path);
    }
}

fn push_standalone_lan_snapshot(inner: &SyncInner, force: bool) {
    if !inner.lan_companion.is_running() {
        return;
    }
    let payload = {
        let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
        let cur_target = nav
            .controller
            .current_target()
            .map(NavPin::to_wire_json)
            .unwrap_or(Value::Null);
        let excluded = nav.controller.excluded_ids();
        let nearby: Vec<Value> = nav
            .controller
            .pins()
            .into_iter()
            .filter(|p| !excluded.contains(&p.id))
            .take(50)
            .map(NavPin::to_wire_json)
            .collect();
        json!({
            "target_pin": cur_target,
            "nearby_pins": nearby,
            "route_legs": nav.route_legs,
        })
    };
    inner.lan_companion.broadcast_state(payload, force);
}

async fn handle_not_found() -> Response {
    json_response(
        StatusCode::NOT_FOUND,
        &json!({"ok": false, "error": "Not Found"}),
    )
}

// ---------------------------------------------------------------------------
// Route Handlers (27 logical routes / 28 URL paths)
// ---------------------------------------------------------------------------

async fn handle_status(State(inner): State<Arc<SyncInner>>, headers: HeaderMap) -> Response {
    if matches!(
        classify_origin(headers.get(ORIGIN).and_then(|v| v.to_str().ok())),
        OriginPolicy::DocsStatusOnly(_)
    ) {
        return json_response(
            StatusCode::OK,
            &json!({
                "status": "connected",
                "version": gh_core::APP_VERSION,
            }),
        );
    }
    mark_client_poll(&inner);

    let (queue_len, latest_seq, last_sync) = {
        let st = inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned");
        (st.event_queue.len(), st.event_seq, st.last_sync_info.clone())
    };
    let engine_active = inner.engine_active.load(Ordering::Acquire);
    let lan_running = inner.lan_companion.is_running();
    let edit_mode = inner
        .nav_state
        .lock()
        .expect("nav_state lock poisoned")
        .edit_mode;

    let mut status = {
        let cfg = inner.config.read().expect("config lock poisoned");
        StatusResponse::from_config(&cfg)
    };
    status.queue_len = queue_len;
    status.latest_seq = latest_seq;
    status.engine_active = engine_active;
    status.lan_companion_running = lan_running;
    status.nav_hud_edit_mode = edit_mode;
    status.last_sync = last_sync.clone();

    let resolved_lang = resolve_language(Some(&status.language_setting), None);
    status.language = resolved_lang.to_owned();

    let mut out_map = match serde_json::to_value(&status) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let overrides = tokio::task::spawn_blocking(move || cb.get_status_overrides())
            .await
            .unwrap_or(Value::Null);
        if let Value::Object(ov_map) = overrides {
            for (k, v) in ov_map {
                if (k == "queue_len" || k == "latest_seq")
                    || (k == "last_sync" && v.is_null() && last_sync.is_some())
                {
                    continue;
                }
                out_map.insert(k, v);
            }
        }
    }

    json_response(StatusCode::OK, &Value::Object(out_map))
}

async fn handle_set_engine_state(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let mut active = json_truthy(req.get("active"), true);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt
        && let Ok(Ok(res)) =
            tokio::task::spawn_blocking(move || cb.on_engine_state_change(active)).await
    {
        active = res;
    }
    inner.engine_active.store(active, Ordering::Release);

    broadcast_inner(
        &inner,
        json!({"type": "ENGINE_STATE_UPDATED", "engine_active": active}),
        false,
        false,
    );
    json_response(StatusCode::OK, &json!({"ok": true, "engine_active": active}))
}

async fn handle_set_auto_sync(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let req = parse_lenient_json_map(&body);
    let mut enabled = json_truthy(req.get("auto_sync_m"), true);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        if let Ok(Ok(res)) =
            tokio::task::spawn_blocking(move || cb.on_auto_sync_change(enabled)).await
        {
            enabled = res;
        }
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.auto_sync_m = enabled;
        save_standalone_config(&inner, &cfg);
    }

    broadcast_inner(
        &inner,
        json!({"type": "AUTO_SYNC_UPDATED", "auto_sync_m": enabled}),
        false,
        false,
    );
    json_response(StatusCode::OK, &json!({"ok": true, "auto_sync_m": enabled}))
}

async fn handle_set_single_monitor(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let req = parse_lenient_json_map(&body);
    let mut enabled = json_truthy(req.get("single_monitor_mode"), false);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        if let Ok(Ok(res)) =
            tokio::task::spawn_blocking(move || cb.on_single_monitor_change(enabled)).await
        {
            enabled = res;
        }
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.single_monitor_mode = enabled;
        save_standalone_config(&inner, &cfg);
    }

    broadcast_inner(
        &inner,
        json!({"type": "SINGLE_MONITOR_UPDATED", "single_monitor_mode": enabled}),
        false,
        false,
    );
    json_response(
        StatusCode::OK,
        &json!({"ok": true, "single_monitor_mode": enabled}),
    )
}

async fn handle_set_autostart(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let req = parse_lenient_json_map(&body);
    let enabled = json_truthy(req.get("enabled").or_else(|| req.get("autostart_enabled")), false);
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let Some(cb) = cb_opt else {
        return json_response(
            StatusCode::OK,
            &json!({
                "ok": false,
                "autostart_supported": false,
                "autostart_enabled": false,
                "reason": "standalone"
            }),
        );
    };
    match tokio::task::spawn_blocking(move || cb.on_set_autostart(enabled)).await {
        Ok(Ok(val)) => json_response(StatusCode::OK, &val),
        Ok(Err(err)) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": err.to_string()}),
        ),
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": err.to_string()}),
        ),
    }
}

/// `POST /tab_visibility {tab_id, visible}` — Page Visibility heartbeat from each HoYoLAB tab.
async fn handle_tab_visibility(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let req = parse_lenient_json_map(&body);
    let closing = json_truthy(req.get("closing"), false);
    let no_tabs_remaining = json_truthy(req.get("no_tabs_remaining"), false);
    let tab_id = json_str_trimmed(req.get("tab_id"));
    if tab_id.is_empty() || tab_id.len() > 64 {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Missing or invalid tab_id"}),
        );
    }
    if !closing {
        mark_map_tab_poll(&inner);
    }
    let visible = json_truthy(req.get("visible"), false);
    let focused = req.get("focused").and_then(Value::as_bool);
    let interacted = req.get("interacted").and_then(Value::as_bool).unwrap_or(false);
    let provider_id = req
        .get("provider_id")
        .or_else(|| req.get("provider"))
        .and_then(Value::as_str);
    let now = Instant::now();
    let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    let is_owner = inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
        tab_id: &tab_id,
        provider: provider_id,
        visible,
        focused,
        interacted,
        closing,
        now,
    });
    let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    if is_owner && (interacted || focused == Some(true) || visible) {
        notify_provider_if_switched(&inner, provider_id).await;
    }
    let (any_visible, tabs_empty) = {
        let mut tabs = inner
            .tab_visibility
            .lock()
            .expect("tab_visibility lock poisoned");
        if closing {
            tabs.remove(&tab_id);
        } else {
            tabs.insert(tab_id, TabVisibility { visible, ts: now });
        }
        tabs.retain(|_, t| now.saturating_duration_since(t.ts).as_secs_f64() <= TAB_VISIBLE_TTL_SECS * 6.0);
        while tabs.len() > TAB_VISIBILITY_MAXLEN {
            let Some(oldest) = tabs
                .iter()
                .min_by_key(|(_, t)| t.ts)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            tabs.remove(&oldest);
        }
        (
            any_tab_visible_at(&tabs, now, TAB_VISIBLE_TTL_SECS),
            tabs.is_empty(),
        )
    };
    let cleared_last_client = if closing {
        let waiters = inner
            .poll_state
            .lock()
            .expect("poll_state lock poisoned")
            .active_waiters;
        if tabs_empty && (no_tabs_remaining || waiters == 0) {
            clear_client_poll(&inner);
            true
        } else {
            false
        }
    } else {
        false
    };
    if cleared_last_client && prev_owner.is_none() && next_owner.is_none() {
        let cb_opt = inner
            .callbacks
            .read()
            .expect("callbacks lock poisoned")
            .clone();
        if let Some(cb) = cb_opt {
            let prov = inner.current_provider();
            let _ = tokio::task::spawn_blocking(move || {
                cb.on_active_owner_change(None, &prov);
            })
            .await;
        }
    } else {
        notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
    }
    let active_provider = inner.current_provider();
    let owner_tab_id = if is_owner {
        inner.current_owner_snapshot(now).map(|(tid, _)| tid)
    } else {
        None
    };
    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "visible": visible,
            "any_visible": any_visible,
            "is_owner": is_owner,
            "owner_tab_id": owner_tab_id,
            "active_provider": active_provider,
        }),
    )
}

async fn handle_internal_firefox_token(State(inner): State<Arc<SyncInner>>) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "token": inner.firefox_auth_token,
        }),
    )
}

async fn handle_action_feedback(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_map = parse_lenient_json_map(&body);
    let req_val = Value::Object(req_map.clone());

    let event_type = json_str_trimmed(req_map.get("event_type"));
    let status = json_str_trimmed(req_map.get("status"));
    let seq = json_i64(req_map.get("seq")).unwrap_or(0);
    let action = json_str_trimmed(req_map.get("action"));
    let pin_id = json_str_trimmed(req_map.get("pin_id"));

    let now = Instant::now();
    let mut deduped = false;
    if seq > 0 {
        let mut seen = inner
            .feedback_seen
            .lock()
            .expect("feedback_seen lock poisoned");
        for entry in seen.iter() {
            if now.saturating_duration_since(entry.ts).as_secs_f64() > FEEDBACK_DEDUP_WINDOW_SECS
                || entry.seq != seq
            {
                continue;
            }
            if entry.status == "local_handled"
                || (entry.event_type == event_type && entry.status == status)
            {
                deduped = true;
                break;
            }
        }
        if !deduped {
            if seen.len() >= FEEDBACK_SEEN_MAXLEN {
                seen.pop_front();
            }
            seen.push_back(FeedbackSeenEntry {
                seq,
                event_type: event_type.clone(),
                status: status.clone(),
                ts: now,
            });
        }
    }

    let mut shown = false;
    if !deduped {
        let cb_opt = inner
            .callbacks
            .read()
            .expect("callbacks lock poisoned")
            .clone();
        if let Some(cb) = cb_opt {
            if let Ok(Ok(res)) =
                tokio::task::spawn_blocking(move || cb.on_action_feedback(&req_val)).await
            {
                shown = match res {
                    Value::Bool(b) => b,
                    Value::Object(m) => m.get("shown").and_then(Value::as_bool).unwrap_or(false),
                    _ => false,
                };
            }
        } else if event_type.eq_ignore_ascii_case("NAV_MARK") {
            let st_lower = status.to_ascii_lowercase();
            if matches!(st_lower.as_str(), "error" | "no_nearby" | "not_found") {
                let unmark = action.eq_ignore_ascii_case("unmark");
                if !unmark && !pin_id.is_empty() {
                    let restored = {
                        let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                        nav.controller.rollback_collected(&pin_id).is_some()
                    };
                    if restored {
                        push_standalone_lan_snapshot(&inner, true);
                    }
                }
                shown = true;
            }
        }
    }

    json_response(
        StatusCode::OK,
        &json!({"ok": true, "shown": shown, "deduped": deduped}),
    )
}

async fn handle_quick_switch(State(inner): State<Arc<SyncInner>>) -> Response {
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let target = if let Some(cb) = cb_opt {
        tokio::task::spawn_blocking(move || cb.on_quick_switch())
            .await
            .ok()
            .and_then(|r| r.ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "none".to_owned())
    } else {
        "none".to_owned()
    };

    if target == "browser" {
        broadcast_inner(&inner, json!({"type": "FOCUS_MAP_TAB"}), false, false);
    }

    json_response(StatusCode::OK, &json!({"ok": true, "target": target}))
}

async fn handle_shutdown(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if method != Method::POST || !addr.ip().is_loopback() {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    // Only accept `uninstall_extension` / `skip_exit_update` from non-browser native loopback
    // callers (no Origin header, e.g. Inno Setup Setup/Uninstaller via WinHTTP) to prevent web CSRF.
    let is_native_caller = !headers.contains_key(ORIGIN);
    let body_json = if is_native_caller {
        serde_json::from_slice::<Value>(&body).ok()
    } else {
        None
    };
    let request_ext_uninstall = body_json
        .as_ref()
        .and_then(|v| v.get("uninstall_extension").and_then(Value::as_bool))
        .unwrap_or(false);
    let request_skip_exit_update = request_ext_uninstall
        || body_json
            .as_ref()
            .and_then(|v| v.get("skip_exit_update").and_then(Value::as_bool))
            .unwrap_or(false);

    if request_skip_exit_update && inner.peer_inspector.is_some() {
        let port = inner.port.load(Ordering::Acquire);
        let allowed = inner
            .resolve_peer_verdict(addr, port)
            .is_some_and(|v| {
                v.same_user_sid
                    && !v.is_app_container
                    && !v.is_low_integrity
                    && (!v.server_is_elevated || v.same_pid || v.peer_is_elevated)
            });
        if !allowed {
            return json_response(
                StatusCode::FORBIDDEN,
                &json!({"ok": false, "error": "Forbidden"}),
            );
        }
    }

    if request_skip_exit_update {
        inner.skip_exit_update.store(true, Ordering::Release);
    }
    if request_ext_uninstall {
        broadcast_inner(
            &inner,
            json!({"type": "UNINSTALL_EXTENSION", "source": "uninstaller"}),
            false,
            false,
        );
    }

    if !request_ext_uninstall {
        inner.is_running.store(false, Ordering::Release);
        {
            let mut st = inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            st.shutdown_requested = true;
            st.shutdown_since.get_or_insert_with(Instant::now);
        }
        inner.poll_notify.notify_waiters();
    }

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let inner_clone = Arc::clone(&inner);
    tokio::spawn(async move {
        if request_ext_uninstall {
            tokio::time::sleep(Duration::from_millis(180)).await;
            inner_clone.is_running.store(false, Ordering::Release);
            {
                let mut st = inner_clone
                    .poll_state
                    .lock()
                    .expect("poll_state lock poisoned");
                st.shutdown_requested = true;
                st.shutdown_since.get_or_insert_with(Instant::now);
            }
            inner_clone.poll_notify.notify_waiters();
        }
        if let Some(cb) = cb_opt {
            let _ = tokio::task::spawn_blocking(move || cb.on_shutdown()).await;
        }
        drain_shutdown_polls(
            &inner_clone,
            SHUTDOWN_POST_QUIET_TAIL,
            SHUTDOWN_POST_NO_POLL_CAP,
            SHUTDOWN_POST_TOTAL_CAP,
            false,
        )
        .await;
        close_listener_and_serve(&inner_clone).await;
    });

    let payload = if request_ext_uninstall {
        json!({
            "ok": true,
            "shutting_down": true,
            "uninstall_extension_sent": true,
        })
    } else {
        json!({"ok": true, "shutting_down": true})
    };
    json_response(StatusCode::OK, &payload)
}

fn apply_standalone_hotkey(cfg: &mut AppConfig, action: &str, new_key: &str) -> (bool, String) {
    let norm = new_key.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return (false, String::new());
    }
    match action {
        "debug" => cfg.hotkey_debug = norm.clone(),
        "switch" => cfg.hotkey_switch = norm.clone(),
        "nav_mark" => cfg.hotkey_nav_mark = norm.clone(),
        "nav_undo" => cfg.hotkey_nav_undo = norm.clone(),
        "nav_guide" => cfg.hotkey_nav_guide = norm.clone(),
        "nav_guide_next" => cfg.hotkey_nav_guide_next = norm.clone(),
        "nav_next" => cfg.hotkey_nav_next = norm.clone(),
        "nav_layout" => cfg.hotkey_nav_layout = norm.clone(),
        "nav_toggle" => cfg.hotkey_nav_toggle = norm.clone(),
        "nav_unlock" => cfg.hotkey_nav_unlock = norm.clone(),
        "radar_toggle" => cfg.hotkey_radar_toggle = norm.clone(),
        "route_prev" => cfg.hotkey_route_prev = norm.clone(),
        "route_next" => cfg.hotkey_route_next = norm.clone(),
        "route_stop" => cfg.hotkey_route_stop = norm.clone(),
        "nav_detour" => cfg.hotkey_nav_detour = norm.clone(),
        "nav_floor" => cfg.hotkey_nav_floor = norm.clone(),
        "world_map_toggle" => cfg.hotkey_world_map_toggle = norm.clone(),
        _ => return (false, String::new()),
    }
    (true, format_hotkey_display_name(&norm))
}

async fn handle_set_hotkey(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let req_map = parse_lenient_json_map(&body);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let mut results = Map::new();
    if let Some(cb) = cb_opt {
        let req_val = Value::Object(req_map.clone());
        if let Ok(Ok(cb_res)) =
            tokio::task::spawn_blocking(move || cb.on_set_hotkeys(&req_val)).await
            && let Some(res_obj) = cb_res
                .get("results")
                .and_then(Value::as_object)
                .or_else(|| cb_res.as_object())
        {
            for (act, entry) in res_obj {
                if entry.is_object() {
                    results.insert(act.clone(), entry.clone());
                    if entry.get("ok").and_then(Value::as_bool) == Some(true) {
                        broadcast_inner(
                            &inner,
                            json!({
                                "type": "HOTKEY_UPDATED",
                                "action": act,
                                "hotkey": entry.get("hotkey").and_then(Value::as_str).unwrap_or(""),
                                "display_name": entry.get("display_name").and_then(Value::as_str).unwrap_or(""),
                            }),
                            false,
                            false,
                        );
                    }
                }
            }
        }
    } else {
        let has_batch = HOTKEY_ACTIONS
            .iter()
            .any(|act| req_map.contains_key(&format!("hotkey_{act}")));
        let mut updated_any = false;
        let mut cfg = inner.config.write().expect("config lock poisoned");

        if has_batch {
            for act in HOTKEY_ACTIONS {
                let kname = format!("hotkey_{act}");
                let val_str = json_str_trimmed(req_map.get(&kname)).to_ascii_lowercase();
                if val_str.is_empty() {
                    continue;
                }
                let (ok, dname) = apply_standalone_hotkey(&mut cfg, act, &val_str);
                results.insert(
                    act.to_owned(),
                    json!({"ok": ok, "hotkey": val_str, "display_name": dname}),
                );
                if ok {
                    updated_any = true;
                    broadcast_inner(
                        &inner,
                        json!({
                            "type": "HOTKEY_UPDATED",
                            "action": act,
                            "hotkey": val_str,
                            "display_name": dname,
                        }),
                        false,
                        false,
                    );
                }
            }
        } else if req_map.contains_key("action") && req_map.contains_key("hotkey") {
            let act = json_str_trimmed(req_map.get("action")).to_ascii_lowercase();
            let new_k = json_str_trimmed(req_map.get("hotkey")).to_ascii_lowercase();
            let (ok, dname) = apply_standalone_hotkey(&mut cfg, &act, &new_k);
            results.insert(
                act.clone(),
                json!({"ok": ok, "hotkey": new_k, "display_name": dname}),
            );
            if ok {
                updated_any = true;
                broadcast_inner(
                    &inner,
                    json!({
                        "type": "HOTKEY_UPDATED",
                        "action": act,
                        "hotkey": new_k,
                        "display_name": dname,
                    }),
                    false,
                    false,
                );
            }
        }

        if updated_any {
            save_standalone_config(&inner, &cfg);
        }
    }

    json_response(StatusCode::OK, &json!({"ok": true, "results": results}))
}

async fn handle_check_hotkey_conflicts(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_map = parse_lenient_json_map(&body);
    let req_val = Value::Object(req_map.clone());

    let adv_opt = inner
        .conflict_advisor
        .read()
        .expect("advisor lock poisoned")
        .clone();
    let payload = if let Some(adv) = adv_opt {
        match tokio::task::spawn_blocking(move || adv.check_conflicts(&req_val)).await {
            Ok(Ok(Value::Object(m))) => Value::Object(m),
            Ok(Ok(_)) => json!({"ok": false, "error": "Invalid conflict result"}),
            Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        let single_hk = json_str_trimmed(req_map.get("hotkey"));
        if !single_hk.is_empty() {
            json!({
                "ok": true,
                "single": {
                    "hotkey": single_hk,
                    "severity": "none",
                    "conflicts": [],
                },
                "active_backups": [],
            })
        } else {
            let mut actions = Map::new();
            for act in HOTKEY_ACTIONS {
                actions.insert(
                    act.to_owned(),
                    json!({"severity": "none", "conflicts": []}),
                );
            }
            json!({
                "ok": true,
                "actions": actions,
                "active_backups": [],
            })
        }
    };

    json_response(StatusCode::OK, &payload)
}

async fn handle_remap_external_hotkey(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_val = Value::Object(parse_lenient_json_map(&body));

    let adv_opt = inner
        .conflict_advisor
        .read()
        .expect("advisor lock poisoned")
        .clone();
    let payload = if let Some(adv) = adv_opt {
        match tokio::task::spawn_blocking(move || adv.remap_external(&req_val)).await {
            Ok(Ok(Value::Object(m))) => Value::Object(m),
            Ok(Ok(_)) => json!({"ok": false, "error": "Invalid remap result"}),
            Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        json!({"ok": false, "error": "External hotkey remap not configured"})
    };

    let ok = payload.get("ok").and_then(Value::as_bool) == Some(true);
    if ok && let Some(cu) = payload.get("claim_updated").and_then(Value::as_object) {
        broadcast_inner(
            &inner,
            json!({
                "type": "HOTKEY_UPDATED",
                "action": cu.get("action").and_then(Value::as_str).unwrap_or(""),
                "hotkey": cu.get("hotkey").and_then(Value::as_str).unwrap_or(""),
                "display_name": cu.get("display_name").and_then(Value::as_str).unwrap_or(""),
            }),
            false,
            false,
        );
    }

    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    json_response(status, &payload)
}

async fn handle_restore_external_hotkey(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_val = Value::Object(parse_lenient_json_map(&body));

    let adv_opt = inner
        .conflict_advisor
        .read()
        .expect("advisor lock poisoned")
        .clone();
    let payload = if let Some(adv) = adv_opt {
        match tokio::task::spawn_blocking(move || adv.restore_external(&req_val)).await {
            Ok(Ok(Value::Object(m))) => Value::Object(m),
            Ok(Ok(_)) => json!({"ok": false, "error": "Invalid restore result"}),
            Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        json!({"ok": false, "error": "External hotkey restore not configured"})
    };

    let status = if payload.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    json_response(status, &payload)
}

async fn handle_set_gamepad(State(inner): State<Arc<SyncInner>>, body: Bytes) -> Response {
    mark_client_poll(&inner);
    let req_map = parse_lenient_json_map(&body);
    let req_val = Value::Object(req_map.clone());

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    if let Some(cb) = cb_opt {
        let res = tokio::task::spawn_blocking(move || cb.on_set_gamepad(&req_val)).await;
        return match res {
            Ok(Ok(val)) => {
                let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
                json_response(
                    if ok {
                        StatusCode::OK
                    } else {
                        StatusCode::BAD_REQUEST
                    },
                    &val,
                )
            }
            Ok(Err(e)) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            ),
            Err(e) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": e.to_string()}),
            ),
        };
    }

    let gp_json = {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.gamepad.user_configured = true;
        if let Some(b) = req_map.get("enabled").and_then(Value::as_bool) {
            cfg.gamepad.enabled = b;
        }
        if let Some(b) = req_map
            .get("hud_safe_area")
            .or_else(|| req_map.get("gamepad_hud_layout"))
            .and_then(Value::as_bool)
        {
            cfg.gamepad.hud_safe_area = b;
        }
        if let Some(gs) = req_map.get("glyph_style").and_then(Value::as_str) {
            cfg.gamepad.glyph_style = gs.to_owned();
        }
        if let Some(tt) = json_f64(req_map.get("trigger_threshold"))
            && tt.is_finite()
        {
            cfg.gamepad.trigger_threshold = tt as f32;
        }
        if let Some(sd) = json_f64(req_map.get("stick_deadzone"))
            && sd.is_finite()
        {
            cfg.gamepad.stick_deadzone = sd as f32;
        }
        if req_map.get("clear").and_then(Value::as_bool) == Some(true) {
            cfg.gamepad.bindings.clear();
        }
        if req_map
            .get("preset")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("safe"))
        {
            cfg.gamepad.bindings = gh_core::gamepad::safe_default_gamepad_bindings();
        }
        if let Some(obj) = req_map.get("bindings").and_then(Value::as_object) {
            for (k, v) in obj {
                if let Some(combo) = v.as_str() {
                    cfg.gamepad.set_action_binding(k, combo);
                }
            }
        }
        if let (Some(act), Some(combo)) = (
            req_map.get("action").and_then(Value::as_str),
            req_map
                .get("combo")
                .or_else(|| req_map.get("binding"))
                .and_then(Value::as_str),
        ) {
            cfg.gamepad.set_action_binding(act, combo);
        }
        cfg.gamepad.normalize();
        save_standalone_config(&inner, &cfg);
        json!({
            "enabled": cfg.gamepad.enabled,
            "hud_safe_area": cfg.gamepad.hud_safe_area,
            "glyph_style": cfg.gamepad.glyph_style,
            "detected_glyph_style": cfg.gamepad.glyph_style,
            "trigger_threshold": cfg.gamepad.trigger_threshold,
            "stick_deadzone": cfg.gamepad.stick_deadzone,
            "bindings": cfg.gamepad.resolved_bindings_map(),
            "connected_controllers": [],
        })
    };

    broadcast_inner(
        &inner,
        json!({"type": "GAMEPAD_UPDATED", "gamepad": gp_json}),
        false,
        false,
    );
    json_response(StatusCode::OK, &json!({"ok": true, "gamepad": gp_json}))
}

async fn handle_gamepad_record_mode(
    inner: Arc<SyncInner>,
    mode: &'static str,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_val = Value::Object(parse_lenient_json_map(&body));
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    if let Some(cb) = cb_opt {
        let res = tokio::task::spawn_blocking(move || cb.on_gamepad_record(mode, &req_val)).await;
        return match res {
            Ok(Ok(val)) => {
                let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
                json_response(
                    if ok {
                        StatusCode::OK
                    } else {
                        StatusCode::BAD_REQUEST
                    },
                    &val,
                )
            }
            Ok(Err(e)) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            ),
            Err(e) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": e.to_string()}),
            ),
        };
    }

    json_response(
        StatusCode::OK,
        &json!({
            "ok": mode != "start",
            "record": {"state": "idle"},
        }),
    )
}

async fn handle_gamepad_record_start(State(inner): State<Arc<SyncInner>>, body: Bytes) -> Response {
    handle_gamepad_record_mode(inner, "start", body).await
}

async fn handle_gamepad_record_status(State(inner): State<Arc<SyncInner>>, body: Bytes) -> Response {
    handle_gamepad_record_mode(inner, "status", body).await
}

async fn handle_gamepad_record_cancel(State(inner): State<Arc<SyncInner>>, body: Bytes) -> Response {
    handle_gamepad_record_mode(inner, "cancel", body).await
}

async fn handle_check_gamepad_conflicts(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_val = Value::Object(parse_lenient_json_map(&body));
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    if let Some(cb) = cb_opt {
        let res =
            tokio::task::spawn_blocking(move || cb.on_check_gamepad_conflicts(&req_val)).await;
        return match res {
            Ok(Ok(val)) => json_response(StatusCode::OK, &val),
            Ok(Err(e)) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            ),
            Err(e) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": e.to_string()}),
            ),
        };
    }

    json_response(StatusCode::OK, &json!({"ok": true, "actions": {}}))
}

async fn handle_report_state(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_map = parse_lenient_json_map(&body);
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let tab_id = if req_map.get("tab_id").is_some_and(|v| !v.is_string()) {
        Some("")
    } else {
        req_map.get("tab_id").and_then(Value::as_str)
    };
    let visible = req_map.get("tab_visible").and_then(Value::as_bool);
    let focused = req_map.get("tab_focused").and_then(Value::as_bool);
    let provider_id = req_map
        .get("provider_id")
        .or_else(|| req_map.get("provider"))
        .and_then(Value::as_str);
    let now = Instant::now();
    let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    if !inner.claim_or_check_pin_owner_with_tier(
        tab_id,
        provider_id,
        visible,
        focused,
        false,
        now,
        caller_is_map_tab,
    ) {
        return json_response(
            StatusCode::OK,
            &json!({
                "ignored_secondary_client": true,
                "is_owner": false,
                "active_provider": inner.current_provider(),
            }),
        );
    }
    let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    notify_provider_if_switched(&inner, provider_id).await;
    notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
    if !req_map.is_empty() {
        const MAX_BROWSER_STATE_KEYS: usize = 128;
        const MAX_BROWSER_STATE_VAL_BYTES: usize = 16 * 1024;
        const MAX_BROWSER_STATE_TOTAL_BYTES: usize = 64 * 1024;
        let mut st = inner
            .browser_state
            .lock()
            .expect("browser_state lock poisoned");
        let mut cur_bytes = serde_json::to_vec(&*st).map_or(usize::MAX, |b| b.len());
        for (k, v) in req_map {
            if k.len() > 128 || (!st.contains_key(&k) && st.len() >= MAX_BROWSER_STATE_KEYS) {
                continue;
            }
            let Ok(v_bytes) = serde_json::to_vec(&v) else {
                continue;
            };
            if v_bytes.len() > MAX_BROWSER_STATE_VAL_BYTES {
                continue;
            }
            let entry_overhead = k.len().saturating_add(v_bytes.len()).saturating_add(6);
            let prev_entry_len = st.get(&k).map_or(0, |old_v| {
                let old_v_len = serde_json::to_vec(old_v).map_or(0, |b| b.len());
                k.len().saturating_add(old_v_len).saturating_add(6)
            });
            if !st.contains_key(&k)
                && cur_bytes.saturating_add(entry_overhead) > MAX_BROWSER_STATE_TOTAL_BYTES
            {
                continue;
            }
            cur_bytes = cur_bytes
                .saturating_sub(prev_entry_len)
                .saturating_add(entry_overhead);
            st.insert(k, v);
        }
    }
    json_response(StatusCode::OK, &json!({}))
}

async fn handle_browser_state(State(inner): State<Arc<SyncInner>>) -> Response {
    let st = inner
        .browser_state
        .lock()
        .expect("browser_state lock poisoned")
        .clone();
    json_response(StatusCode::OK, &Value::Object(st))
}

async fn handle_trigger_diagnostic(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST || !addr.ip().is_loopback() {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    let req = parse_lenient_json_map(&body);
    let req_val = Value::Object(req);

    let svc_opt = inner
        .diagnostic_service
        .read()
        .expect("diagnostic lock poisoned")
        .clone();
    let mut bundle_res = if let Some(svc) = svc_opt {
        match tokio::task::spawn_blocking(move || svc.trigger_diagnostic_ex(&req_val)).await {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => json!({"success": false, "error": e.to_string()}),
            Err(e) => json!({"success": false, "error": e.to_string()}),
        }
    } else {
        json!({"success": false, "error": "DiagnosticService not configured"})
    };
    if let Value::Object(ref mut m) = bundle_res {
        m.remove("bundle_dir");
        m.remove("zip_path");
    }

    json_response(StatusCode::OK, &json!({"ok": true, "bundle": bundle_res}))
}

const MAX_DIAG_BROWSER_PNG_BYTES: usize = 16 * 1024 * 1024;
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

pub fn decode_png_base64(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    let b64_part = if let Some((prefix, rest)) = trimmed.split_once(',') {
        if prefix.to_ascii_lowercase().starts_with("data:image/png;base64") {
            rest.trim()
        } else {
            return None;
        }
    } else {
        trimmed
    };
    if b64_part.is_empty() {
        return None;
    }

    let mut clean: Vec<u8> = Vec::with_capacity(b64_part.len());
    for &b in b64_part.as_bytes() {
        if !b.is_ascii_whitespace() {
            clean.push(b);
        }
    }
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }

    let max_decoded = (clean.len() / 4) * 3;
    if max_decoded > MAX_DIAG_BROWSER_PNG_BYTES + 4 {
        return None;
    }

    let mut out = Vec::with_capacity(max_decoded);
    let mut i = 0usize;
    while i < clean.len() {
        let mut vals = [0u32; 4];
        let mut pads = 0usize;
        for j in 0..4 {
            let ch = clean[i + j];
            if ch == b'=' {
                if i + j < clean.len() - 2 {
                    return None;
                }
                pads += 1;
                vals[j] = 0;
            } else {
                if pads > 0 {
                    return None;
                }
                vals[j] = match ch {
                    b'A'..=b'Z' => (ch - b'A') as u32,
                    b'a'..=b'z' => (ch - b'a' + 26) as u32,
                    b'0'..=b'9' => (ch - b'0' + 52) as u32,
                    b'+' | b'-' => 62,
                    b'/' | b'_' => 63,
                    _ => return None,
                };
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(((triple >> 16) & 0xFF) as u8);
        if pads < 2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if pads == 0 {
            out.push((triple & 0xFF) as u8);
        }
        i += 4;
    }

    if out.len() > MAX_DIAG_BROWSER_PNG_BYTES || !out.starts_with(&PNG_MAGIC) {
        return None;
    }
    Some(out)
}

async fn handle_attach_diagnostic_browser(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST || !addr.ip().is_loopback() {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    let req = parse_lenient_json_map(&body);
    let folder_name = json_str_trimmed(req.get("folder_name"));
    if !is_valid_diag_folder_name(&folder_name) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Invalid diagnostic folder name"}),
        );
    }

    let raw_b64 = req
        .get("png_base64")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(png_bytes) = decode_png_base64(raw_b64) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Invalid PNG base64 payload"}),
        );
    };

    let svc_opt = inner
        .diagnostic_service
        .read()
        .expect("diagnostic lock poisoned")
        .clone();
    let Some(svc) = svc_opt else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "DiagnosticService not configured"}),
        );
    };

    let res = tokio::task::spawn_blocking(move || {
        svc.attach_diagnostic_browser(&folder_name, &png_bytes)
    })
    .await;

    match res {
        Ok(Ok(val)) => json_response(StatusCode::OK, &val),
        Ok(Err(CoreError::NotFound(msg))) => {
            json_response(StatusCode::NOT_FOUND, &json!({"ok": false, "not_found": true, "error": msg}))
        }
        Ok(Err(CoreError::InvalidArgument(msg))) => {
            json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": msg}))
        }
        Ok(Err(e)) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

async fn handle_minimap_preview(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    if method != Method::GET || !addr.ip().is_loopback() || is_map_tab_caller(&headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    let svc_opt = inner
        .diagnostic_service
        .read()
        .expect("diagnostic lock poisoned")
        .clone();
    let Some(svc) = svc_opt else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "DiagnosticService not configured"}),
        );
    };

    match tokio::task::spawn_blocking(move || svc.minimap_preview()).await {
        Ok(Ok(val)) => json_response(StatusCode::OK, &val),
        Ok(Err(e)) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

async fn handle_open_diagnostics(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST || !addr.ip().is_loopback() {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    let req = parse_lenient_json_map(&body);
    let folder_name = json_str_trimmed(req.get("folder_name"));
    let ensure_zip = req
        .get("ensure_zip")
        .or_else(|| req.get("create_zip"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let caller_is_map_tab = is_map_tab_caller(&headers);
    if caller_is_map_tab {
        if folder_name.is_empty() {
            return json_response(
                StatusCode::FORBIDDEN,
                &json!({"ok": false, "error": "Diagnostic folder_name is required"}),
            );
        }
        if !is_valid_diag_folder_name(&folder_name) {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "Invalid diagnostic folder name"}),
            );
        }
        let diag_token = json_str_trimmed(req.get("diag_token"));
        if let Err((status, msg)) = inner.verify_diag_token(&folder_name, &diag_token, true) {
            return json_response(status, &json!({"ok": false, "error": msg}));
        }
    }
    let folder_opt = if folder_name.is_empty() {
        None
    } else {
        if !is_valid_diag_folder_name(&folder_name) {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "Invalid diagnostic folder name"}),
            );
        }
        Some(folder_name)
    };

    let svc_opt = inner
        .diagnostic_service
        .read()
        .expect("diagnostic lock poisoned")
        .clone();
    let Some(svc) = svc_opt else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "DiagnosticService not configured"}),
        );
    };

    let res = tokio::task::spawn_blocking(move || {
        svc.open_diagnostics_folder_ex(folder_opt.as_deref(), ensure_zip)
    })
    .await;

    match res {
        Ok(Ok(val)) => json_response(StatusCode::OK, &val),
        Ok(Err(CoreError::NotFound(msg))) => {
            json_response(StatusCode::NOT_FOUND, &json!({"ok": false, "not_found": true, "error": msg}))
        }
        Ok(Err(CoreError::InvalidArgument(msg))) => {
            json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": msg}))
        }
        Ok(Err(e)) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

fn is_valid_diag_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with("diag_")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_symlink_path(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| gh_core::atomic_io::is_reparse_or_symlink(&m))
        .unwrap_or(false)
}

fn save_diagnostic_note_standalone(
    diag_dir: Option<&Path>,
    folder_name: &str,
    note: &str,
) -> Value {
    let Some(root) = diag_dir else {
        return json!({
            "ok": false,
            "not_found": true,
            "error": format!("Diagnostic folder not found: {folder_name}"),
        });
    };

    let bundle_dir = root.join(folder_name);
    if is_symlink_path(&bundle_dir) {
        return json!({
            "ok": false,
            "error": "Invalid diagnostic folder symlink",
        });
    }
    if !bundle_dir.is_dir() {
        return json!({
            "ok": false,
            "not_found": true,
            "error": format!("Diagnostic folder not found: {folder_name}"),
        });
    }
    if gh_core::atomic_io::ensure_no_reparse_in_path(root).is_err()
        || gh_core::atomic_io::ensure_no_reparse_in_path(&bundle_dir).is_err()
    {
        return json!({
            "ok": false,
            "error": "Refusing reparse/junction diagnostic folder",
        });
    }
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return json!({"ok": false, "error": "Invalid diagnostic root"});
    };
    let Ok(canon_bundle) = std::fs::canonicalize(&bundle_dir) else {
        return json!({"ok": false, "error": "Invalid diagnostic folder"});
    };
    if !canon_bundle.starts_with(&canon_root) {
        return json!({"ok": false, "error": "Diagnostic folder escapes root"});
    }

    let note_clean: String = note
        .trim()
        .chars()
        .filter(|&c| c == '\t' || c == '\n' || !c.is_control())
        .take(4096)
        .collect();
    let note_path = bundle_dir.join("05_user_note.txt");
    if is_symlink_path(&note_path) {
        return json!({"ok": false, "error": "Refusing symlink for diagnostic user note"});
    }
    let content = if note_clean.is_empty() {
        String::new()
    } else {
        format!("{note_clean}\n")
    };
    if let Err(e) = write_str_atomic(&note_path, &content) {
        return json!({"ok": false, "error": sanitize_http_error_message(&format!("Failed to write user note: {e}"))});
    }

    let report_path = bundle_dir.join("03_report.json");
    if !is_symlink_path(&report_path)
        && report_path.is_file()
        && let Ok(raw) = gh_core::atomic_io::read_to_string_no_follow_bounded(
            &report_path,
            4 * 1024 * 1024,
        )
        && let Ok(Value::Object(mut report_obj)) = serde_json::from_str::<Value>(&raw)
    {
        report_obj.insert("user_note".to_owned(), Value::String(note_clean.clone()));
        let _ = write_json_atomic(&report_path, &Value::Object(report_obj));
    }

    json!({
        "ok": true,
        "folder_name": folder_name,
        "user_note": note_clean,
    })
}

async fn handle_save_diagnostic_note(
    State(inner): State<Arc<SyncInner>>,
    ConnectInfo(PeerAddr(addr)): ConnectInfo<PeerAddr>,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST || !addr.ip().is_loopback() {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Forbidden"}),
        );
    }

    let req = parse_lenient_json_map(&body);
    let folder_name = json_str_trimmed(req.get("folder_name"));
    let note = req
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let create_zip = req
        .get("create_zip")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if !is_valid_diag_folder_name(&folder_name) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Invalid diagnostic folder name"}),
        );
    }
    if is_map_tab_caller(&headers) {
        let diag_token = json_str_trimmed(req.get("diag_token"));
        if let Err((status, msg)) = inner.verify_diag_token(&folder_name, &diag_token, false) {
            return json_response(status, &json!({"ok": false, "error": msg}));
        }
    }

    let svc_opt = inner
        .diagnostic_service
        .read()
        .expect("diagnostic lock poisoned")
        .clone();
    let mut note_res = if let Some(svc) = svc_opt {
        let fname = folder_name.clone();
        let n = note.clone();
        match tokio::task::spawn_blocking(move || svc.save_diagnostic_note_ex(&fname, &n, create_zip)).await {
            Ok(Ok(v)) => v,
            Ok(Err(CoreError::NotFound(msg))) => {
                json!({"ok": false, "not_found": true, "error": msg})
            }
            Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        let diag_dir = inner.diagnostics_dir.clone();
        let fname = folder_name.clone();
        tokio::task::spawn_blocking(move || {
            save_diagnostic_note_standalone(diag_dir.as_deref(), &fname, &note)
        })
        .await
        .unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}))
    };
    if let Value::Object(ref mut m) = note_res {
        m.remove("note_path");
    }

    let status = if note_res.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else if note_res.get("not_found").and_then(Value::as_bool) == Some(true) {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };

    json_response(status, &note_res)
}

async fn handle_trigger_sync(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    let mut payload = parse_lenient_json_map(&body);
    payload.remove("type");
    payload.remove("owner_tab_id");
    payload.remove("target_provider");
    payload.insert("type".to_owned(), Value::String("SYNC_POSITION_ONLY".to_owned()));
    let val = Value::Object(payload);
    broadcast_inner(&inner, val.clone(), false, false);
    json_response(StatusCode::OK, &json!({"ok": true, "broadcasted": val}))
}

async fn handle_set_language(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let raw_lang = {
        let s = json_str_trimmed(req.get("language")).to_ascii_lowercase();
        if s.is_empty() { "auto".to_owned() } else { s }
    };

    if !VALID_LANGUAGES.contains(&raw_lang.as_str()) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": format!("Invalid language {raw_lang:?}; expected 'vi', 'en', 'ja', 'ru', 'zh-hans', or 'auto'")}),
        );
    }

    let mut language = raw_lang.clone();
    let mut resolved = resolve_language(Some(&language), None).to_owned();

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let lang_in = raw_lang.clone();
        if let Ok(Ok(cb_res)) =
            tokio::task::spawn_blocking(move || cb.on_set_language(&lang_in)).await
        {
            match cb_res {
                Value::Object(m) => {
                    if let Some(l) = m.get("language").and_then(Value::as_str)
                        && !l.trim().is_empty()
                    {
                        language = l.trim().to_ascii_lowercase();
                    }
                    if let Some(r) = m.get("resolved").and_then(Value::as_str)
                        && !r.trim().is_empty()
                    {
                        resolved = r.trim().to_ascii_lowercase();
                    } else {
                        resolved = resolve_language(Some(&language), None).to_owned();
                    }
                }
                Value::String(s) if !s.trim().is_empty() => {
                    language = s.trim().to_ascii_lowercase();
                    resolved = resolve_language(Some(&language), None).to_owned();
                }
                _ => {}
            }
        }
    } else {
        resolved = set_language(Some(&language), None);
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.language = language.clone();
        save_standalone_config(&inner, &cfg);
    }

    broadcast_inner(
        &inner,
        json!({
            "type": "LANGUAGE_UPDATED",
            "language": language,
            "resolved": resolved,
        }),
        false,
        false,
    );

    json_response(
        StatusCode::OK,
        &json!({"ok": true, "language": language, "resolved": resolved}),
    )
}

async fn handle_set_minimap_tracking(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let raw_val = req
        .get("enabled")
        .or_else(|| req.get("minimap_tracking"));
    let mut enabled = json_truthy(raw_val, true);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        if let Ok(Ok(res)) =
            tokio::task::spawn_blocking(move || cb.on_set_minimap_tracking(enabled)).await
        {
            enabled = res;
        }
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.minimap_tracking = enabled;
        save_standalone_config(&inner, &cfg);
    }

    broadcast_inner(
        &inner,
        json!({
            "type": "MINIMAP_TRACKING_UPDATED",
            "enabled": enabled,
            "minimap_tracking": enabled,
        }),
        false,
        false,
    );
    json_response(
        StatusCode::OK,
        &json!({"ok": true, "enabled": enabled, "minimap_tracking": enabled}),
    )
}

fn clamp_custom_pos_098(val: Option<&Value>) -> Option<[f64; 2]> {
    let arr = val?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let fx = json_f64(Some(&arr[0]))?;
    let fy = json_f64(Some(&arr[1]))?;
    if !fx.is_finite() || !fy.is_finite() {
        return None;
    }
    let cx = ((fx.clamp(0.0, 0.98) * 10_000.0).round() / 10_000.0).clamp(0.0, 0.98);
    let cy = ((fy.clamp(0.0, 0.98) * 10_000.0).round() / 10_000.0).clamp(0.0, 0.98);
    Some([
        if cx == 0.0 { 0.0 } else { cx },
        if cy == 0.0 { 0.0 } else { cy },
    ])
}

async fn handle_set_nav_hud(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let req_val = Value::Object(req.clone());

    let mut final_enabled: bool;
    let mut final_position: String;
    let mut extra = Map::new();

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let en_in = req
            .get("enabled")
            .or_else(|| req.get("nav_hud_enabled"))
            .map(|v| json_truthy(Some(v), true));
        let pos_in = req
            .get("position")
            .or_else(|| req.get("nav_hud_position"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        final_enabled = en_in.unwrap_or(true);
        final_position = pos_in.unwrap_or_else(|| "under_minimap".to_owned());

        if let Ok(Ok(Value::Object(cb_map))) =
            tokio::task::spawn_blocking(move || cb.on_set_nav_hud(&req_val)).await
        {
            if let Some(v) = cb_map.get("enabled").or_else(|| cb_map.get("nav_hud_enabled")) {
                final_enabled = json_truthy(Some(v), final_enabled);
            }
            if let Some(p) = cb_map
                .get("position")
                .or_else(|| cb_map.get("nav_hud_position"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                final_position = p;
            }
            for k in [
                "custom_pos",
                "edit_mode",
                "capture_visible",
                "nav_hud_capture_visible",
                "combat_auto_fade",
                "guide_video_enabled",
                "nav_hud_guide_video_enabled",
                "video_follow_enabled",
                "video_overlay_enabled",
                "video_overlay_opacity",
                "video_overlay_rect",
                "guide_zoom_mode",
                "nav_hud_guide_zoom_mode",
                "mmap_overlay_mode",
            ] {
                if let Some(v) = cb_map.get(k) {
                    if k == "custom_pos" {
                        let clamped = clamp_custom_pos_098(Some(v));
                        extra.insert(
                            k.to_owned(),
                            clamped.map_or(Value::Null, |p| json!(p)),
                        );
                    } else {
                        extra.insert(k.to_owned(), v.clone());
                    }
                }
            }
        }
        if req.contains_key("custom_pos") && !extra.contains_key("custom_pos") {
            let clamped = clamp_custom_pos_098(req.get("custom_pos"));
            extra.insert(
                "custom_pos".to_owned(),
                clamped.map_or(Value::Null, |p| json!(p)),
            );
        }
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");

        if let Some(v) = req.get("enabled").or_else(|| req.get("nav_hud_enabled"))
            && !v.is_null()
        {
            cfg.nav_hud_enabled = json_truthy(Some(v), true);
        }
        if req.contains_key("custom_pos") {
            cfg.nav_hud_custom_pos = clamp_custom_pos_098(req.get("custom_pos"));
        }
        if let Some(pos_raw) = req
            .get("position")
            .or_else(|| req.get("nav_hud_position"))
            .and_then(Value::as_str)
        {
            let norm = pos_raw.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                if norm == "custom" && cfg.nav_hud_custom_pos.is_none() {
                    let fallback_pos = if cfg.nav_hud_position != "custom" {
                        cfg.nav_hud_position.clone()
                    } else {
                        "under_minimap".to_owned()
                    };
                    cfg.nav_hud_position = fallback_pos;
                    nav.edit_mode = true;
                } else {
                    cfg.nav_hud_position = norm;
                }
            }
        }
        if let Some(edit_req) = req.get("edit_mode").filter(|v| !v.is_null()) {
            if edit_req
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("toggle"))
            {
                nav.edit_mode = !nav.edit_mode;
            } else {
                nav.edit_mode = json_truthy(Some(edit_req), false);
            }
        }
        if let Some(cap_req) = req
            .get("capture_visible")
            .or_else(|| req.get("nav_hud_capture_visible"))
            .filter(|v| !v.is_null())
        {
            cfg.nav_hud_capture_visible = json_truthy(Some(cap_req), false);
        }
        if let Some(cf_req) = req.get("combat_auto_fade").filter(|v| !v.is_null()) {
            cfg.combat_auto_fade = json_truthy(Some(cf_req), true);
        }
        if let Some(gv_req) = req
            .get("guide_video_enabled")
            .or_else(|| req.get("nav_hud_guide_video_enabled"))
            .filter(|v| !v.is_null())
        {
            cfg.nav_hud_guide_video_enabled = json_truthy(Some(gv_req), false);
        }
        if let Some(vf_req) = req.get("video_follow_enabled").filter(|v| !v.is_null()) {
            cfg.video_follow_enabled = json_truthy(Some(vf_req), false);
        }
        if let Some(vo_req) = req.get("video_overlay_enabled").filter(|v| !v.is_null()) {
            cfg.video_overlay_enabled = json_truthy(Some(vo_req), false);
        }
        if let Some(op_req) = req.get("video_overlay_opacity").and_then(Value::as_f64)
            && op_req.is_finite()
        {
            cfg.video_overlay_opacity = op_req.clamp(
                gh_core::config::VIDEO_OVERLAY_OPACITY_MIN,
                gh_core::config::VIDEO_OVERLAY_OPACITY_MAX,
            );
        }
        if json_truthy(req.get("video_overlay_reset"), false) {
            cfg.video_overlay_rect = None;
        }
        if let Some(zoom_req) = req
            .get("guide_zoom_mode")
            .or_else(|| req.get("nav_hud_guide_zoom_mode"))
            .and_then(Value::as_str)
        {
            let norm = zoom_req.trim().to_ascii_lowercase();
            if matches!(norm.as_str(), "cycle" | "compact" | "large") {
                cfg.nav_hud_guide_zoom_mode = norm;
            }
        }
        if let Some(ov_req) = req.get("mmap_overlay_mode").and_then(Value::as_str) {
            let norm = ov_req.trim().to_ascii_lowercase();
            if VALID_MMAP_OVERLAY_MODES.contains(&norm.as_str()) {
                cfg.mmap_overlay_mode = norm;
            }
        }

        save_standalone_config(&inner, &cfg);

        final_enabled = cfg.nav_hud_enabled;
        final_position = cfg.nav_hud_position.clone();
        extra.insert(
            "custom_pos".to_owned(),
            cfg.nav_hud_custom_pos.map_or(Value::Null, |p| json!(p)),
        );
        extra.insert("edit_mode".to_owned(), Value::Bool(nav.edit_mode));
        extra.insert(
            "capture_visible".to_owned(),
            Value::Bool(cfg.nav_hud_capture_visible),
        );
        extra.insert(
            "nav_hud_capture_visible".to_owned(),
            Value::Bool(cfg.nav_hud_capture_visible),
        );
        extra.insert(
            "combat_auto_fade".to_owned(),
            Value::Bool(cfg.combat_auto_fade),
        );
        extra.insert(
            "guide_video_enabled".to_owned(),
            Value::Bool(cfg.nav_hud_guide_video_enabled),
        );
        extra.insert(
            "nav_hud_guide_video_enabled".to_owned(),
            Value::Bool(cfg.nav_hud_guide_video_enabled),
        );
        extra.insert(
            "video_follow_enabled".to_owned(),
            Value::Bool(cfg.video_follow_enabled),
        );
        extra.insert(
            "video_overlay_enabled".to_owned(),
            Value::Bool(cfg.video_overlay_enabled),
        );
        extra.insert(
            "video_overlay_opacity".to_owned(),
            json!(cfg.video_overlay_opacity),
        );
        extra.insert(
            "video_overlay_rect".to_owned(),
            cfg.video_overlay_rect.map_or(Value::Null, |r| json!(r)),
        );
        extra.insert(
            "guide_zoom_mode".to_owned(),
            Value::String(cfg.nav_hud_guide_zoom_mode.clone()),
        );
        extra.insert(
            "nav_hud_guide_zoom_mode".to_owned(),
            Value::String(cfg.nav_hud_guide_zoom_mode.clone()),
        );
        extra.insert(
            "mmap_overlay_mode".to_owned(),
            Value::String(cfg.mmap_overlay_mode.clone()),
        );
    }

    let mut bcast = Map::new();
    bcast.insert("type".to_owned(), Value::String("NAV_HUD_UPDATED".to_owned()));
    bcast.insert("enabled".to_owned(), Value::Bool(final_enabled));
    bcast.insert("position".to_owned(), Value::String(final_position.clone()));
    bcast.insert("nav_hud_enabled".to_owned(), Value::Bool(final_enabled));
    bcast.insert(
        "nav_hud_position".to_owned(),
        Value::String(final_position.clone()),
    );
    for (k, v) in &extra {
        bcast.insert(k.clone(), v.clone());
    }
    broadcast_inner(&inner, Value::Object(bcast), false, false);

    let mut resp_map = Map::new();
    resp_map.insert("ok".to_owned(), Value::Bool(true));
    resp_map.insert("enabled".to_owned(), Value::Bool(final_enabled));
    resp_map.insert("position".to_owned(), Value::String(final_position));
    for (k, v) in extra {
        resp_map.insert(k, v);
    }
    json_response(StatusCode::OK, &Value::Object(resp_map))
}

async fn handle_set_radar(State(inner): State<Arc<SyncInner>>, body: Bytes) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let req_val = Value::Object(req.clone());

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let (enabled, radar_rect, radar_zoom, radar_opacity) = if let Some(cb) = cb_opt {
        let mut en = req
            .get("enabled")
            .or_else(|| req.get("radar_enabled"))
            .map(|v| json_truthy(Some(v), false))
            .unwrap_or(false);
        let mut rect = None;
        let mut zoom = gh_core::config::DEFAULT_RADAR_ZOOM;
        let mut opacity = gh_core::config::DEFAULT_RADAR_OPACITY;
        if let Ok(Ok(Value::Object(cb_map))) =
            tokio::task::spawn_blocking(move || cb.on_set_radar(&req_val)).await
        {
            if let Some(v) = cb_map.get("radar_enabled").or_else(|| cb_map.get("enabled")) {
                en = json_truthy(Some(v), en);
            }
            if let Some(r) = cb_map.get("radar_rect").and_then(Value::as_array)
                && r.len() == 4
                && let (Some(x), Some(y), Some(w), Some(h)) =
                    (r[0].as_f64(), r[1].as_f64(), r[2].as_f64(), r[3].as_f64())
            {
                rect = Some([x, y, w, h]);
            }
            if let Some(z) = cb_map.get("radar_zoom").and_then(Value::as_f64) {
                zoom = z;
            }
            if let Some(op) = cb_map.get("radar_opacity").and_then(Value::as_f64) {
                opacity = op;
            }
        }
        (en, rect, zoom, opacity)
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        if let Some(v) = req.get("enabled").or_else(|| req.get("radar_enabled"))
            && !v.is_null()
        {
            cfg.radar_enabled = json_truthy(Some(v), false);
        }
        if let Some(z) = req.get("radar_zoom").and_then(Value::as_f64) {
            cfg.radar_zoom = z;
        }
        if let Some(op) = req.get("radar_opacity").and_then(Value::as_f64) {
            cfg.radar_opacity = op;
        }
        if let Some(r) = req.get("radar_rect") {
            if r.is_null() {
                cfg.radar_rect = None;
            } else if let Some(arr) = r.as_array()
                && arr.len() == 4
                && let (Some(x), Some(y), Some(w), Some(h)) = (
                    arr[0].as_f64(),
                    arr[1].as_f64(),
                    arr[2].as_f64(),
                    arr[3].as_f64(),
                )
            {
                cfg.radar_rect = Some([x, y, w, h]);
            }
        }
        cfg.normalize();
        save_standalone_config(&inner, &cfg);
        (
            cfg.radar_enabled,
            cfg.radar_rect,
            cfg.radar_zoom,
            cfg.radar_opacity,
        )
    };

    let bcast = json!({
        "type": "RADAR_UPDATED",
        "enabled": enabled,
        "radar_enabled": enabled,
        "radar_rect": radar_rect,
        "radar_zoom": radar_zoom,
        "radar_opacity": radar_opacity,
    });
    broadcast_inner(&inner, bcast, false, false);

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "enabled": enabled,
            "radar_enabled": enabled,
            "radar_rect": radar_rect,
            "radar_zoom": radar_zoom,
            "radar_opacity": radar_opacity,
        }),
    )
}

async fn handle_set_audio(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let enabled_in = req.get("audio_enabled").or_else(|| req.get("enabled"));
    let vol_in = req.get("audio_volume").or_else(|| req.get("volume"));
    let cues_in = req.get("audio_cues").and_then(Value::as_object).cloned();
    let tested = json_truthy(req.get("test"), false);

    let mut audio_enabled = enabled_in.is_none_or(|v| json_truthy(Some(v), true));
    let mut audio_volume = match json_f64(vol_in) {
        Some(f) if f.is_finite() => (f.round() as i64).clamp(0, 100) as i32,
        _ => 50,
    };
    let mut audio_cues = inner
        .config
        .read()
        .expect("config lock poisoned")
        .audio_cues;

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let req_val = Value::Object(req);
        if let Ok(Ok(Value::Object(cb_map))) =
            tokio::task::spawn_blocking(move || cb.on_set_audio(&req_val)).await
        {
            if let Some(v) = cb_map.get("audio_enabled") {
                audio_enabled = json_truthy(Some(v), audio_enabled);
            }
            if let Some(v) = json_f64(cb_map.get("audio_volume"))
                && v.is_finite()
            {
                audio_volume = (v.round() as i64).clamp(0, 100) as i32;
            }
            if let Some(cm) = cb_map.get("audio_cues").and_then(Value::as_object) {
                audio_cues.apply_json_patch(cm);
            } else if let Some(ref cm) = cues_in {
                audio_cues.apply_json_patch(cm);
            }
        }
    } else {
        let mut cfg = inner.config.write().expect("config lock poisoned");
        if enabled_in.is_some() {
            cfg.audio_enabled = audio_enabled;
        } else {
            audio_enabled = cfg.audio_enabled;
        }
        if vol_in.is_some() {
            cfg.audio_volume = audio_volume;
        } else {
            audio_volume = cfg.audio_volume;
        }
        if let Some(ref cm) = cues_in {
            cfg.audio_cues.apply_json_patch(cm);
        }
        audio_cues = cfg.audio_cues;
        save_standalone_config(&inner, &cfg);
    }

    let cues_json = audio_cues.to_json_value();
    broadcast_inner(
        &inner,
        json!({
            "type": "AUDIO_UPDATED",
            "audio_enabled": audio_enabled,
            "audio_volume": audio_volume,
            "audio_cues": cues_json,
        }),
        false,
        false,
    );

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "tested": tested,
            "audio_enabled": audio_enabled,
            "audio_volume": audio_volume,
            "audio_cues": cues_json,
        }),
    )
}

async fn handle_nearby_pins(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req = parse_lenient_json_map(&body);
    strip_internal_owner_fields(&mut req);
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let tab_id = if req.get("tab_id").is_some_and(|v| !v.is_string()) {
        Some("")
    } else {
        req.get("tab_id").and_then(Value::as_str)
    };
    let visible = req.get("tab_visible").and_then(Value::as_bool);
    let focused = req.get("tab_focused").and_then(Value::as_bool);
    let user_initiated = req
        .get("user_initiated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let provider_id = req
        .get("provider_id")
        .or_else(|| req.get("provider"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let now = Instant::now();
    let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    if !inner.claim_or_check_pin_owner_with_tier(
        tab_id,
        provider_id.as_deref(),
        visible,
        focused,
        user_initiated,
        now,
        caller_is_map_tab,
    ) {
        return json_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "count": 0,
                "ignored_secondary_client": true,
                "is_owner": false,
                "active_provider": inner.current_provider(),
            }),
        );
    }
    mark_map_tab_poll(&inner);
    let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
    notify_provider_if_switched(&inner, provider_id.as_deref()).await;
    notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
    if let Some(ref owner) = next_owner {
        req.insert("_active_owner_tab_id".to_owned(), Value::String(owner.clone()));
    }
    req.insert(
        "_active_provider".to_owned(),
        Value::String(inner.current_provider()),
    );
    let map_id = json_i64(req.get("map_id")).unwrap_or(2) as i32;
    let fallback_count = req
        .get("pins")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let count = if let Some(cb) = cb_opt {
        let req_val = Value::Object(req);
        tokio::task::spawn_blocking(move || cb.on_nearby_pins(&req_val))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(fallback_count)
    } else {
        let raw_pins = req
            .get("pins")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        const MAX_NEARBY_PINS: usize = 10_000;
        let bounded_pins = &raw_pins[..raw_pins.len().min(MAX_NEARBY_PINS)];
        let norm_pins: Vec<NavPin> = bounded_pins
            .iter()
            .filter_map(|item| normalize_raw_nav_pin(item, map_id, None))
            .collect();
        let filter_changed = json_truthy(req.get("filter_changed"), false);
        let coverage = if filter_changed {
            None
        } else {
            match (
                json_f64(req.get("lat")),
                json_f64(req.get("lng")),
                json_f64(req.get("coverage_radius")),
            ) {
                (Some(lat), Some(lng), Some(rad))
                    if lat.is_finite() && lng.is_finite() && rad.is_finite() && rad > 0.0 =>
                {
                    Some((lat, lng, rad))
                }
                _ => None,
            }
        };
        let focus_keys_opt: Option<Vec<String>> = req
            .get("focus_keys")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(gh_core::nav_controller::MAX_FOCUS_KEYS)
                    .filter_map(Value::as_str)
                    .filter_map(gh_core::nav_controller::normalize_focus_key)
                    .collect()
            });
        let n = norm_pins.len();
        {
            let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
            if let Some(fkeys) = focus_keys_opt {
                nav.controller.set_focus_keys(fkeys);
            }
            nav.controller.set_pins(norm_pins, filter_changed, coverage);
        }
        push_standalone_lan_snapshot(&inner, false);
        n
    };

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "count": count,
            "is_owner": true,
            "active_provider": inner.current_provider(),
        }),
    )
}

async fn handle_nav_command(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let mut req = parse_lenient_json_map(&body);
    strip_internal_owner_fields(&mut req);
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let inferred_pin_prov = req
        .get("pin")
        .and_then(Value::as_object)
        .and_then(|o| o.get("id"))
        .or_else(|| req.get("pin_id"))
        .and_then(Value::as_str)
        .and_then(|id| inner.provider_of_pin_id(id));
    let req_prov = req
        .get("provider_id")
        .or_else(|| req.get("provider"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(inferred_pin_prov);
    let mut owner_switch: Option<(Option<String>, Option<String>)> = None;
    if caller_is_map_tab || req.contains_key("tab_id") {
        let tab_id_opt: Option<String> = if req.get("tab_id").is_some_and(|v| !v.is_string()) {
            Some(String::new())
        } else {
            req.get("tab_id").and_then(Value::as_str).map(str::to_owned)
        };
        let visible = req.get("tab_visible").and_then(Value::as_bool);
        let focused = req.get("tab_focused").and_then(Value::as_bool);
        let user_initiated = req
            .get("user_initiated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if caller_is_map_tab && (focused == Some(false) || visible == Some(false)) {
            req.insert("auto_switch".to_owned(), Value::Bool(false));
        }
        let now = Instant::now();
        let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        if !inner.claim_or_check_pin_owner_with_tier(
            tab_id_opt.as_deref(),
            req_prov.as_deref(),
            visible,
            focused,
            user_initiated,
            now,
            caller_is_map_tab,
        ) {
            return json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "ignored_secondary_client": true,
                    "is_owner": false,
                    "active_provider": inner.current_provider(),
                }),
            );
        }
        let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        owner_switch = Some((prev_owner, next_owner));
    }
    if req_prov.is_some() {
        notify_provider_if_switched(&inner, req_prov.as_deref()).await;
    }
    if let Some((prev_owner, next_owner)) = owner_switch {
        notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
    }
    let action_str = json_str_trimmed(req.get("action")).to_ascii_lowercase();
    let is_lock_action = matches!(
        action_str.as_str(),
        "lock_target" | "lock_target_pin" | "unlock_target" | "clear_target_lock"
    );
    let is_manual_loc_action = matches!(
        action_str.as_str(),
        "set_manual_location" | "unlock_manual_floor"
    );
    let parsed_action = NavAction::parse_server_action(&action_str);
    if !is_lock_action && !is_manual_loc_action && parsed_action.is_none() {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "action": action_str,
                "error": format!("Unsupported nav action: {action_str:?}"),
            }),
        );
    }

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let res_payload = if let Some(cb) = cb_opt {
        let req_val = Value::Object(req);
        match tokio::task::spawn_blocking(move || cb.on_nav_command(&req_val)).await {
            Ok(Ok(Value::Object(mut m))) => {
                m.entry("ok".to_owned()).or_insert(Value::Bool(true));
                m.entry("action".to_owned())
                    .or_insert_with(|| Value::String(action_str));
                Value::Object(m)
            }
            Ok(Ok(other)) => json!({
                "ok": json_truthy(Some(&other), true),
                "action": action_str,
            }),
            Ok(Err(e)) => json!({"ok": false, "action": action_str, "error": e.to_string()}),
            Err(e) => json!({"ok": false, "action": action_str, "error": e.to_string()}),
        }
    } else if is_lock_action {
        let (payload, should_push_lan) = {
            let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
            if matches!(action_str.as_str(), "unlock_target" | "clear_target_lock") {
                let cleared = nav.controller.clear_user_locks();
                let cur = nav
                    .controller
                    .current_target()
                    .map(NavPin::to_wire_json)
                    .unwrap_or(Value::Null);
                let sum = serde_json::to_value(nav.controller.summary()).unwrap_or(Value::Null);
                (
                    json!({
                        "ok": true,
                        "action": "unlock_target",
                        "cleared": cleared,
                        "target": cur,
                        "summary": sum,
                    }),
                    true,
                )
            } else {
                let pin_val = req.get("pin").cloned().unwrap_or_else(|| Value::Object(req.clone()));
                let map_id = json_i64(pin_val.get("map_id")).unwrap_or(2) as i32;
                if let Some(pin) = normalize_raw_nav_pin(&pin_val, map_id, None) {
                    let locked = nav.controller.lock_target_pin(pin);
                    let sum = serde_json::to_value(nav.controller.summary()).unwrap_or(Value::Null);
                    (
                        json!({
                            "ok": true,
                            "action": "lock_target",
                            "target": locked.to_wire_json(),
                            "summary": sum,
                        }),
                        true,
                    )
                } else {
                    (
                        json!({
                            "ok": false,
                            "action": "lock_target",
                            "error": "Invalid pin payload",
                        }),
                        false,
                    )
                }
            }
        };
        if should_push_lan {
            push_standalone_lan_snapshot(&inner, true);
        }
        payload
    } else if is_manual_loc_action {
        if action_str == "set_manual_location" {
            let lat_ok = req.get("lat").and_then(Value::as_f64).is_some_and(f64::is_finite);
            let lng_ok = req.get("lng").and_then(Value::as_f64).is_some_and(f64::is_finite);
            if !lat_ok || !lng_ok {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({
                        "ok": false,
                        "action": action_str,
                        "error": "set_manual_location requires finite lat and lng",
                    }),
                );
            }
        }
        json!({
            "ok": true,
            "action": action_str,
        })
    } else {
        let action = parsed_action.expect("validated above");
        let pin_id = req
            .get("pin_id")
            .filter(|v| !v.is_null())
            .map(|v| json_str_trimmed(Some(v)))
            .filter(|s| !s.is_empty());

        let (payload, should_push_lan) = {
            let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
            match action {
                NavAction::Guide => {
                    nav.guide_open = !nav.guide_open;
                    let cur = nav
                        .controller
                        .current_target()
                        .map(NavPin::to_wire_json)
                        .unwrap_or(Value::Null);
                    let sum = serde_json::to_value(nav.controller.summary()).unwrap_or(Value::Null);
                    (
                        json!({
                            "ok": true,
                            "action": "guide",
                            "guide_open": nav.guide_open,
                            "target": cur,
                            "summary": sum,
                        }),
                        false,
                    )
                }
                NavAction::Layout => {
                    nav.edit_mode = !nav.edit_mode;
                    let cur = nav
                        .controller
                        .current_target()
                        .map(NavPin::to_wire_json)
                        .unwrap_or(Value::Null);
                    let sum = serde_json::to_value(nav.controller.summary()).unwrap_or(Value::Null);
                    (
                        json!({
                            "ok": true,
                            "action": "layout",
                            "edit_mode": nav.edit_mode,
                            "target": cur,
                            "summary": sum,
                        }),
                        false,
                    )
                }
                _ => {
                    let target_val = match action {
                        NavAction::Next => nav.controller.next_target().map(NavPin::to_wire_json),
                        NavAction::Prev => nav.controller.prev_target().map(NavPin::to_wire_json),
                        NavAction::Skip => nav.controller.skip_current().map(NavPin::to_wire_json),
                        NavAction::Blacklist => {
                            nav.controller.blacklist_current().map(NavPin::to_wire_json)
                        }
                        NavAction::Mark => nav
                            .controller
                            .mark_collected(pin_id.as_deref())
                            .map(NavPin::to_wire_json),
                        NavAction::Undo => nav.controller.undo().map(NavPin::to_wire_json),
                        NavAction::Refresh => nav
                            .controller
                            .refresh_nearest(None, None, None, None, None)
                            .map(NavPin::to_wire_json),
                        NavAction::ClearRoute => {
                            nav.controller.clear_route_queue();
                            nav.route_legs.clear();
                            nav.controller.current_target().map(NavPin::to_wire_json)
                        }
                        NavAction::Guide | NavAction::Layout => unreachable!(),
                    };
                    let sum = serde_json::to_value(nav.controller.summary()).unwrap_or(Value::Null);
                    (
                        json!({
                            "ok": true,
                            "action": action.as_str(),
                            "target": target_val.unwrap_or(Value::Null),
                            "summary": sum,
                        }),
                        true,
                    )
                }
            }
        };

        if should_push_lan {
            push_standalone_lan_snapshot(&inner, true);
        }
        payload
    };

    json_response(StatusCode::OK, &res_payload)
}

fn try_acquire_heavy_job(
    inner: &SyncInner,
) -> Result<tokio::sync::OwnedSemaphorePermit, Box<Response>> {
    inner.heavy_job_sem.clone().try_acquire_owned().map_err(|_| {
        Box::new(json_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "ok": false, "error": "Server busy with another heavy compute job" }),
        ))
    })
}

async fn handle_plan_tsp_route(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let _heavy_permit = match try_acquire_heavy_job(&inner) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let req = parse_lenient_json_map(&body);
    if let Some(arr) = req.get("pins").and_then(Value::as_array)
        && arr.len() > gh_core::tsp_route::MAX_TSP_PINS
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "error": format!(
                    "Too many pins for TSP planning ({} > max {})",
                    arr.len(),
                    gh_core::tsp_route::MAX_TSP_PINS
                ),
            }),
        );
    }
    if let Some(arr) = req.get("waypoints").and_then(Value::as_array)
        && arr.len() > gh_core::tsp_route::MAX_TSP_TELEPORTS
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "error": format!(
                    "Too many waypoints for TSP planning ({} > max {})",
                    arr.len(),
                    gh_core::tsp_route::MAX_TSP_TELEPORTS
                ),
            }),
        );
    }
    let map_id = json_i64(req.get("map_id")).unwrap_or(2) as i32;
    let teleport_penalty = json_f64(req.get("teleport_penalty"))
        .filter(|f| f.is_finite())
        .unwrap_or(DEFAULT_TELEPORT_PENALTY);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let route_res: CoreResult<Value> = if let Some(cb) = cb_opt {
        let req_val = Value::Object(req.clone());
        match tokio::task::spawn_blocking(move || cb.on_plan_tsp_route(&req_val)).await {
            Ok(r) => r,
            Err(e) => Err(CoreError::Sync(e.to_string())),
        }
    } else {
        let req_clone = req.clone();
        tokio::task::spawn_blocking(move || {
            let pins_val = req_clone
                .get("pins")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let pin_inputs: Vec<TspPinInput> = if pins_val.is_array() {
                serde_json::from_value(pins_val)?
            } else {
                Vec::new()
            };

            let start_pos: Option<TspCoordInput> = match req_clone.get("start_pos") {
                Some(v) if !v.is_null() => Some(serde_json::from_value(v.clone())?),
                _ => None,
            };

            let waypoints: Vec<TspWaypoint> = match req_clone.get("waypoints") {
                Some(v) if !v.is_null() => {
                    let raw_wps: Vec<TspWaypointInput> = serde_json::from_value(v.clone())?;
                    normalize_waypoints(&raw_wps)
                }
                _ => load_waypoints_for_map(map_id, None).unwrap_or_default(),
            };

            let plan = plan_route(
                &pin_inputs,
                start_pos,
                Some(&waypoints),
                TspPlanOptions {
                    teleport_penalty,
                    ..Default::default()
                },
            )?;
            serde_json::to_value(plan).map_err(CoreError::Json)
        })
        .await
        .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    };

    let route_val = match route_res {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let route_map = match route_val {
        Value::Object(m) => m,
        _ => {
            let mut m = Map::new();
            m.insert("ordered_pins".to_owned(), Value::Array(Vec::new()));
            m.insert("legs".to_owned(), Value::Array(Vec::new()));
            m.insert("teleport_hints".to_owned(), Value::Array(Vec::new()));
            m
        }
    };

    if inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .is_none()
    {
        let legs = route_map
            .get("legs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let ordered_nav_pins: Vec<NavPin> = route_map
            .get("ordered_pins")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| normalize_raw_nav_pin(p, map_id, None))
                    .collect()
            })
            .unwrap_or_default();
        {
            let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
            nav.route_legs = legs;
            if ordered_nav_pins.is_empty() {
                nav.controller.clear_route_queue();
            } else {
                nav.controller.set_route_queue(ordered_nav_pins);
            }
        }
        push_standalone_lan_snapshot(&inner, true);
    }

    let mut bcast = Map::new();
    bcast.insert(
        "type".to_owned(),
        Value::String("TSP_ROUTE_UPDATED".to_owned()),
    );
    bcast.insert("map_id".to_owned(), json!(map_id));
    for (k, v) in &route_map {
        bcast.insert(k.clone(), v.clone());
    }
    broadcast_inner(&inner, Value::Object(bcast), false, false);

    let mut resp_map = Map::new();
    resp_map.insert("ok".to_owned(), Value::Bool(true));
    resp_map.insert("map_id".to_owned(), json!(map_id));
    for (k, v) in route_map {
        resp_map.insert(k, v);
    }
    json_response(StatusCode::OK, &Value::Object(resp_map))
}

async fn handle_app_update(
    State(inner): State<Arc<SyncInner>>,
    method: Method,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let mut req = if method == Method::GET {
        Map::new()
    } else {
        let mut parsed = parse_lenient_json_map(&body);
        strip_internal_owner_fields(&mut parsed);
        parsed
    };
    let action = req
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "status".to_owned());
    req.insert("action".to_owned(), Value::String(action.clone()));
    let req_val = Value::Object(req.clone());

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    if let Some(cb) = cb_opt {
        let res = match tokio::task::spawn_blocking(move || cb.on_app_update(&req_val)).await {
            Ok(r) => r,
            Err(e) => Err(CoreError::Sync(e.to_string())),
        };
        return match res {
            Ok(val) => {
                let mut map = match val {
                    Value::Object(m) => m,
                    other => {
                        let mut m = Map::new();
                        m.insert("data".to_owned(), other);
                        m
                    }
                };
                map.entry("ok".to_owned()).or_insert(Value::Bool(true));
                json_response(StatusCode::OK, &Value::Object(map))
            }
            Err(e) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            ),
        };
    }

    match action.as_str() {
        "status" => {
            let (mode, auto_check) = {
                let cfg = inner.config.read().expect("config lock poisoned");
                (cfg.app_update_mode.clone(), cfg.auto_check_app_updates)
            };
            json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "phase": "idle",
                    "current_version": gh_core::APP_VERSION,
                    "has_update": false,
                    "app_update_mode": mode,
                    "auto_check_app_updates": auto_check,
                    "map_data": { "phase": "idle" },
                }),
            )
        }
        "set_mode" | "set_auto_check" => {
            let next_mode = if let Some(m) = req
                .get("mode")
                .or_else(|| req.get("app_update_mode"))
                .and_then(Value::as_str)
            {
                let norm = m.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "auto" | "notify" | "off") {
                    norm
                } else {
                    return json_response(
                        StatusCode::BAD_REQUEST,
                        &json!({"ok": false, "error": format!("Invalid app_update_mode: {m}")}),
                    );
                }
            } else {
                let enabled = json_truthy(
                    req.get("enabled").or_else(|| req.get("auto_check_app_updates")),
                    true,
                );
                if enabled { "notify".to_owned() } else { "off".to_owned() }
            };
            let enabled = next_mode != "off";
            let cfg_clone = {
                let mut cfg = inner.config.write().expect("config lock poisoned");
                cfg.app_update_mode = next_mode.clone();
                cfg.auto_check_app_updates = enabled;
                cfg.clone()
            };
            save_standalone_config(&inner, &cfg_clone);
            json_response(
                StatusCode::OK,
                &json!({"ok": true, "app_update_mode": next_mode, "auto_check_app_updates": enabled}),
            )
        }
        _ => json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Update service unavailable in standalone mode"}),
        ),
    }
}

fn broadcast_standalone_route_updated(inner: &Arc<SyncInner>, status_json: &Value) {
    let mut bcast = status_json.as_object().cloned().unwrap_or_default();
    bcast.insert("type".to_owned(), Value::String("ROUTE_UPDATED".to_owned()));
    broadcast_inner(inner, Value::Object(bcast), false, false);
}

async fn handle_route(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let mut req = if method == Method::GET {
        Map::new()
    } else {
        let mut parsed = parse_lenient_json_map(&body);
        strip_internal_owner_fields(&mut parsed);
        parsed
    };
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let explicit_action = req
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if caller_is_map_tab && method != Method::GET && explicit_action.is_none() {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Explicit route action is required"}),
        );
    }
    let action = explicit_action.unwrap_or_else(|| {
        if method == Method::GET {
            "status".to_owned()
        } else if req.contains_key("sections")
            || req.contains_key("data")
            || req.contains_key("format")
            || req.contains_key("raw")
            || req.contains_key("document")
        {
            "load".to_owned()
        } else {
            "status".to_owned()
        }
    });
    let export_has_filename = action == "export"
        && req
            .get("filename")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    if caller_is_map_tab
        && (export_has_filename
            || matches!(
                action.as_str(),
                "save"
                    | "list_saved"
                    | "load_saved"
                    | "reset_saved"
                    | "delete_saved"
                    | "import"
                    | "import_multi"
                    | "build_from_pins"
                    | "community_catalog"
                    | "community_preview"
                    | "community_progress"
                    | "community_download"
                    | "open_routes_dir"
                    | "set_auto_pass"
                    | "set_auto_detour"
            ))
    {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"ok": false, "error": "Route library mutation is forbidden from map tabs"}),
        );
    }
    let is_mutating_route_action = matches!(
        action.as_str(),
        "load"
            | "clear"
            | "reset"
            | "reset_section"
            | "set_sections_enabled"
            | "section"
            | "set_section"
            | "sync_marked"
            | "mark_stop"
            | "unmark_stop"
    );
    if caller_is_map_tab && is_mutating_route_action {
        let tab_id_opt = if req.get("tab_id").is_some_and(|v| !v.is_string()) {
            Some("")
        } else {
            req.get("tab_id").and_then(Value::as_str)
        };
        let req_prov = req
            .get("provider_id")
            .or_else(|| req.get("provider"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let visible = req.get("tab_visible").and_then(Value::as_bool);
        let focused = req.get("tab_focused").and_then(Value::as_bool);
        let user_initiated = req
            .get("user_initiated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let now = Instant::now();
        let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        if !inner.claim_or_check_pin_owner_with_tier(
            tab_id_opt,
            req_prov.as_deref(),
            visible,
            focused,
            user_initiated,
            now,
            true,
        ) {
            return json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "ignored_secondary_client": true,
                    "is_owner": false,
                    "active_provider": inner.current_provider(),
                }),
            );
        }
        let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        if req_prov.is_some() {
            notify_provider_if_switched(&inner, req_prov.as_deref()).await;
        }
        notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
    }
    if caller_is_map_tab {
        req.insert("_caller_is_map_tab".to_owned(), Value::Bool(true));
    }
    req.insert("action".to_owned(), Value::String(action.clone()));
    let req_val = Value::Object(req.clone());

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    if let Some(cb) = cb_opt {
        let res = match tokio::task::spawn_blocking(move || cb.on_route_command(&req_val)).await {
            Ok(r) => r,
            Err(e) => Err(CoreError::Sync(e.to_string())),
        };
        return match res {
            Ok(val) => {
                let mut map = match val {
                    Value::Object(m) => m,
                    other => {
                        let mut m = Map::new();
                        m.insert("data".to_owned(), other);
                        m
                    }
                };
                map.entry("ok".to_owned()).or_insert(Value::Bool(true));
                json_response(StatusCode::OK, &Value::Object(map))
            }
            Err(e) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": e.to_string()}),
            ),
        };
    }

    // Standalone fallback (headless tests without AppState callbacks)
    let standalone_res: CoreResult<Value> = match action.as_str() {
        "status" => {
            let nav = inner.nav_state.lock().expect("nav_state lock poisoned");
            Ok(nav.controller.route_status_json())
        }
        "load" | "import" => {
            match parse_route_auto(&req_val, None) {
                Ok(doc) => {
                    let sec_idx = req
                        .get("section_index")
                        .and_then(Value::as_u64)
                        .map(|u| u as usize);
                    let marked: Vec<String> = req
                        .get("marked_ids")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let status_json = {
                        let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                        nav.controller.load_route_document(doc, sec_idx, &marked);
                        nav.controller.route_status_json()
                    };
                    push_standalone_lan_snapshot(&inner, true);
                    inner.lan_companion.update_route_snapshot(status_json.clone());
                    broadcast_standalone_route_updated(&inner, &status_json);
                    Ok(status_json)
                }
                Err(e) => Err(e),
            }
        }
        "section" => {
            let idx = req
                .get("section_index")
                .and_then(Value::as_u64)
                .map(|u| u as usize)
                .unwrap_or(0);
            let (ok_sel, status_json) = {
                let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                let ok_sel = nav.controller.select_route_section(idx);
                (ok_sel, nav.controller.route_status_json())
            };
            if !ok_sel {
                Err(CoreError::InvalidArgument(format!(
                    "Invalid section_index: {idx}"
                )))
            } else {
                push_standalone_lan_snapshot(&inner, true);
                inner.lan_companion.update_route_snapshot(status_json.clone());
                broadcast_standalone_route_updated(&inner, &status_json);
                Ok(status_json)
            }
        }
        "reset" => {
            let (was_reset, status_json) = {
                let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                let ok = nav.controller.reset_route_progress();
                (ok, nav.controller.route_status_json())
            };
            if !was_reset {
                Err(CoreError::InvalidArgument("No active route".to_owned()))
            } else {
                push_standalone_lan_snapshot(&inner, true);
                inner.lan_companion.update_route_snapshot(status_json.clone());
                broadcast_standalone_route_updated(&inner, &status_json);
                Ok(status_json)
            }
        }
        "clear" => {
            let status_json = {
                let mut nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                nav.controller.clear_route_document();
                nav.route_legs.clear();
                nav.controller.route_status_json()
            };
            push_standalone_lan_snapshot(&inner, true);
            inner.lan_companion.update_route_snapshot(status_json.clone());
            broadcast_standalone_route_updated(&inner, &status_json);
            Ok(status_json)
        }
        "export" => {
            let exported = {
                let nav = inner.nav_state.lock().expect("nav_state lock poisoned");
                nav.controller
                    .active_route_doc()
                    .map(|(doc, _)| (doc.suggested_filename(), doc.to_value()))
            };
            match exported {
                Some((fname, Ok(doc_val))) => Ok(json!({
                    "filename": fname,
                    "doc": doc_val,
                })),
                Some((_, Err(e))) => Err(e),
                None => Err(CoreError::InvalidArgument("No active route".to_owned())),
            }
        }
        "parse_share_url" => {
            let url = json_str_trimmed(req.get("url"));
            if let Some((map_id, share_id)) = parse_hoyolab_route_share_url(&url) {
                Ok(json!({
                    "map_id": map_id,
                    "share_id": share_id,
                    "url": url,
                }))
            } else {
                Err(CoreError::InvalidArgument(
                    "Invalid HoYoLAB interactive-map share URL".to_owned(),
                ))
            }
        }
        other => Err(CoreError::InvalidArgument(format!(
            "Unsupported route action: {other}"
        ))),
    };

    match standalone_res {
        Ok(val) => {
            let mut map = match val {
                Value::Object(m) => m,
                other => {
                    let mut m = Map::new();
                    m.insert("data".to_owned(), other);
                    m
                }
            };
            map.insert("ok".to_owned(), Value::Bool(true));
            json_response(StatusCode::OK, &Value::Object(map))
        }
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": e.to_string()}),
        ),
    }
}

async fn handle_lan_companion(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let action = {
        let s = json_str_trimmed(req.get("action")).to_ascii_lowercase();
        if s.is_empty() { "status".to_owned() } else { s }
    };

    if !matches!(
        action.as_str(),
        "status" | "start" | "stop" | "rotate" | "rotate_pin" | "toggle"
    ) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "running": false,
                "url": "",
                "pin": "",
                "qr_svg": "",
                "error": format!("Unsupported lan_companion action: {action:?}"),
            }),
        );
    }

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        let req_val = Value::Object(req);
        let res = tokio::task::spawn_blocking(move || cb.on_lan_companion(&req_val)).await;
        match res {
            Ok(Ok(Value::Object(cb_map))) => {
                let mut out = Map::new();
                let ok_val = cb_map
                    .get("ok")
                    .is_none_or(|v| json_truthy(Some(v), true));
                let running_val = cb_map
                    .get("running")
                    .or_else(|| cb_map.get("is_running"))
                    .is_some_and(|v| json_truthy(Some(v), false));
                let url_val = cb_map
                    .get("url")
                    .or_else(|| cb_map.get("companion_url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let pin_val = cb_map
                    .get("pin")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let qr_val = cb_map
                    .get("qr_svg")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();

                out.insert("ok".to_owned(), Value::Bool(ok_val));
                out.insert("running".to_owned(), Value::Bool(running_val));
                out.insert("url".to_owned(), Value::String(url_val));
                out.insert("pin".to_owned(), Value::String(pin_val));
                out.insert("qr_svg".to_owned(), Value::String(qr_val));
                for (k, v) in cb_map {
                    out.entry(k).or_insert(v);
                }
                return json_response(StatusCode::OK, &Value::Object(out));
            }
            Ok(Ok(_)) => {
                return json_response(
                    StatusCode::OK,
                    &json!({"ok": false, "running": false, "url": "", "pin": "", "qr_svg": ""}),
                );
            }
            Ok(Err(e)) => {
                return json_response(
                    StatusCode::OK,
                    &json!({"ok": false, "running": inner.lan_companion.is_running(), "url": "", "pin": "", "qr_svg": "", "error": e.to_string()}),
                );
            }
            Err(e) => {
                return json_response(
                    StatusCode::OK,
                    &json!({"ok": false, "running": inner.lan_companion.is_running(), "url": "", "pin": "", "qr_svg": "", "error": e.to_string()}),
                );
            }
        }
    }

    // Standalone LAN Companion management inside gh-net
    let lan = Arc::clone(&inner.lan_companion);
    let configured_port = inner
        .config
        .read()
        .expect("config lock poisoned")
        .lan_companion_port;

    let mut mutated = false;
    let op_res: CoreResult<()> = match action.as_str() {
        "status" => Ok(()),
        "start" => {
            if !lan.is_running() {
                lan.set_port(configured_port);
                lan.start().await.map(|_| ())
            } else {
                Ok(())
            }
        }
        "stop" => {
            if lan.is_running() {
                lan.stop().await;
            }
            Ok(())
        }
        "rotate" | "rotate_pin" => {
            lan.rotate_credentials();
            mutated = true;
            Ok(())
        }
        "toggle" => {
            if lan.is_running() {
                lan.stop().await;
                Ok(())
            } else {
                lan.set_port(configured_port);
                lan.start().await.map(|_| ())
            }
        }
        _ => unreachable!(),
    };

    if let Err(e) = op_res {
        return json_response(
            StatusCode::OK,
            &json!({
                "ok": false,
                "running": lan.is_running(),
                "url": "",
                "pin": "",
                "qr_svg": "",
                "error": e.to_string(),
            }),
        );
    }

    let running_now = lan.is_running();
    if matches!(action.as_str(), "start" | "stop" | "toggle") {
        mutated = true;
        let mut cfg = inner.config.write().expect("config lock poisoned");
        cfg.lan_companion_enabled = running_now;
        save_standalone_config(&inner, &cfg);
    }

    if running_now && matches!(action.as_str(), "start" | "toggle") {
        push_standalone_lan_snapshot(&inner, true);
    }

    let info = lan.get_connection_info();
    if mutated {
        broadcast_inner(
            &inner,
            json!({
                "type": "LAN_COMPANION_UPDATED",
                "running": info.is_running,
            }),
            false,
            false,
        );
    }

    let mut resp_map = match serde_json::to_value(&info) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    resp_map.insert("ok".to_owned(), Value::Bool(true));
    resp_map.insert("running".to_owned(), Value::Bool(info.is_running));
    json_response(StatusCode::OK, &Value::Object(resp_map))
}

async fn handle_local_sync(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Response {
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let (method_str, req_val) = if method == Method::GET {
        ("GET", Value::Object(Map::new()))
    } else {
        let Ok(Value::Object(mut req)) = serde_json::from_slice::<Value>(&body) else {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "Invalid JSON object"}),
            );
        };
        let action = req
            .get("action")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let Some(action) = action else {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "Explicit local_sync action is required"}),
            );
        };
        let is_cloud_sync_action = matches!(
            action.as_str(),
            "ingest_snapshot"
                | "claim_flush_batch"
                | "ack_flush_batch"
                | "adopt_offline_ops"
                | "discard_offline_ops"
        );
        if caller_is_map_tab && !is_cloud_sync_action {
            return json_response(
                StatusCode::FORBIDDEN,
                &json!({"ok": false, "error": "Action is forbidden from map tabs"}),
            );
        }
        if !is_cloud_sync_action && !matches!(action.as_str(), "set_filters" | "catalog_status") {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": "Unsupported local_sync action"}),
            );
        }
        if is_cloud_sync_action {
            strip_internal_owner_fields(&mut req);
            if caller_is_map_tab
                && let Some(auth_prov) = req.get("provider_id").and_then(Value::as_str)
                && let Some(req_prov) = req.get("provider").and_then(Value::as_str)
                && !req_prov.trim().eq_ignore_ascii_case(auth_prov.trim())
            {
                return json_response(
                    StatusCode::FORBIDDEN,
                    &json!({"ok": false, "error": "Provider mismatch for map tab"}),
                );
            }
            let now = Instant::now();
            let is_ack_flush = action == "ack_flush_batch";
            // Exempt `ack_flush_batch` from secondary-client owner rejection so switching tabs
            // mid-flush never drops the lease acknowledgment (journal validates lease_id + tab_id).
            if !is_ack_flush && (caller_is_map_tab || req.contains_key("tab_id")) {
                let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
                let tab_id_opt = if req.get("tab_id").is_some_and(|v| !v.is_string()) {
                    Some("")
                } else {
                    req.get("tab_id").and_then(Value::as_str)
                };
                let req_prov = req
                    .get("provider_id")
                    .or_else(|| req.get("provider"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let visible = req.get("tab_visible").and_then(Value::as_bool);
                let focused = req.get("tab_focused").and_then(Value::as_bool);
                let user_initiated = req
                    .get("user_initiated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !inner.claim_or_check_pin_owner_with_tier(
                    tab_id_opt,
                    req_prov.as_deref(),
                    visible,
                    focused,
                    user_initiated,
                    now,
                    caller_is_map_tab,
                ) {
                    return json_response(
                        StatusCode::OK,
                        &json!({
                            "ok": true,
                            "ignored_secondary_client": true,
                            "is_owner": false,
                            "active_provider": inner.current_provider(),
                        }),
                    );
                }
                let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
                notify_provider_if_switched(&inner, req_prov.as_deref()).await;
                notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref())
                    .await;
            }
            mark_map_tab_poll(&inner);
            if !is_ack_flush
                && let Some((owner, _)) = inner.current_owner_snapshot(now)
            {
                req.insert("_active_owner_tab_id".to_owned(), Value::String(owner));
            }
            req.insert(
                "_active_provider".to_owned(),
                Value::String(inner.current_provider()),
            );
        }
        if caller_is_map_tab {
            req.insert("_caller_is_map_tab".to_owned(), Value::Bool(true));
        }
        req.insert("action".to_owned(), Value::String(action));
        ("POST", Value::Object(req))
    };

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let Some(cb) = cb_opt else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "local_sync unavailable"}),
        );
    };
    let res = match tokio::task::spawn_blocking(move || cb.on_local_sync(method_str, &req_val)).await
    {
        Ok(r) => r,
        Err(e) => Err(CoreError::Sync(e.to_string())),
    };
    match res {
        Ok(val) => {
            let mut map = match val {
                Value::Object(m) => m,
                other => {
                    let mut m = Map::new();
                    m.insert("data".to_owned(), other);
                    m
                }
            };
            map.entry("ok".to_owned()).or_insert(Value::Bool(true));
            json_response(StatusCode::OK, &Value::Object(map))
        }
        Err(e) => {
            let msg = sanitize_http_error_message(&e.to_string());
            let status = if matches!(
                msg.as_str(),
                "account_mismatch" | "confirmation_required" | "lease_owner_mismatch"
            ) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            json_response(status, &json!({"ok": false, "error": msg}))
        }
    }
}

async fn handle_lan_pins(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(val @ Value::Object(_)) = serde_json::from_slice::<Value>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "error": "Invalid JSON object"}),
        );
    };
    let caller_is_map_tab = is_map_tab_caller(&headers);
    let mut val = val;
    let now = Instant::now();
    let mut next_owner_for_cb: Option<String> = None;
    if let Value::Object(ref mut obj) = val {
        strip_internal_owner_fields(obj);
        let tab_id = if obj.get("tab_id").is_some_and(|v| !v.is_string()) {
            Some("")
        } else {
            obj.get("tab_id").and_then(Value::as_str)
        };
        let visible = obj.get("tab_visible").and_then(Value::as_bool);
        let focused = obj.get("tab_focused").and_then(Value::as_bool);
        let user_initiated = obj
            .get("user_initiated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let provider_id = obj
            .get("provider_id")
            .or_else(|| obj.get("provider"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let prev_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        if !inner.claim_or_check_pin_owner_with_tier(
            tab_id,
            provider_id.as_deref(),
            visible,
            focused,
            user_initiated,
            now,
            caller_is_map_tab,
        ) {
            return json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "rev": 0,
                    "ignored_secondary_client": true,
                    "is_owner": false,
                    "active_provider": inner.current_provider(),
                }),
            );
        }
        mark_map_tab_poll(&inner);
        let next_owner = inner.current_owner_snapshot(now).map(|(tid, _)| tid);
        notify_provider_if_switched(&inner, provider_id.as_deref()).await;
        notify_owner_if_switched(&inner, prev_owner.as_deref(), next_owner.as_deref()).await;
        next_owner_for_cb = next_owner;
    }
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    if let Some(cb) = cb_opt {
        if let Value::Object(ref mut obj) = val {
            if let Some(ref owner) = next_owner_for_cb {
                obj.insert("_active_owner_tab_id".to_owned(), Value::String(owner.clone()));
            }
            obj.insert(
                "_active_provider".to_owned(),
                Value::String(inner.current_provider()),
            );
        }
        match tokio::task::spawn_blocking(move || {
            cb.on_lan_pins(&val);
            if let Value::Object(ref mut obj) = val {
                strip_internal_owner_fields(obj);
            }
            val
        })
        .await
        {
            Ok(returned) => val = returned,
            Err(_) => return json_response(StatusCode::OK, &json!({"ok": true, "rev": 0})),
        }
    }
    let rev = inner.lan_companion.update_pins_snapshot(val);
    json_response(StatusCode::OK, &json!({"ok": true, "rev": rev}))
}

async fn handle_launch_borderless(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let req_val = Value::Object(parse_lenient_json_map(&body));

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let launch_res = if let Some(cb) = cb_opt {
        match tokio::task::spawn_blocking(move || cb.on_launch_borderless(&req_val)).await {
            Ok(Ok(Value::Object(mut m))) => {
                let ok_val = m.get("ok").is_some_and(|v| json_truthy(Some(v), false));
                let dry_run = m
                    .get("dry_run")
                    .is_some_and(|v| json_truthy(Some(v), false));
                let launched_val = m
                    .get("launched")
                    .map_or(ok_val && !dry_run, |v| json_truthy(Some(v), false));
                let msg_val = m
                    .get("message")
                    .or_else(|| m.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if launched_val {
                            "Launched".to_owned()
                        } else {
                            String::new()
                        }
                    });
                m.insert("ok".to_owned(), Value::Bool(ok_val));
                m.insert("launched".to_owned(), Value::Bool(launched_val));
                m.insert("message".to_owned(), Value::String(msg_val));
                Value::Object(m)
            }
            Ok(Ok(other)) => {
                let ok_val = json_truthy(Some(&other), false);
                json!({"ok": ok_val, "launched": ok_val, "message": ""})
            }
            Ok(Err(e)) => json!({"ok": false, "launched": false, "message": e.to_string()}),
            Err(e) => json!({"ok": false, "launched": false, "message": e.to_string()}),
        }
    } else {
        json!({
            "ok": false,
            "launched": false,
            "message": "Borderless launcher not configured",
        })
    };

    json_response(StatusCode::OK, &launch_res)
}

async fn handle_cross_map_export(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let _heavy_permit = match try_acquire_heavy_job(&inner) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let req = parse_lenient_json_map(&body);
    let target_format = {
        let raw = req
            .get("target_format")
            .filter(|v| json_truthy(Some(v), false))
            .or_else(|| req.get("format").filter(|v| json_truthy(Some(v), false)));
        let s = json_str_trimmed(raw).to_ascii_lowercase();
        if s.is_empty() { "canonical".to_owned() } else { s }
    };

    if !matches!(
        target_format.as_str(),
        "kongying" | "appsample" | "genshinmap" | "canonical"
    ) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "format": target_format,
                "payload": Value::Null,
                "report": Value::Null,
                "error": format!("Unsupported target_format: {target_format:?}"),
            }),
        );
    }

    let req_val = Value::Object(req);
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let res: CoreResult<Value> = if let Some(cb) = cb_opt {
        tokio::task::spawn_blocking(move || cb.on_cross_map_export(&req_val))
            .await
            .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    } else if crate::cross_map_service::request_uses_cached_kongying_export(&req_val) {
        let cache_dir = gh_core::paths::AppPaths::resolve().cache_dir;
        crate::cross_map_service::export_hoyolab_to_kongying_cached(&req_val, &cache_dir).await
    } else {
        tokio::task::spawn_blocking(move || execute_cross_map_export(&req_val, None, None))
            .await
            .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    };

    match res {
        Ok(Value::Object(m)) => {
            let mut out = Map::new();
            let ok_val = m.get("ok").is_none_or(|v| json_truthy(Some(v), true));
            let fmt_val = m
                .get("format")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&target_format)
                .to_owned();
            out.insert("ok".to_owned(), Value::Bool(ok_val));
            out.insert("format".to_owned(), Value::String(fmt_val));
            out.insert(
                "payload".to_owned(),
                m.get("payload").cloned().unwrap_or(Value::Null),
            );
            out.insert(
                "report".to_owned(),
                m.get("report").cloned().unwrap_or(Value::Null),
            );
            for (k, v) in m {
                out.entry(k).or_insert(v);
            }
            json_response(StatusCode::OK, &Value::Object(out))
        }
        Ok(other) => json_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "format": target_format,
                "payload": other,
                "report": Value::Null,
            }),
        ),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "format": target_format,
                "payload": Value::Null,
                "report": Value::Null,
                "error": e.to_string(),
            }),
        ),
    }
}

async fn handle_calibrate_provider(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let _heavy_permit = match try_acquire_heavy_job(&inner) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let req = parse_lenient_json_map(&body);
    let req_val = Value::Object(req);
    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();
    let res: CoreResult<Value> = if let Some(cb) = cb_opt {
        tokio::task::spawn_blocking(move || cb.on_calibrate_provider(&req_val))
            .await
            .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    } else {
        tokio::task::spawn_blocking(move || execute_provider_calibration(&req_val, &[]))
            .await
            .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    };
    match res {
        Ok(val) => {
            let status = if val.get("ok").and_then(Value::as_bool) == Some(false) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::OK
            };
            json_response(status, &val)
        }
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "ok": false,
                "error": e.to_string(),
            }),
        ),
    }
}

async fn handle_cross_map_import_preview(
    State(inner): State<Arc<SyncInner>>,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let _heavy_permit = match try_acquire_heavy_job(&inner) {
        Ok(p) => p,
        Err(resp) => return *resp,
    };
    let req = parse_lenient_json_map(&body);
    let cache_dir = gh_core::paths::AppPaths::resolve().cache_dir;
    match crate::cross_map_service::execute_cross_map_import_preview(&req, &cache_dir).await {
        Ok(val) => json_response(StatusCode::OK, &val),
        Err(CoreError::InvalidArgument(msg)) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "ok": false, "error": msg }),
        ),
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "ok": false, "error": err.to_string() }),
        ),
    }
}

async fn handle_cross_map_import_history(
    State(inner): State<Arc<SyncInner>>,
    method: Method,
    body: Bytes,
) -> Response {
    mark_client_poll(&inner);
    let cache_dir = gh_core::paths::AppPaths::resolve().cache_dir;
    let res = if method == Method::GET {
        tokio::task::spawn_blocking(move || {
            crate::cross_map_service::handle_import_history_command(None, &cache_dir)
        })
        .await
        .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    } else {
        let req = parse_lenient_json_map(&body);
        tokio::task::spawn_blocking(move || {
            crate::cross_map_service::handle_import_history_command(Some(&req), &cache_dir)
        })
        .await
        .unwrap_or_else(|e| Err(CoreError::Sync(e.to_string())))
    };
    match res {
        Ok(val) => json_response(StatusCode::OK, &val),
        Err(CoreError::InvalidArgument(msg)) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({ "ok": false, "error": msg }),
        ),
        Err(err) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "ok": false, "error": err.to_string() }),
        ),
    }
}

fn attach_no_store_headers(resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store, private"));
    headers.insert(
        HeaderName::from_static("pragma"),
        HeaderValue::from_static("no-cache"),
    );
}

async fn handle_wish_url(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if is_map_tab_caller(&headers) {
        let mut resp = forbidden_no_cors_response();
        attach_no_store_headers(&mut resp);
        return resp;
    }

    mark_client_poll(&inner);
    let req = parse_lenient_json_map(&body);
    let req_val = Value::Object(req);

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let mut resp = if let Some(cb) = cb_opt {
        match tokio::task::spawn_blocking(move || cb.on_wish_url(&req_val)).await {
            Ok(Ok(val)) => json_response(StatusCode::OK, &val),
            Ok(Err(CoreError::InvalidArgument(msg))) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": msg}),
            ),
            Ok(Err(err)) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
            Err(err) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
        }
    } else {
        json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error_code": "unconfigured"}),
        )
    };
    attach_no_store_headers(&mut resp);
    resp
}

#[derive(Debug, Default, Deserialize)]
struct GuideVideoFrameQuery {
    #[serde(default)]
    session_id: Option<u64>,
    #[serde(default)]
    t: Option<f64>,
    #[serde(default)]
    dur: Option<f64>,
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    muted: Option<bool>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    end: Option<f64>,
    #[serde(default)]
    block: Option<f64>,
    #[serde(default)]
    buf: Option<f64>,
    #[serde(default)]
    rate: Option<f64>,
}

async fn handle_guide_video_frame(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    Query(q): Query<GuideVideoFrameQuery>,
    body: Bytes,
) -> Response {
    if is_map_tab_caller(&headers) {
        let mut resp = forbidden_no_cors_response();
        attach_no_store_headers(&mut resp);
        return resp;
    }
    if body.len() > GUIDE_VIDEO_FRAME_MAX_BYTES {
        return json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &json!({"ok": false, "error": "frame_too_large"}),
        );
    }

    mark_client_poll(&inner);
    let meta = json!({
        "session_id": q.session_id.unwrap_or(0),
        "t": q.t.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0),
        "dur": q.dur.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0),
        "paused": q.paused.unwrap_or(false),
        "muted": q.muted.unwrap_or(true),
        "state": q.state.as_deref().unwrap_or("playing"),
        "end": q.end.unwrap_or(0.0),
        "block": q.block.unwrap_or(0.0),
        "buf": q.buf.unwrap_or(0.0),
        "rate": q.rate.filter(|v| v.is_finite() && *v > 0.0).map(|v| v.clamp(0.5, 2.5)).unwrap_or(1.0),
    });

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let mut resp = if let Some(cb) = cb_opt {
        let bytes_owned = body;
        match tokio::task::spawn_blocking(move || cb.on_guide_video_frame(&meta, &bytes_owned))
            .await
        {
            Ok(Ok(val)) => json_response(StatusCode::OK, &val),
            Ok(Err(CoreError::InvalidArgument(msg))) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": msg}),
            ),
            Ok(Err(err)) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
            Err(err) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
        }
    } else {
        json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "unconfigured"}),
        )
    };
    attach_no_store_headers(&mut resp);
    resp
}

#[derive(Debug, Default, Deserialize)]
struct VideoFollowFrameQuery {
    #[serde(default)]
    tab_id: Option<u64>,
    #[serde(default)]
    browser_id: Option<String>,
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    manual_resume: Option<bool>,
    #[serde(default)]
    cut: Option<bool>,
    #[serde(default)]
    t: Option<f64>,
}

async fn handle_video_follow_frame(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    Query(q): Query<VideoFollowFrameQuery>,
    body: Bytes,
) -> Response {
    if is_map_tab_caller(&headers) {
        let mut resp = forbidden_no_cors_response();
        attach_no_store_headers(&mut resp);
        return resp;
    }
    if body.len() > VIDEO_FOLLOW_FRAME_MAX_BYTES {
        return json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &json!({"ok": false, "error": "frame_too_large"}),
        );
    }

    mark_client_poll(&inner);
    let browser_id = q
        .browser_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let meta = json!({
        "tab_id": q.tab_id.unwrap_or(0),
        "browser_id": browser_id,
        "paused": q.paused.unwrap_or(false),
        "manual_resume": q.manual_resume.unwrap_or(false),
        "cut": q.cut.unwrap_or(false),
        "t": q.t.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0),
    });

    let cb_opt = inner
        .callbacks
        .read()
        .expect("callbacks lock poisoned")
        .clone();

    let mut resp = if let Some(cb) = cb_opt {
        let bytes_owned = body;
        match tokio::task::spawn_blocking(move || cb.on_video_follow_frame(&meta, &bytes_owned))
            .await
        {
            Ok(Ok(val)) => json_response(StatusCode::OK, &val),
            Ok(Err(CoreError::InvalidArgument(msg))) => json_response(
                StatusCode::BAD_REQUEST,
                &json!({"ok": false, "error": msg}),
            ),
            Ok(Err(err)) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
            Err(err) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"ok": false, "error": err.to_string()}),
            ),
        }
    } else {
        json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({"ok": false, "error": "unconfigured"}),
        )
    };
    attach_no_store_headers(&mut resp);
    resp
}

#[derive(Debug, Default, Deserialize)]
struct VideoFollowWsQuery {
    browser_id: Option<String>,
}

const VF_WS_MAX_CLIENTS: usize = 8;
const VF_WS_MAX_MESSAGE_BYTES: usize = 16 * 1024;
const VF_WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const VF_WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const VF_WS_MAX_MSGS_PER_SEC: u32 = 60;

struct VfWsClientGuard {
    inner: Arc<SyncInner>,
    browser_id: String,
    connected: bool,
}

impl Drop for VfWsClientGuard {
    fn drop(&mut self) {
        self.inner.vf_ws_active.fetch_sub(1, Ordering::AcqRel);
        if self.connected
            && let Some(cb) = self
                .inner
                .callbacks
                .read()
                .expect("callbacks lock poisoned")
                .clone()
        {
            let bid = self.browser_id.clone();
            tokio::task::spawn_blocking(move || cb.on_video_follow_ws_disconnect(&bid));
        }
    }
}

async fn handle_video_follow_ws(
    State(inner): State<Arc<SyncInner>>,
    headers: HeaderMap,
    Query(q): Query<VideoFollowWsQuery>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if is_map_tab_caller(&headers) {
        let mut resp = forbidden_no_cors_response();
        attach_no_store_headers(&mut resp);
        return resp;
    }
    let Ok(upgrade) = ws else {
        let mut resp = json_response(
            StatusCode::UPGRADE_REQUIRED,
            &json!({"ok": false, "error": "websocket_upgrade_required"}),
        );
        resp.headers_mut()
            .insert(axum::http::header::UPGRADE, HeaderValue::from_static("websocket"));
        attach_no_store_headers(&mut resp);
        return resp;
    };

    // Cap concurrent WS slots cleanly without starvation.
    let prev = inner.vf_ws_active.fetch_add(1, Ordering::AcqRel);
    if prev >= VF_WS_MAX_CLIENTS {
        inner.vf_ws_active.fetch_sub(1, Ordering::AcqRel);
        let mut resp = json_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({"ok": false, "error": "too_many_ws_clients"}),
        );
        attach_no_store_headers(&mut resp);
        return resp;
    }

    let browser_id = q
        .browser_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| "ext".to_owned());

    // Construct guard BEFORE `on_upgrade` so an aborted upgrade still releases the slot cleanly.
    let guard = VfWsClientGuard {
        inner: Arc::clone(&inner),
        browser_id,
        connected: false,
    };
    upgrade
        .max_message_size(VF_WS_MAX_MESSAGE_BYTES)
        .max_frame_size(VF_WS_MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| serve_video_follow_ws(socket, guard))
}

async fn serve_video_follow_ws(mut socket: WebSocket, mut guard: VfWsClientGuard) {
    guard.connected = true;
    let inner = Arc::clone(&guard.inner);
    let browser_id = guard.browser_id.clone();
    let mut rx = inner.vf_ws_tx.subscribe();
    let _ = socket
        .send(WsMessage::Text(Utf8Bytes::from_static(
            r#"{"type":"VIDEO_FOLLOW_WS_READY"}"#,
        )))
        .await;

    let mut ping_iv = tokio::time::interval(VF_WS_PING_INTERVAL);
    ping_iv.tick().await;
    let mut last_activity = Instant::now();
    let mut rate_win_start = Instant::now();
    let mut rate_win_count: u32 = 0;

    loop {
        tokio::select! {
            _ = ping_iv.tick() => {
                if last_activity.elapsed() >= VF_WS_IDLE_TIMEOUT {
                    break;
                }
                if socket.send(WsMessage::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            cmd = rx.recv() => {
                match cmd {
                    Ok(txt) => {
                        if socket.send(WsMessage::Text(Utf8Bytes::from(txt))).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(WsMessage::Text(txt))) => {
                        last_activity = Instant::now();
                        if txt.len() > VF_WS_MAX_MESSAGE_BYTES {
                            continue;
                        }
                        if rate_win_start.elapsed() >= Duration::from_secs(1) {
                            rate_win_start = Instant::now();
                            rate_win_count = 0;
                        }
                        rate_win_count = rate_win_count.saturating_add(1);
                        if rate_win_count > VF_WS_MAX_MSGS_PER_SEC {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(txt.as_str()) {
                            mark_client_poll(&inner);
                            let cb_opt = inner
                                .callbacks
                                .read()
                                .expect("callbacks lock poisoned")
                                .clone();
                            if let Some(cb) = cb_opt {
                                // Fast non-blocking state update (microsecond Mutex + PostMessageW);
                                // avoids spawn_blocking pool exhaustion on bursty scrub traffic.
                                cb.on_video_follow_ws_message(&browser_id, &val);
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        last_activity = Instant::now();
                        if socket.send(WsMessage::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Pong(_))) => {
                        last_activity = Instant::now();
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(WsMessage::Binary(_))) => {}
                }
            }
        }
    }
}

struct WaiterGuard {
    inner: Arc<SyncInner>,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let (notify_drain, became_disconnected) = {
            let mut st = self
                .inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            st.active_waiters = st.active_waiters.saturating_sub(1);
            let drain = st.shutdown_requested && st.active_waiters == 0;
            let disconnected = !st.shutdown_requested
                && st.active_waiters == 0
                && st.last_map_tab_poll_ts.is_none();
            (drain, disconnected)
        };
        if notify_drain {
            self.inner.shutdown_drain_notify.notify_waiters();
        }
        if became_disconnected
            && let Some(cb) = self
                .inner
                .callbacks
                .read()
                .expect("callbacks lock poisoned")
                .clone()
        {
            let prov = self.inner.current_provider();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    cb.on_active_owner_change(None, &prov);
                });
            } else {
                cb.on_active_owner_change(None, &prov);
            }
        }
    }
}

async fn handle_poll(
    State(inner): State<Arc<SyncInner>>,
    Query(query): Query<PollQuery>,
) -> Response {
    mark_map_tab_poll(&inner);

    let since_seq: Option<i64> = query
        .since
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok());
    let want_batch = query
        .batch
        .as_deref()
        .is_some_and(|v| matches!(v.trim(), "1" | "true"));

    if let Some(since) = since_seq
        && since < 0
    {
        let (body, served_shutdown) = {
            let mut st = inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            if st.shutdown_requested {
                st.last_shutdown_poll_at = Some(Instant::now());
                (Bytes::from_static(br#"{"type":"SHUTDOWN"}"#), true)
            } else if let Some((pos_seq, pos_bytes)) = st.ephemeral_events.get("MINIMAP_POSITION") {
                (ephemeral_bytes_with_seq(pos_bytes, *pos_seq, st.event_seq), false)
            } else {
                (heartbeat_bytes(st.event_seq), false)
            }
        };
        if served_shutdown {
            inner.shutdown_drain_notify.notify_waiters();
        }
        return bytes_json_response(StatusCode::OK, body);
    }

    let timeout = inner.poll_timeout;
    let deadline = tokio::time::Instant::now() + timeout;
    const MAX_POLL_WAITERS: usize = 64;

    let mut legacy_start_seq: Option<u64> = None;

    loop {
        let notified = inner.poll_notify.notified();
        tokio::pin!(notified);

        enum PollStep {
            Respond(Bytes, bool),
            TooManyWaiters,
            Wait(WaiterGuard),
        }

        // Single lock acquisition: check shutdown/pending event, else register waiter
        // BEFORE releasing lock to guarantee zero lost wakeups.
        let step = {
            let mut st = inner
                .poll_state
                .lock()
                .expect("poll_state lock poisoned");
            let step = if st.shutdown_requested {
                st.last_shutdown_poll_at = Some(Instant::now());
                PollStep::Respond(Bytes::from_static(br#"{"type":"SHUTDOWN"}"#), true)
            } else if let Some(since) = since_seq {
                let since_u64 = since as u64;
                if since_u64 > st.event_seq {
                    // Server restarted with a lower monotonic counter: answer at once so the
                    // client resyncs instead of hanging until POLL_TIMEOUT_SECS.
                    PollStep::Respond(heartbeat_bytes(st.event_seq), false)
                } else {
                    let next = if want_batch {
                        st.drain_events_since(since_u64, MAX_POLL_BATCH_EVENTS)
                            .map(|(max_seq, events)| encode_batch_events_bytes(max_seq, &events))
                    } else {
                        st.next_event_since(since_u64)
                    };
                    if let Some(ev) = next {
                        PollStep::Respond(ev, false)
                    } else if st.active_waiters >= MAX_POLL_WAITERS {
                        PollStep::TooManyWaiters
                    } else {
                        st.active_waiters += 1;
                        notified.as_mut().enable();
                        PollStep::Wait(WaiterGuard {
                            inner: Arc::clone(&inner),
                        })
                    }
                }
            } else if let Some((_, ev)) = st.event_queue.pop_front() {
                PollStep::Respond(ev, false)
            } else if let Some(start_seq) = legacy_start_seq
                && st.event_seq > start_seq
                && let Some(ev) = st.next_event_since(start_seq)
            {
                PollStep::Respond(ev, false)
            } else {
                if legacy_start_seq.is_none() {
                    legacy_start_seq = Some(st.event_seq);
                }
                if st.active_waiters >= MAX_POLL_WAITERS {
                    PollStep::TooManyWaiters
                } else {
                    st.active_waiters += 1;
                    notified.as_mut().enable();
                    PollStep::Wait(WaiterGuard {
                        inner: Arc::clone(&inner),
                    })
                }
            };
            if matches!(step, PollStep::Respond(_, false)) && st.last_map_tab_poll_ts.is_some() {
                let now = Instant::now();
                st.last_client_poll_ts = Some(now);
                st.last_map_tab_poll_ts = Some(now);
            }
            step
        };

        let _guard = match step {
            PollStep::Respond(body, served_shutdown) => {
                if served_shutdown {
                    inner.shutdown_drain_notify.notify_waiters();
                }
                return bytes_json_response(StatusCode::OK, body);
            }
            PollStep::TooManyWaiters => {
                return bytes_json_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    Bytes::from_static(br#"{"ok":false,"error":"Too many active poll waiters"}"#),
                );
            }
            PollStep::Wait(guard) => guard,
        };

        let sleep = tokio::time::sleep_until(deadline);
        tokio::select! {
            _ = &mut notified => {
                // Loop back and inspect poll_state (drops _guard first)
            }
            _ = sleep => {
                drop(_guard);
                let (shutting_down, current_seq) = {
                    let mut st = inner
                        .poll_state
                        .lock()
                        .expect("poll_state lock poisoned");
                    if st.shutdown_requested {
                        st.last_shutdown_poll_at = Some(Instant::now());
                        (true, st.event_seq)
                    } else {
                        if st.last_map_tab_poll_ts.is_some() {
                            let now = Instant::now();
                            st.last_client_poll_ts = Some(now);
                            st.last_map_tab_poll_ts = Some(now);
                        }
                        (false, st.event_seq)
                    }
                };
                if shutting_down {
                    inner.shutdown_drain_notify.notify_waiters();
                    return bytes_json_response(
                        StatusCode::OK,
                        Bytes::from_static(br#"{"type":"SHUTDOWN"}"#),
                    );
                }
                return bytes_json_response(StatusCode::OK, heartbeat_bytes(current_seq));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit & Localhost Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn make_temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("gh_net_sync_{label}_{}_{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        p
    }

    fn assert_cors_pna(headers: &reqwest::header::HeaderMap) {
        assert_eq!(headers.get("vary").and_then(|v| v.to_str().ok()), Some("Origin"));
        assert!(headers.get("access-control-allow-origin").is_none());
        assert!(headers.get("access-control-allow-private-network").is_none());
        assert_eq!(
            headers.get("connection").and_then(|v| v.to_str().ok()),
            Some("close")
        );
    }

    fn assert_cors_pna_for_origin(
        headers: &reqwest::header::HeaderMap,
        expected_origin: &str,
        expected_methods: &str,
    ) {
        assert_eq!(
            headers
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(expected_origin)
        );
        assert_eq!(
            headers
                .get("access-control-allow-methods")
                .and_then(|v| v.to_str().ok()),
            Some(expected_methods)
        );
        let expected_acah = if expected_methods == "GET, POST, OPTIONS" {
            "Content-Type, Accept, X-GH-Firefox-Token, X-GH-Caller-Tier"
        } else {
            "Content-Type, Accept"
        };
        assert_eq!(
            headers
                .get("access-control-allow-headers")
                .and_then(|v| v.to_str().ok()),
            Some(expected_acah)
        );
        assert_eq!(
            headers
                .get("access-control-allow-private-network")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        assert_eq!(headers.get("vary").and_then(|v| v.to_str().ok()), Some("Origin"));
        assert_eq!(
            headers.get("connection").and_then(|v| v.to_str().ok()),
            Some("close")
        );
    }

    /// A server that listens on loopback only, on free ports, with a loopback LAN Companion
    /// (see `crate::assert_test_listener`).
    fn loopback_test_config() -> SyncServerConfig {
        SyncServerConfig {
            port: 0,
            // `/lan_companion start` takes its port from the app config.
            config: AppConfig {
                lan_companion_port: 0,
                ..Default::default()
            },
            lan_companion: Some(Arc::new(LanCompanionServer::new(LanCompanionConfig {
                host: "127.0.0.1".to_owned(),
                port: 0,
                advertised_host: Some("127.0.0.1".to_owned()),
                ..Default::default()
            }))),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn calibrate_provider_and_multi_provider_switch_clears_stale_lock() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(120),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. /calibrate_provider returns verified seed transform for appsample (including Inazuma & Easybreeze zones)
        let cal_resp = cli
            .post(format!("{base}/calibrate_provider"))
            .json(&json!({"provider": "appsample", "map_id": 2, "anchors": []}))
            .send()
            .await
            .expect("calibrate_provider");
        assert_eq!(cal_resp.status(), StatusCode::OK);
        let cal_json: Value = cal_resp.json().await.expect("cal json");
        assert_eq!(cal_json["ok"], true);
        assert_eq!(cal_json["provider"], "appsample");
        assert_eq!(cal_json["transform"]["zones"].as_array().map(Vec::len), Some(2));

        // 2. Lock a pin on HoYoLAB, then switch active tab to Kongying -> stale lock is cleared
        assert_eq!(srv.active_provider(), "hoyolab");
        let lock_resp = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({
                "action": "lock_target",
                "pin": {"id": "1001", "name": "HoYo Pin", "lat": 10.0, "lng": 20.0, "map_id": 2}
            }))
            .send()
            .await
            .expect("lock_target");
        assert_eq!(lock_resp.status(), StatusCode::OK);

        let ky_resp = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "tab_ky",
                "provider_id": "kongying",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 2,
                "pins": [{"id": "kongying:560", "name": "普通宝箱", "lat": 12.0, "lng": 22.0, "map_id": 2}]
            }))
            .send()
            .await
            .expect("ky nearby_pins");
        assert_eq!(ky_resp.status(), StatusCode::OK);
        assert_eq!(srv.active_provider(), "kongying");

        srv.stop().await;
    }

    #[tokio::test]
    async fn all_28_paths_cors_pna_and_boundaries() {
        let tmp = make_temp_dir("routes");
        let cfg_path = tmp.join("config.json");
        let diag_dir = tmp.join("diagnostics");
        let valid_bundle = diag_dir.join("diag_20261122_010203");
        std::fs::create_dir_all(&valid_bundle).expect("bundle dir");
        std::fs::write(valid_bundle.join("03_report.json"), r#"{"ok":true}"#).expect("report");

        let lan_probe = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("lan probe");
        let lan_port = lan_probe.local_addr().expect("lan probe addr").port();
        drop(lan_probe);

        let app_cfg = AppConfig {
            lan_companion_port: lan_port,
            ..Default::default()
        };
        let lan = Arc::new(LanCompanionServer::new(LanCompanionConfig {
            host: "127.0.0.1".to_owned(),
            port: lan_port,
            advertised_host: Some("127.0.0.1".to_owned()),
            ..Default::default()
        }));

        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(120),
            config: app_cfg,
            config_path: Some(cfg_path.clone()),
            diagnostics_dir: Some(diag_dir),
            lan_companion: Some(lan),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        assert_ne!(port, 0);
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. OPTIONS preflight -> 204 Content-Length: 0
        for route in ["/status", "/poll", "/cross_map_export", "/shutdown"] {
            let resp = cli
                .request(reqwest::Method::OPTIONS, format!("{base}{route}"))
                .send()
                .await
                .expect("options");
            assert_eq!(resp.status(), 204);
            assert_cors_pna(resp.headers());
            assert_eq!(
                resp.headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok()),
                Some("0")
            );
            assert!(resp.bytes().await.expect("body").is_empty());
        }

        // 2. 404 still has CORS/PNA + Connection: close
        let r_404 = cli.get(format!("{base}/no_such_route")).send().await.expect("404");
        assert_eq!(r_404.status(), 404);
        assert_cors_pna(r_404.headers());

        // 3. /shutdown rejects GET/PUT/DELETE with 403 (never 405)
        for m in [
            reqwest::Method::GET,
            reqwest::Method::PUT,
            reqwest::Method::DELETE,
        ] {
            let r_shut = cli
                .request(m, format!("{base}/shutdown"))
                .send()
                .await
                .expect("shut reject");
            assert_eq!(r_shut.status(), 403);
            assert_cors_pna(r_shut.headers());
            let j: Value = r_shut.json().await.expect("json");
            assert_eq!(j, json!({"ok": false, "error": "Forbidden"}));
        }

        // 4. /status returns all 56 keys (including Radar, nav_unlock, nav_guide_next, and route_prev/next keys)
        let r_st = cli.get(format!("{base}/status")).send().await.expect("status");
        assert_eq!(r_st.status(), 200);
        assert_cors_pna(r_st.headers());
        let st_json: Value = r_st.json().await.expect("status json");
        assert_eq!(st_json.as_object().expect("obj").len(), 56);
        assert_eq!(st_json["hotkey_nav_guide_next"], "alt+n");
        assert_eq!(st_json["version"], gh_core::APP_VERSION);
        assert_eq!(st_json["script_version"], gh_core::SCRIPT_VERSION);
        assert_eq!(st_json["radar_enabled"], false);
        assert_eq!(st_json["hotkey_radar_toggle"], "alt+`");
        assert_eq!(st_json["hotkey_nav_unlock"], "alt+f2");
        assert_eq!(st_json["hotkey_route_prev"], "alt+f5");
        assert_eq!(st_json["hotkey_route_next"], "alt+f6");

        let r_radar = cli
            .post(format!("{base}/set_radar"))
            .json(&json!({"enabled": true, "radar_zoom": -0.35, "radar_opacity": 0.9}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_radar["ok"], true);
        assert_eq!(r_radar["radar_enabled"], true);

        // 5. Toggles & /set_hotkey + /set_hotkeys alias + query fallback
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .json(&json!({"active": false}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"ok": true, "engine_active": false})
        );
        assert_eq!(
            cli.post(format!("{base}/set_auto_sync"))
                .json(&json!({"auto_sync_m": false}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"ok": true, "auto_sync_m": false})
        );
        assert_eq!(
            cli.post(format!("{base}/set_single_monitor"))
                .json(&json!({"single_monitor_mode": true}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"ok": true, "single_monitor_mode": true})
        );
        assert_eq!(
            cli.post(format!("{base}/set_minimap_tracking"))
                .json(&json!({"enabled": false}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"ok": true, "enabled": false, "minimap_tracking": false})
        );

        let r_hk = cli
            .post(format!("{base}/set_hotkey"))
            .json(&json!({"action": "debug", "hotkey": "alt+f10"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_hk["results"]["debug"]["ok"], true);
        assert_eq!(r_hk["results"]["debug"]["hotkey"], "alt+f10");

        let r_hks = cli
            .post(format!("{base}/set_hotkeys"))
            .json(&json!({"hotkey_nav_mark": "alt+f8", "hotkey_nav_toggle": "alt+y"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_hks["results"]["nav_mark"]["ok"], true);
        assert_eq!(r_hks["results"]["nav_toggle"]["ok"], true);

        let r_hk_get = cli
            .get(format!("{base}/set_hotkey?action=switch&hotkey=alt%2Bp"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_hk_get.status(), 403);

        let r_hk_post = cli
            .post(format!("{base}/set_hotkey"))
            .json(&json!({"action": "switch", "hotkey": "alt+p"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_hk_post["results"]["switch"]["hotkey"], "alt+p");

        // 6. /set_language, /set_audio, /set_nav_hud custom_pos [0.0, 0.98] clamp
        assert_eq!(
            cli.post(format!("{base}/set_language"))
                .json(&json!({"language": "fr"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            cli.post(format!("{base}/set_language"))
                .json(&json!({"language": "vi"}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"ok": true, "language": "vi", "resolved": "vi"})
        );
        assert_eq!(
            cli.post(format!("{base}/set_audio"))
                .json(&json!({"audio_enabled": false, "audio_volume": 999}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["audio_volume"],
            100
        );
        let r_hud_clamp = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"custom_pos": [9.5, -1.0], "edit_mode": "toggle"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_hud_clamp["custom_pos"], json!([0.98, 0.0]));
        assert_eq!(r_hud_clamp["edit_mode"], true);
        let r_hud_bad = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"custom_pos": "bad"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(r_hud_bad["custom_pos"].is_null());
        let r_ov = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"mmap_overlay_mode": "minimal"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_ov["mmap_overlay_mode"], "minimal");
        let _ = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"mmap_overlay_mode": "full"}))
            .send()
            .await
            .unwrap();
        let r_gv = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"nav_hud_guide_video_enabled": true}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_gv["guide_video_enabled"], true);
        assert_eq!(r_gv["nav_hud_guide_video_enabled"], true);
        let gv_poll = cli
            .get(format!("{base}/poll?since=0&batch=1"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let gv_ev = gv_poll["events"]
            .as_array()
            .and_then(|evs| {
                evs.iter().rev().find(|e| {
                    e["type"] == "NAV_HUD_UPDATED"
                        && e["nav_hud_guide_video_enabled"].is_boolean()
                })
            })
            .cloned()
            .expect("NAV_HUD_UPDATED broadcast must include nav_hud_guide_video_enabled");
        assert_eq!(gv_ev["guide_video_enabled"], true);
        assert_eq!(gv_ev["nav_hud_guide_video_enabled"], true);
        let _ = cli
            .post(format!("{base}/set_nav_hud"))
            .json(&json!({"nav_hud_guide_video_enabled": false}))
            .send()
            .await
            .unwrap();

        // 7. /report_state (malformed -> 200 {}) + /browser_state
        assert_eq!(
            cli.post(format!("{base}/report_state"))
                .body("{not_json")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({})
        );
        cli.post(format!("{base}/report_state"))
            .json(&json!({"zoom": 1.5}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            cli.get(format!("{base}/browser_state"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["zoom"],
            1.5
        );

        // 8. /save_diagnostic_note traversal 400, missing 404, valid 200
        for bad in ["../bad", "diag_a/b", "diag_a\\b", "foo", ""] {
            let r = cli
                .post(format!("{base}/save_diagnostic_note"))
                .json(&json!({"folder_name": bad, "note": "x"}))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "bad={bad}");
        }
        let r_missing = cli
            .post(format!("{base}/save_diagnostic_note"))
            .json(&json!({"folder_name": "diag_999999", "note": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_missing.status(), 404);
        assert_eq!(
            r_missing.json::<Value>().await.unwrap()["not_found"],
            true
        );
        let r_note_ok = cli
            .post(format!("{base}/save_diagnostic_note"))
            .json(&json!({"folder_name": "diag_20261122_010203", "note": "Ghi chú tiếng Việt"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_note_ok.status(), 200);
        assert_eq!(
            std::fs::read_to_string(valid_bundle.join("05_user_note.txt")).unwrap(),
            "Ghi chú tiếng Việt\n"
        );

        // 9. /check_hotkey_conflicts, /remap_external_hotkey, /restore_external_hotkey, /trigger_diagnostic, /launch_borderless
        assert_eq!(
            cli.post(format!("{base}/check_hotkey_conflicts"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.post(format!("{base}/remap_external_hotkey"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            cli.post(format!("{base}/restore_external_hotkey"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            cli.post(format!("{base}/trigger_diagnostic"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.post(format!("{base}/launch_borderless"))
                .json(&json!({"dry_run": true}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["launched"],
            false
        );
        assert_eq!(
            cli.post(format!("{base}/quick_switch"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["target"],
            "none"
        );

        // 10. /nearby_pins, /nav_command, /plan_tsp_route, /action_feedback dedup & NAV_MARK rollback
        let pins = json!([
            {"id": "p1", "name": "Pin 1", "lat": 10.0, "lng": 20.0, "map_id": 2},
            {"id": "p2", "name": "Pin 2", "lat": 50.0, "lng": 60.0, "map_id": 2}
        ]);
        assert_eq!(
            cli.post(format!("{base}/nearby_pins"))
                .json(&json!({"map_id": 2, "pins": pins}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["count"],
            2
        );
        assert_eq!(
            cli.post(format!("{base}/nav_command"))
                .json(&json!({"action": "bogus"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let r_mark = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "mark", "pin_id": "p1"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_mark["summary"]["collected"], 1);

        let fb1 = cli
            .post(format!("{base}/action_feedback"))
            .json(&json!({"event_type": "NAV_MARK", "status": "error", "seq": 9001, "action": "mark", "pin_id": "p1"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(fb1["deduped"], false);
        let fb2 = cli
            .post(format!("{base}/action_feedback"))
            .json(&json!({"event_type": "NAV_MARK", "status": "error", "seq": 9001, "action": "mark", "pin_id": "p1"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(fb2["deduped"], true);

        let r_ref = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "refresh"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_ref["summary"]["collected"], 0);

        let r_tsp = cli
            .post(format!("{base}/plan_tsp_route"))
            .json(&json!({"map_id": 2, "start_pos": [0.0, 0.0], "pins": pins}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_tsp["ok"], true);
        assert_eq!(r_tsp["ordered_pins"].as_array().unwrap().len(), 2);

        // 10b. /route REST lifecycle (load -> GET -> section switch -> export -> clear + ROUTE_UPDATED event)
        let hb0: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let seq_before_route = hb0["_seq"].as_u64().unwrap();

        let sample_route = json!({
            "action": "load",
            "format": "genshin-helper-route",
            "version": 1,
            "title": "Test Route",
            "map_id": 2,
            "sections": [
                {
                    "index": 0,
                    "name": "S1",
                    "color": "#38bdf8",
                    "stops": [
                        {"id": "rs1", "kind": "collectible", "lat": 100.0, "lng": 200.0}
                    ],
                    "edges": []
                },
                {
                    "index": 1,
                    "name": "S2",
                    "color": "#4ade80",
                    "stops": [
                        {"id": "rs2", "kind": "collectible", "lat": 300.0, "lng": 400.0}
                    ],
                    "edges": []
                }
            ]
        });
        let r_route_load = cli
            .post(format!("{base}/route"))
            .json(&sample_route)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_route_load["ok"], true);
        assert_eq!(r_route_load["active"], true);
        assert_eq!(r_route_load["section_count"], 2);
        assert_eq!(r_route_load["active_section"], 0);

        let r_route_get = cli
            .get(format!("{base}/route"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_route_get["active"], true);
        assert_eq!(r_route_get["title"], "Test Route");

        let r_route_sec = cli
            .post(format!("{base}/route"))
            .json(&json!({"action": "section", "section_index": 1}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_route_sec["active_section"], 1);

        let r_route_exp = cli
            .post(format!("{base}/route"))
            .json(&json!({"action": "export"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_route_exp["doc"]["sections"].as_array().unwrap().len(), 2);

        let r_route_clr = cli
            .post(format!("{base}/route"))
            .json(&json!({"action": "clear"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_route_clr["active"], false);

        // Verify ROUTE_UPDATED appeared in durable event stream after seq_before_route
        let poll_route = cli
            .get(format!("{base}/poll?since={seq_before_route}"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(poll_route["type"], "ROUTE_UPDATED");

        // 11. /lan_companion supports status|start|stop|rotate|rotate_pin|toggle (400 on invalid)
        assert_eq!(
            cli.post(format!("{base}/lan_companion"))
                .json(&json!({"action": "bad"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let mut r_tog = cli
            .post(format!("{base}/lan_companion"))
            .json(&json!({"action": "toggle"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_tog["ok"], true);
        assert_eq!(r_tog["running"], true);
        assert_eq!(r_tog["bind_host"], "127.0.0.1");
        let old_pin = r_tog["pin"].as_str().unwrap().to_owned();
        let r_rot = cli
            .post(format!("{base}/lan_companion"))
            .json(&json!({"action": "rotate"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_rot["ok"], true);
        assert_ne!(r_rot["pin"].as_str().unwrap(), old_pin);
        r_tog = cli
            .post(format!("{base}/lan_companion"))
            .json(&json!({"action": "stop"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(r_tog["running"], false);

        // 12. >2.5 MiB /cross_map_export succeeds (DefaultBodyLimit = 32 MiB)
        let mut big_points = Vec::with_capacity(20_000);
        for i in 0..20_000 {
            big_points.push(json!({
                "id": i + 1,
                "label_id": 16,
                "x_pos": (i as f64) * 0.5,
                "y_pos": (i as f64) * -0.25,
                "name": "Common Chest Large Payload Entry Padding Text 1234567890"
            }));
        }
        let big_body = serde_json::to_vec(&json!({
            "target_format": "canonical",
            "map_id": 2,
            "point_list": {"data": {"point_list": big_points}},
        }))
        .unwrap();
        assert!(big_body.len() > 2 * 1024 * 1024);
        let r_big = cli
            .post(format!("{base}/cross_map_export"))
            .header("Content-Type", "application/json")
            .body(big_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r_big.status(), 200);
        let j_big: Value = r_big.json().await.unwrap();
        assert_eq!(j_big["ok"], true);
        assert_eq!(j_big["report"]["total_source_pins"], 20_000);

        // Config persisted
        assert!(cfg_path.is_file());

        srv.stop().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn lossless_multitab_poll_ephemeral_coalesce_and_shutdown_wakeup() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(500),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // since=-1 returns instant HEARTBEAT even while other pollers wait
        let hb: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb["type"], "HEARTBEAT");
        let seq0 = hb["_seq"].as_u64().unwrap();

        // Spawn 2 concurrent pollers at seq0
        let cli1 = cli.clone();
        let cli2 = cli.clone();
        let u1 = format!("{base}/poll?since={seq0}");
        let u2 = format!("{base}/poll?since={seq0}");
        let f1 = tokio::spawn(async move { cli1.get(u1).send().await.unwrap().json::<Value>().await.unwrap() });
        let f2 = tokio::spawn(async move { cli2.get(u2).send().await.unwrap().json::<Value>().await.unwrap() });

        let wait_dl = Instant::now() + Duration::from_secs(15);
        while srv.active_poll_waiters() < 2 {
            assert!(Instant::now() < wait_dl, "timed out waiting for 2 pollers to park");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // since=-1 still returns immediately
        let hb_fast: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb_fast["type"], "HEARTBEAT");

        // Trigger sync -> wakes both pollers with identical _seq and updates last_sync
        cli.post(format!("{base}/trigger_sync"))
            .json(&json!({
                "map_id": 2,
                "map_name": "Teyvat",
                "area_name": "Mondstadt",
                "lat": 100.0,
                "lng": -200.0,
                "has_world_coords": true,
            }))
            .send()
            .await
            .unwrap();

        let ev1 = f1.await.unwrap();
        let ev2 = f2.await.unwrap();
        assert_eq!(ev1["type"], "SYNC_POSITION_ONLY");
        assert_eq!(ev1["_seq"], ev2["_seq"]);
        let sync_seq = ev1["_seq"].as_u64().unwrap();

        // Sequential 3rd tab catching up from seq0 gets identical event
        let ev3: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev3["_seq"], sync_seq);

        // Check /status.last_sync updated
        let st: Value = cli.get(format!("{base}/status")).send().await.unwrap().json().await.unwrap();
        assert_eq!(st["last_sync"]["area_name"], "Mondstadt");

        // Ephemeral MINIMAP_POSITION never evicts durable events from _event_log
        let seq_before_eph = srv.latest_seq();
        for i in 0..200 {
            srv.broadcast_ephemeral(json!({"type": "MINIMAP_POSITION", "idx": i}));
        }
        // Durable SYNC_POSITION_ONLY at sync_seq is still reachable via seq0!
        let ev_durable: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_durable["_seq"], sync_seq);
        // Only latest ephemeral (idx=199) exists after seq_before_eph
        let ev_eph: Value = cli
            .get(format!("{base}/poll?since={seq_before_eph}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_eph["type"], "MINIMAP_POSITION");
        assert_eq!(ev_eph["idx"], 199);

        // Timeout returns HEARTBEAT
        let cur_seq = srv.latest_seq();
        let hb_to: Value = cli
            .get(format!("{base}/poll?since={cur_seq}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb_to["type"], "HEARTBEAT");

        // Legacy cursorless /poll pops _event_queue (first the coalesced MINIMAP_POSITION, then AUTO_SYNC_UPDATED)
        srv.broadcast(json!({"type": "AUTO_SYNC_UPDATED", "auto_sync_m": true}), false, false);
        let ev_leg_eph: Value = cli
            .get(format!("{base}/poll?since=not_an_int"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_leg_eph["type"], "MINIMAP_POSITION");
        assert_eq!(ev_leg_eph["idx"], 199);

        let ev_leg: Value = cli
            .get(format!("{base}/poll?since=not_an_int"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_leg["type"], "AUTO_SYNC_UPDATED");

        // Batch poll: single event unwraps cleanly; multiple durable + ephemeral events sort by _seq
        let batch_base = srv.latest_seq();
        let single_seq = srv.broadcast(json!({"type": "AUTO_SYNC_UPDATED", "step": 1}), false, false);
        let single_res: Value = cli
            .get(format!("{base}/poll?since={batch_base}&batch=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(single_res["type"], "AUTO_SYNC_UPDATED");
        assert_eq!(single_res["_seq"], single_seq);

        let d1 = srv.broadcast(json!({"type": "AUTO_SYNC_UPDATED", "step": 2}), false, false);
        let e1 = srv.broadcast_ephemeral(json!({"type": "MINIMAP_POSITION", "idx": 777}));
        let d2 = srv.broadcast(json!({"type": "AUTO_SYNC_UPDATED", "step": 3}), false, false);
        let batch_res: Value = cli
            .get(format!("{base}/poll?since={single_seq}&batch=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(batch_res["type"], "BATCH");
        assert_eq!(batch_res["_seq"], d2);
        let evs = batch_res["events"].as_array().expect("BATCH events array");
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[0]["_seq"], d1);
        assert_eq!(evs[1]["_seq"], e1);
        assert_eq!(evs[1]["type"], "MINIMAP_POSITION");
        assert_eq!(evs[2]["_seq"], d2);
        let after_batch: Value = cli
            .get(format!("{base}/poll?since={d2}&batch=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after_batch["type"], "HEARTBEAT");

        // feedback_handled=true pre-seeds _feedback_seen dedup
        let bseq = srv.broadcast(json!({"type": "NAV_MARK_PIN", "pin_id": "101"}), true, false);
        let fb_pre: Value = cli
            .post(format!("{base}/action_feedback"))
            .json(&json!({"event_type": "NAV_MARK", "status": "marked", "seq": bseq}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fb_pre["deduped"], true);

        // /shutdown wakes waiting pollers with SHUTDOWN
        let wait_seq = srv.latest_seq();
        let cli_w = cli.clone();
        let u_w = format!("{base}/poll?since={wait_seq}");
        let fw = tokio::spawn(async move { cli_w.get(u_w).send().await.unwrap().json::<Value>().await.unwrap() });
        let shut_dl = Instant::now() + Duration::from_secs(15);
        while srv.active_poll_waiters() < 1 {
            assert!(Instant::now() < shut_dl, "timed out waiting for shutdown poller to park");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let r_shut = cli
            .post(format!("{base}/shutdown"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_shut.status(), 200);
        let ev_shut = fw.await.unwrap();
        assert_eq!(ev_shut["type"], "SHUTDOWN");
    }

    #[tokio::test]
    async fn shutdown_uninstall_extension_requires_non_browser_loopback_and_notifies_poll() {
        let cli = reqwest::Client::new();

        // 1. Native loopback caller (no Origin header) triggers UNINSTALL_EXTENSION before SHUTDOWN.
        let srv1 = SyncServer::new(SyncServerConfig {
            port: 0,
            ..Default::default()
        });
        let port1 = srv1.start().await.expect("start srv1");
        let base1 = format!("http://127.0.0.1:{port1}");
        let wait_seq1 = srv1.latest_seq();
        let cli_w1 = cli.clone();
        let u_w1 = format!("{base1}/poll?since={wait_seq1}");
        let fw1 = tokio::spawn(async move {
            cli_w1.get(u_w1).send().await.unwrap().json::<Value>().await.unwrap()
        });
        let dl1 = Instant::now() + Duration::from_secs(15);
        while srv1.active_poll_waiters() < 1 {
            assert!(Instant::now() < dl1, "timed out waiting for srv1 poller to park");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let resp1: Value = cli
            .post(format!("{base1}/shutdown"))
            .json(&json!({"uninstall_extension": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp1["ok"], true);
        assert_eq!(resp1["uninstall_extension_sent"], true);
        assert!(srv1.should_skip_exit_update());
        let ev1 = fw1.await.unwrap();
        assert_eq!(ev1["type"], "UNINSTALL_EXTENSION");

        // 2. Disallowed web Origin is rejected outright with 403; allowlisted extension Origin can
        //    shut down the server via POST /shutdown, yet STILL cannot trigger UNINSTALL_EXTENSION
        //    or skip_exit_update (native loopback without Origin only).
        let srv2 = SyncServer::new(SyncServerConfig {
            port: 0,
            ..Default::default()
        });
        let port2 = srv2.start().await.expect("start srv2");
        let base2 = format!("http://127.0.0.1:{port2}");
        let wait_seq2 = srv2.latest_seq();
        let cli_w2 = cli.clone();
        let u_w2 = format!("{base2}/poll?since={wait_seq2}");
        let fw2 = tokio::spawn(async move {
            cli_w2.get(u_w2).send().await.unwrap().json::<Value>().await.unwrap()
        });
        let dl2 = Instant::now() + Duration::from_secs(15);
        while srv2.active_poll_waiters() < 1 {
            assert!(Instant::now() < dl2, "timed out waiting for srv2 poller to park");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let resp_evil = cli
            .post(format!("{base2}/shutdown"))
            .header("Origin", "https://evil.example")
            .json(&json!({"uninstall_extension": true, "skip_exit_update": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp_evil.status(), StatusCode::FORBIDDEN);
        assert!(!srv2.should_skip_exit_update());

        let resp2: Value = cli
            .post(format!("{base2}/shutdown"))
            .header(
                "Origin",
                format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID),
            )
            .json(&json!({"uninstall_extension": true, "skip_exit_update": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp2["ok"], true);
        assert!(resp2.get("uninstall_extension_sent").is_none());
        assert!(!srv2.should_skip_exit_update());
        let ev2 = fw2.await.unwrap();
        assert_eq!(ev2["type"], "SHUTDOWN");
    }

    struct MockQuickSwitchCb;
    impl ServerCallbacks for MockQuickSwitchCb {
        fn get_status_overrides(&self) -> Value {
            json!({"monitor_count": 2})
        }
        fn on_engine_state_change(&self, active: bool) -> CoreResult<bool> {
            Ok(active)
        }
        fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_action_feedback(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(Value::Bool(true))
        }
        fn on_quick_switch(&self) -> CoreResult<String> {
            Ok("browser".to_owned())
        }
        fn on_shutdown(&self) {}
        fn on_set_hotkeys(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_language(&self, lang: &str) -> CoreResult<Value> {
            Ok(json!({"language": lang, "resolved": lang}))
        }
        fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_set_nav_hud(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"enabled": true, "position": "under_minimap"}))
        }
        fn on_set_audio(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"audio_enabled": true, "audio_volume": 50}))
        }
        fn on_nearby_pins(&self, _payload: &Value) -> CoreResult<usize> {
            Ok(0)
        }
        fn on_nav_command(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": true}))
        }
        fn on_plan_tsp_route(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ordered_pins": [], "legs": [], "teleport_hints": []}))
        }
        fn on_lan_companion(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": true, "running": false}))
        }
        fn on_launch_borderless(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": false, "launched": false, "message": "mock"}))
        }
        fn on_cross_map_export(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": true, "format": "canonical", "payload": {}, "report": {}}))
        }
    }

    #[tokio::test]
    async fn quick_switch_to_browser_emits_focus_map_tab_and_status_overrides_apply() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(200),
            callbacks: Some(Arc::new(MockQuickSwitchCb)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let st: Value = cli.get(format!("{base}/status")).send().await.unwrap().json().await.unwrap();
        assert_eq!(st["monitor_count"], 2);

        let seq0 = srv.latest_seq();
        let qs: Value = cli
            .post(format!("{base}/quick_switch"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(qs, json!({"ok": true, "target": "browser"}));

        let ev: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev["type"], "FOCUS_MAP_TAB");

        srv.stop().await;
    }

    #[test]
    fn tab_visibility_ttl_expires_stale_visible_reports() {
        let now = Instant::now();
        let mut tabs = HashMap::new();
        assert!(!any_tab_visible_at(&tabs, now, TAB_VISIBLE_TTL_SECS));
        tabs.insert("hidden".to_owned(), TabVisibility { visible: false, ts: now });
        assert!(!any_tab_visible_at(&tabs, now, TAB_VISIBLE_TTL_SECS));
        tabs.insert("fresh".to_owned(), TabVisibility { visible: true, ts: now });
        assert!(any_tab_visible_at(&tabs, now, TAB_VISIBLE_TTL_SECS));
        let later = now + Duration::from_secs_f64(TAB_VISIBLE_TTL_SECS + 1.0);
        assert!(
            !any_tab_visible_at(&tabs, later, TAB_VISIBLE_TTL_SECS),
            "a tab that stopped reporting must not keep feedback on the web"
        );
    }

    #[tokio::test]
    async fn tab_visibility_endpoint_tracks_each_tab_independently() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(120),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let post = |body: Value| {
            let cli = cli.clone();
            let url = format!("{base}/tab_visibility");
            async move {
                let resp = cli.post(url).json(&body).send().await.expect("post");
                let status = resp.status();
                (status, resp.json::<Value>().await.expect("json"))
            }
        };

        assert!(!srv.any_map_tab_visible());
        let (st, _) = post(json!({"visible": true})).await;
        assert_eq!(st, 400, "tab_id is required");

        let (st, body) = post(json!({"tab_id": "a", "visible": true})).await;
        assert_eq!(st, 200);
        assert_eq!(body["any_visible"], true);
        assert!(srv.any_map_tab_visible());

        let (_, body) = post(json!({"tab_id": "b", "visible": false})).await;
        assert_eq!(body["any_visible"], true, "tab a is still visible");

        let (_, body) = post(json!({"tab_id": "a", "visible": false})).await;
        assert_eq!(body["any_visible"], false);
        assert!(!srv.any_map_tab_visible());

        srv.stop().await;
    }

    #[tokio::test]
    async fn port_takeover_on_addr_in_use_succeeds() {
        // Reserve a free ephemeral port, then drop listener to get a free port number
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("probe");
        let shared_port = probe.local_addr().unwrap().port();
        drop(probe);

        let srv_a = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: shared_port,
            poll_timeout: Duration::from_millis(200),
            ..Default::default()
        });
        assert_eq!(srv_a.start().await.expect("start A"), shared_port);

        let srv_b = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: shared_port,
            poll_timeout: Duration::from_millis(200),
            ..Default::default()
        });
        assert_eq!(srv_b.start().await.expect("takeover B"), shared_port);

        let st: Value = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{shared_port}/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["status"], "connected");

        srv_b.stop().await;
    }

    fn parse_raw_http_response(raw: &[u8]) -> (u16, HashMap<String, String>, Vec<u8>) {
        let split_pos = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("raw HTTP response header terminator");
        let head_str = std::str::from_utf8(&raw[..split_pos]).expect("utf8 headers");
        let mut lines = head_str.split("\r\n");
        let status_line = lines.next().expect("status line");
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("status code");
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        (code, headers, raw[split_pos + 4..].to_vec())
    }

    fn assert_raw_cors_pna(headers: &HashMap<String, String>) {
        assert_eq!(headers.get("vary").map(String::as_str), Some("Origin"));
        assert!(!headers.contains_key("access-control-allow-origin"));
        assert!(!headers.contains_key("access-control-allow-private-network"));
        assert_eq!(headers.get("connection").map(String::as_str), Some("close"));
    }

    #[tokio::test]
    async fn options_prelistener_handles_fragmented_delayed_options_and_fragmented_get_post() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(200),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");

        // (a) Fragmented TCP OPTIONS: "OPT" + flush + 5ms + "IONS /status..."
        {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect frag options");
            stream.set_nodelay(true).expect("nodelay");
            stream.write_all(b"OPT").await.expect("write OPT");
            stream.flush().await.expect("flush OPT");
            tokio::time::sleep(Duration::from_millis(5)).await;
            stream
                .write_all(b"IONS /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .expect("write rest options");
            stream.flush().await.expect("flush rest options");

            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read frag options");
            let (code, headers, body) = parse_raw_http_response(&raw);
            assert_eq!(code, 204);
            assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
            assert_raw_cors_pna(&headers);
            assert!(body.is_empty());
        }

        // (b) Delayed TCP OPTIONS: connect + 300ms + "OPTIONS /status..."
        {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect delayed options");
            stream.set_nodelay(true).expect("nodelay");
            tokio::time::sleep(Duration::from_millis(300)).await;
            stream
                .write_all(b"OPTIONS /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .expect("write delayed options");
            stream.flush().await.expect("flush delayed options");

            let mut raw = Vec::new();
            stream
                .read_to_end(&mut raw)
                .await
                .expect("read delayed options");
            let (code, headers, body) = parse_raw_http_response(&raw);
            assert_eq!(code, 204);
            assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
            assert_raw_cors_pna(&headers);
            assert!(body.is_empty());
        }

        // (c) Fragmented GET via PrefixedStream
        {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect frag get");
            stream.set_nodelay(true).expect("nodelay");
            stream.write_all(b"G").await.expect("write G");
            stream.flush().await.expect("flush G");
            tokio::time::sleep(Duration::from_millis(5)).await;
            stream
                .write_all(b"ET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .await
                .expect("write rest get");
            stream.flush().await.expect("flush rest get");

            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read frag get");
            let (code, headers, body) = parse_raw_http_response(&raw);
            assert_eq!(code, 200);
            assert_raw_cors_pna(&headers);
            let parsed: Value = serde_json::from_slice(&body).expect("status json");
            assert_eq!(parsed["status"], "connected");
        }

        // (d) Fragmented POST via PrefixedStream
        {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect frag post");
            stream.set_nodelay(true).expect("nodelay");
            stream.write_all(b"P").await.expect("write P");
            stream.flush().await.expect("flush P");
            tokio::time::sleep(Duration::from_millis(5)).await;
            stream
                .write_all(
                    b"OST /report_state HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"frag\":123}",
                )
                .await
                .expect("write rest post");
            stream.flush().await.expect("flush rest post");

            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read frag post");
            let (code, headers, body) = parse_raw_http_response(&raw);
            assert_eq!(code, 200);
            assert_raw_cors_pna(&headers);
            assert_eq!(body, b"{}");
        }

        let bstate: Value = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/browser_state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bstate["frag"], 123);

        srv.stop().await;
    }

    struct MockFeedbackCb {
        calls: AtomicUsize,
        last_payload: Mutex<Option<Value>>,
    }

    impl ServerCallbacks for MockFeedbackCb {
        fn get_status_overrides(&self) -> Value {
            json!({})
        }
        fn on_engine_state_change(&self, active: bool) -> CoreResult<bool> {
            Ok(active)
        }
        fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_action_feedback(&self, payload: &Value) -> CoreResult<Value> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            *self.last_payload.lock().expect("last_payload lock") = Some(payload.clone());
            Ok(json!({"shown": true}))
        }
        fn on_quick_switch(&self) -> CoreResult<String> {
            Ok("none".to_owned())
        }
        fn on_shutdown(&self) {}
        fn on_set_hotkeys(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_language(&self, lang: &str) -> CoreResult<Value> {
            Ok(json!({"language": lang, "resolved": lang}))
        }
        fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_set_nav_hud(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_audio(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_nearby_pins(&self, _payload: &Value) -> CoreResult<usize> {
            Ok(0)
        }
        fn on_nav_command(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": true}))
        }
        fn on_plan_tsp_route(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_lan_companion(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_launch_borderless(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": false, "launched": false}))
        }
        fn on_cross_map_export(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
    }

    #[tokio::test]
    async fn action_feedback_permissive_fields_preserve_numeric_pin_id_and_string_seq() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(200),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Standalone mode: numeric pin_id + string seq must roll back collected pin "100001" and dedup
        let pins = json!([
            {"id": 100001, "name": "Numeric Pin", "lat": 12.0, "lng": 34.0, "map_id": 2}
        ]);
        cli.post(format!("{base}/nearby_pins"))
            .json(&json!({"map_id": 2, "pins": pins}))
            .send()
            .await
            .unwrap();
        let r_mark: Value = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "mark", "pin_id": "100001"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_mark["summary"]["collected"], 1);

        let payload_num = json!({
            "event_type": "NAV_MARK",
            "status": "error",
            "seq": "9001",
            "action": "mark",
            "pin_id": 100001
        });
        let fb1: Value = cli
            .post(format!("{base}/action_feedback"))
            .json(&payload_num)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fb1["ok"], true);
        assert_eq!(fb1["deduped"], false);
        assert_eq!(fb1["shown"], true);

        let r_ref: Value = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "refresh"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_ref["summary"]["collected"], 0);

        let fb2: Value = cli
            .post(format!("{base}/action_feedback"))
            .json(&payload_num)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fb2["deduped"], true);

        // Callback mode: numeric pin_id + string seq invokes on_action_feedback once with intact fields
        let cb = Arc::new(MockFeedbackCb {
            calls: AtomicUsize::new(0),
            last_payload: Mutex::new(None),
        });
        srv.set_callbacks(Some(Arc::clone(&cb) as Arc<dyn ServerCallbacks>));

        let cb_payload = json!({
            "event_type": "NAV_MARK",
            "status": "ok",
            "seq": "9002",
            "action": "mark",
            "pin_id": 200002
        });
        let cfb1: Value = cli
            .post(format!("{base}/action_feedback"))
            .json(&cb_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cfb1["deduped"], false);
        assert_eq!(cfb1["shown"], true);
        assert_eq!(cb.calls.load(Ordering::Acquire), 1);
        let seen_payload = cb
            .last_payload
            .lock()
            .expect("last_payload")
            .clone()
            .expect("recorded payload");
        assert_eq!(seen_payload["pin_id"], 200002);
        assert_eq!(seen_payload["seq"], "9002");
        assert_eq!(seen_payload["event_type"], "NAV_MARK");

        let cfb2: Value = cli
            .post(format!("{base}/action_feedback"))
            .json(&cb_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cfb2["deduped"], true);
        assert_eq!(cb.calls.load(Ordering::Acquire), 1);

        srv.stop().await;
    }

    struct MockConflictAdvisor;
    impl ConflictAdvisor for MockConflictAdvisor {
        fn check_conflicts(&self, req: &Value) -> CoreResult<Value> {
            Ok(json!({
                "ok": true,
                "checked": req.get("hotkey").cloned().unwrap_or(Value::Null),
                "severity": "high",
                "conflicts": [{"process": "nvcontainer.exe", "hotkey": "alt+z"}]
            }))
        }

        fn remap_external(&self, req: &Value) -> CoreResult<Value> {
            if req.get("fail").and_then(Value::as_bool) == Some(true) {
                return Err(CoreError::Sync("mock remap error".to_owned()));
            }
            Ok(json!({
                "ok": true,
                "remapped": true,
                "claim_updated": {
                    "action": "nav_mark",
                    "hotkey": "alt+m",
                    "display_name": "Alt+M"
                }
            }))
        }

        fn restore_external(&self, req: &Value) -> CoreResult<Value> {
            Ok(json!({
                "ok": true,
                "restored": req.get("app").cloned().unwrap_or(json!("nvidia"))
            }))
        }
    }

    struct MockDiagnosticService;
    impl DiagnosticService for MockDiagnosticService {
        fn trigger_diagnostic(&self, note: Option<&str>, source: Option<&str>) -> CoreResult<Value> {
            Ok(json!({
                "success": true,
                "folder_name": "diag_20261122_120000",
                "note": note,
                "source": source
            }))
        }

        fn save_diagnostic_note(&self, folder_name: &str, note: &str) -> CoreResult<Value> {
            if folder_name == "diag_missing" {
                return Err(CoreError::NotFound(format!("missing {folder_name}")));
            }
            Ok(json!({
                "ok": true,
                "folder_name": folder_name,
                "user_note": note.trim()
            }))
        }

        fn trigger_diagnostic_ex(&self, req: &Value) -> CoreResult<Value> {
            let note = req.get("note").and_then(Value::as_str);
            let source = req.get("source").and_then(Value::as_str);
            let category = req.get("category").and_then(Value::as_str);
            Ok(json!({
                "success": true,
                "folder_name": "diag_20261122_120000",
                "note": note,
                "source": source,
                "category": category
            }))
        }

        fn attach_diagnostic_browser(
            &self,
            folder_name: &str,
            png_bytes: &[u8],
        ) -> CoreResult<Value> {
            if folder_name == "diag_missing" {
                return Err(CoreError::NotFound(format!("missing {folder_name}")));
            }
            Ok(json!({
                "ok": true,
                "folder_name": folder_name,
                "bytes": png_bytes.len()
            }))
        }

        fn open_diagnostics_folder(&self, folder_name: Option<&str>) -> CoreResult<Value> {
            Ok(json!({
                "ok": true,
                "opened": false,
                "target": folder_name
            }))
        }

        fn minimap_preview(&self) -> CoreResult<Value> {
            Ok(json!({
                "ok": true,
                "available": true,
                "width": 128,
                "height": 128,
                "png_base64": "iVBORw0KGgo=",
                "hud_mode": "desktop",
                "game_res": "1920x1080",
                "state": "TRACKING"
            }))
        }
    }

    struct MockBorderlessCallbacks;
    impl ServerCallbacks for MockBorderlessCallbacks {
        fn get_status_overrides(&self) -> Value {
            json!({})
        }
        fn on_engine_state_change(&self, active: bool) -> CoreResult<bool> {
            Ok(active)
        }
        fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_action_feedback(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"shown": false}))
        }
        fn on_quick_switch(&self) -> CoreResult<String> {
            Ok("none".to_owned())
        }
        fn on_shutdown(&self) {}
        fn on_set_hotkeys(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_language(&self, lang: &str) -> CoreResult<Value> {
            Ok(json!({"language": lang, "resolved": lang}))
        }
        fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_set_nav_hud(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_audio(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_nearby_pins(&self, _payload: &Value) -> CoreResult<usize> {
            Ok(0)
        }
        fn on_nav_command(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({"ok": true}))
        }
        fn on_plan_tsp_route(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_lan_companion(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_launch_borderless(&self, payload: &Value) -> CoreResult<Value> {
            let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
            Ok(json!({
                "ok": true,
                "dry_run": dry_run,
                "message": if dry_run { "Dry run ok" } else { "Borderless applied" }
            }))
        }
        fn on_cross_map_export(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
    }

    #[tokio::test]
    async fn trait_delegation_conflict_advisor_diagnostic_service_and_callbacks() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(200),
            callbacks: Some(Arc::new(MockBorderlessCallbacks)),
            conflict_advisor: Some(Arc::new(MockConflictAdvisor)),
            diagnostic_service: Some(Arc::new(MockDiagnosticService)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // /check_hotkey_conflicts
        let r_chk: Value = cli
            .post(format!("{base}/check_hotkey_conflicts"))
            .json(&json!({"hotkey": "alt+z"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_chk["ok"], true);
        assert_eq!(r_chk["severity"], "high");
        assert_eq!(r_chk["checked"], "alt+z");

        // /remap_external_hotkey (claim_updated -> HOTKEY_UPDATED broadcast)
        let seq0 = srv.latest_seq();
        let r_remap: Value = cli
            .post(format!("{base}/remap_external_hotkey"))
            .json(&json!({"action": "nav_mark"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_remap["ok"], true);
        assert_eq!(r_remap["remapped"], true);

        let ev: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev["type"], "HOTKEY_UPDATED");
        assert_eq!(ev["action"], "nav_mark");
        assert_eq!(ev["hotkey"], "alt+m");
        assert_eq!(ev["display_name"], "Alt+M");

        let r_remap_err = cli
            .post(format!("{base}/remap_external_hotkey"))
            .json(&json!({"fail": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_remap_err.status(), 400);

        // /restore_external_hotkey
        let r_rest: Value = cli
            .post(format!("{base}/restore_external_hotkey"))
            .json(&json!({"app": "nvidia"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_rest["ok"], true);
        assert_eq!(r_rest["restored"], "nvidia");

        // /trigger_diagnostic: method guard 403 + valid POST 200
        assert_eq!(
            cli.get(format!("{base}/trigger_diagnostic"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let r_diag: Value = cli
            .post(format!("{base}/trigger_diagnostic"))
            .json(&json!({"note": "test note", "source": "popup", "category": "wrong_floor"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_diag["ok"], true);
        assert_eq!(r_diag["bundle"]["folder_name"], "diag_20261122_120000");
        assert_eq!(r_diag["bundle"]["note"], "test note");
        assert_eq!(r_diag["bundle"]["source"], "popup");
        assert_eq!(r_diag["bundle"]["category"], "wrong_floor");

        // /attach_diagnostic_browser: method guard 403, traversal 400, bad base64/magic 400, valid PNG 200, missing 404
        let r_att_get = cli
            .get(format!("{base}/attach_diagnostic_browser"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_att_get.status(), 403);

        let r_att_trav = cli
            .post(format!("{base}/attach_diagnostic_browser"))
            .json(&json!({"folder_name": "../bad", "png_base64": "iVBORw0KGgo="}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_att_trav.status(), 400);

        let r_att_non_png = cli
            .post(format!("{base}/attach_diagnostic_browser"))
            .json(&json!({"folder_name": "diag_20261122_120000", "png_base64": "SGVsbG8="}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_att_non_png.status(), 400);

        let r_att_ok = cli
            .post(format!("{base}/attach_diagnostic_browser"))
            .json(&json!({
                "folder_name": "diag_20261122_120000",
                "png_base64": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg=="
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_att_ok.status(), 200);
        let j_att_ok: Value = r_att_ok.json().await.unwrap();
        assert_eq!(j_att_ok["ok"], true);
        assert_eq!(j_att_ok["bytes"], 16);

        let r_att_404 = cli
            .post(format!("{base}/attach_diagnostic_browser"))
            .json(&json!({
                "folder_name": "diag_missing",
                "png_base64": "iVBORw0KGgo="
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_att_404.status(), 404);

        // /open_diagnostics: method guard 403, traversal 400, valid 200
        assert_eq!(
            cli.get(format!("{base}/open_diagnostics")).send().await.unwrap().status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/open_diagnostics"))
                .json(&json!({"folder_name": "../bad"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let r_open_ok = cli
            .post(format!("{base}/open_diagnostics"))
            .json(&json!({"folder_name": "diag_20261122_120000"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_open_ok.status(), 200);
        assert_eq!(r_open_ok.json::<Value>().await.unwrap()["target"], "diag_20261122_120000");

        // /save_diagnostic_note (GET 403, invalid folder 400, valid 200, missing 404)
        assert_eq!(
            cli.get(format!("{base}/save_diagnostic_note"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/save_diagnostic_note"))
                .json(&json!({"folder_name": "diag_foo:ads", "note": "x"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let r_note_ok = cli
            .post(format!("{base}/save_diagnostic_note"))
            .json(&json!({"folder_name": "diag_20261122_120000", "note": "Ghi chú mock"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_note_ok.status(), 200);
        let j_note_ok: Value = r_note_ok.json().await.unwrap();
        assert_eq!(j_note_ok["user_note"], "Ghi chú mock");

        let r_note_404 = cli
            .post(format!("{base}/save_diagnostic_note"))
            .json(&json!({"folder_name": "diag_missing", "note": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_note_404.status(), 404);

        // /launch_borderless (dry_run vs live)
        let r_dry: Value = cli
            .post(format!("{base}/launch_borderless"))
            .json(&json!({"dry_run": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_dry["ok"], true);
        assert_eq!(r_dry["launched"], false);
        assert_eq!(r_dry["message"], "Dry run ok");

        let r_live: Value = cli
            .post(format!("{base}/launch_borderless"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_live["ok"], true);
        assert_eq!(r_live["launched"], true);
        assert_eq!(r_live["message"], "Borderless applied");

        srv.stop().await;
    }

    #[tokio::test]
    async fn cross_browser_pin_owner_blocks_background_browser_from_overwriting_active_browser() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(120),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Browser A (Chrome, Oculi ON) initially claims ownership.
        let r1: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "chrome_tab_a",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 2,
                "lat": 10.0,
                "lng": 20.0,
                "pins": [{"id": "oculus_1", "name": "Oculus", "lat": 10.0, "lng": 20.0}]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r1["count"], 1);

        // User switches to Browser B (Edge, Oculi OFF, Chest ON) and clicks filter.
        let r2: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "edge_tab_b",
                "tab_visible": true,
                "tab_focused": true,
                "user_initiated": true,
                "map_id": 2,
                "lat": 10.0,
                "lng": 20.0,
                "pins": [{"id": "chest_1", "name": "Chest", "lat": 11.0, "lng": 21.0}]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r2["count"], 1);
        assert!(r2.get("ignored_secondary_client").is_none());

        // Passive background push from Browser A (still has Oculi ON!) MUST be ignored!
        let r3: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "chrome_tab_a",
                "tab_visible": true,
                "tab_focused": false,
                "user_initiated": false,
                "map_id": 2,
                "lat": 10.0,
                "lng": 20.0,
                "pins": [{"id": "oculus_1", "name": "Oculus", "lat": 10.0, "lng": 20.0}]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r3["ignored_secondary_client"], true);

        let r4: Value = cli
            .post(format!("{base}/lan_pins"))
            .json(&json!({
                "tab_id": "chrome_tab_a",
                "tab_visible": true,
                "tab_focused": false,
                "user_initiated": false,
                "map_id": 2,
                "names": ["Oculus"],
                "pins": [["oculus_1", 10.0, 20.0, 5, null, 0, 0, 0]]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r4["ignored_secondary_client"], true);

        // Active browser B closes -> releases ownership so Browser A can cleanly take over.
        let _ = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({"tab_id": "edge_tab_b", "visible": false, "closing": true}))
            .send()
            .await
            .unwrap();
        let r5: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "chrome_tab_a",
                "tab_visible": true,
                "tab_focused": false,
                "user_initiated": false,
                "map_id": 2,
                "lat": 10.0,
                "lng": 20.0,
                "pins": [{"id": "oculus_1", "name": "Oculus", "lat": 10.0, "lng": 20.0}]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r5["count"], 1);
        assert!(r5.get("ignored_secondary_client").is_none());

        srv.stop().await;
    }

    #[tokio::test]
    async fn multi_browser_different_providers_owner_routing_and_isolation() {
        let srv = SyncServer::new(loopback_test_config());
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. Browser 1 (Chrome) interacts on HoYoLAB -> becomes authoritative owner & provider.
        let v_hl: Value = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({
                "tab_id": "chrome_hl",
                "provider_id": "hoyolab",
                "visible": true,
                "focused": true,
                "interacted": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_hl["is_owner"], true);
        assert_eq!(v_hl["active_provider"], "hoyolab");
        assert_eq!(srv.active_provider(), "hoyolab");
        assert_eq!(srv.active_owner_tab_id().as_deref(), Some("chrome_hl"));

        // 2. Browser 2 (Edge) has AppSample open simultaneously (visible on 2nd monitor or
        //    missing tab_visible in background timer) -> MUST NOT steal ownership or ping-pong.
        let rs_bg: Value = cli
            .post(format!("{base}/report_state"))
            .json(&json!({
                "tab_id": "edge_as",
                "provider_id": "appsample",
                "map_id": 2
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rs_bg["ignored_secondary_client"], true);
        assert_eq!(rs_bg["is_owner"], false);
        assert_eq!(srv.active_provider(), "hoyolab");

        let np_bg: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "tab_id": "edge_as",
                "provider_id": "appsample",
                "tab_visible": true,
                "tab_focused": false,
                "user_initiated": false,
                "map_id": 2,
                "lat": 0.0,
                "lng": 0.0,
                "pins": [{"id": "appsample:301", "name": "Anemoculus", "lat": 1.0, "lng": 2.0}]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(np_bg["ignored_secondary_client"], true);
        assert_eq!(srv.active_provider(), "hoyolab");

        // 3. Broadcast NAV_MARK_PIN for HoYoLAB -> stamped with target_provider=hoyolab & owner_tab_id=chrome_hl.
        let seq0 = srv.latest_seq();
        srv.broadcast(
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "12345", "map_id": 2}),
            false,
            false,
        );
        let ev_hl: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_hl["type"], "NAV_MARK_PIN");
        assert_eq!(ev_hl["target_provider"], "hoyolab");
        assert_eq!(ev_hl["owner_tab_id"], "chrome_hl");

        // 4. User switches focus to Edge AppSample tab -> ownership & provider switch immediately.
        let v_as: Value = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({
                "tab_id": "edge_as",
                "provider_id": "appsample",
                "visible": true,
                "focused": true,
                "interacted": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_as["is_owner"], true);
        assert_eq!(v_as["active_provider"], "appsample");
        assert_eq!(srv.active_provider(), "appsample");
        assert_eq!(srv.active_owner_tab_id().as_deref(), Some("edge_as"));

        // 5. FOCUS_MAP_TAB & AppSample NAV_MARK_PIN now target appsample + edge_as.
        let seq1 = srv.latest_seq();
        srv.broadcast(json!({"type": "FOCUS_MAP_TAB"}), false, false);
        let ev_focus: Value = cli
            .get(format!("{base}/poll?since={seq1}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_focus["type"], "FOCUS_MAP_TAB");
        assert_eq!(ev_focus["target_provider"], "appsample");
        assert_eq!(ev_focus["owner_tab_id"], "edge_as");

        // 6. Foreign Kongying NAV_MARK_PIN infers target_provider=kongying and does NOT stamp edge_as as owner.
        let seq2 = srv.latest_seq();
        srv.broadcast(
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "kongying:777", "map_id": 2}),
            false,
            false,
        );
        let ev_ky: Value = cli
            .get(format!("{base}/poll?since={seq2}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_ky["target_provider"], "kongying");
        assert!(ev_ky.get("owner_tab_id").is_none());

        srv.stop().await;
    }

    #[tokio::test]
    async fn numeric_pins_belong_to_miyoushe_while_it_is_the_active_map() {
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            poll_timeout: Duration::from_millis(500),
            ..Default::default()
        });
        let port = srv.start().await.unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let focus = |tab: &'static str, provider: &'static str| {
            let req = cli.post(format!("{base}/tab_visibility")).json(&json!({
                "tab_id": tab, "provider_id": provider,
                "visible": true, "focused": true, "interacted": true
            }));
            async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
        };
        let next_event = |msg: Value| {
            let seq = srv.latest_seq();
            srv.broadcast(msg, false, false);
            let req = cli.get(format!("{base}/poll?since={seq}"));
            async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
        };
        let mark = || json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "12345", "map_id": 2});

        assert_eq!(focus("cn_tab", "miyoushe").await["active_provider"], "miyoushe");
        let ev = next_event(mark()).await;
        assert_eq!(ev["target_provider"], "miyoushe");
        assert_eq!(ev["owner_tab_id"], "cn_tab");
        let ev = next_event(json!({
            "type": "TARGET_LOCK_UPDATED", "locked_target": {"id": "12345", "name": "Chest"}
        }))
        .await;
        assert_eq!(ev["target_provider"], "miyoushe");

        // A command about a bare numeric pin must not throw the player back to HoYoLAB.
        cli.post(format!("{base}/nav_command"))
            .json(&json!({"action": "unlock_target", "pin_id": "12345"}))
            .send()
            .await
            .unwrap();
        assert_eq!(srv.active_provider(), "miyoushe");

        // Namespaced ids keep their own map, and HoYoLAB gets its pins back once it is in use.
        let ev = next_event(json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "kongying:7"})).await;
        assert_eq!(ev["target_provider"], "kongying");
        assert_eq!(focus("os_tab", "hoyolab").await["active_provider"], "hoyolab");
        assert_eq!(next_event(mark()).await["target_provider"], "hoyolab");
        srv.stop().await;
    }

    #[tokio::test]
    async fn standalone_nav_command_unlock_clears_cycle_lock() {
        let srv = SyncServer::new(loopback_test_config());
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let np_res: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({
                "map_id": 2,
                "pins": [
                    {"id": "p_near", "name": "Near", "lat": 0.0, "lng": 0.0, "map_id": 2},
                    {"id": "p_far", "name": "Far", "lat": -60.0, "lng": 0.0, "map_id": 2}
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(np_res["count"], 2);

        // Cycle via `next` -> sets user_locked_id (without target_lock_pin).
        let next_res: Value = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "next"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(next_res["ok"], true);
        assert_eq!(next_res["target"]["id"], "p_far");

        // Standalone `unlock_target` clears the cycle lock and reports cleared=true.
        let unlock_res: Value = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "unlock_target"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unlock_res["ok"], true);
        assert_eq!(unlock_res["cleared"], true);

        // Second unlock when no lock is active reports cleared=false.
        let noop_res: Value = cli
            .post(format!("{base}/nav_command"))
            .json(&json!({"action": "clear_target_lock"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(noop_res["ok"], true);
        assert_eq!(noop_res["cleared"], false);

        srv.stop().await;
    }

    #[test]
    fn pin_owner_ttl_22s_boundary_closing_and_hidden_takeover() {
        let srv = SyncServer::new(loopback_test_config());
        let inner = &srv.inner;
        let t0 = Instant::now();

        // Tab A claims ownership at t0.
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_a"),
            Some("hoyolab"),
            Some(true),
            Some(true),
            true,
            t0,
        ));
        assert_eq!(
            inner.current_owner_snapshot(t0),
            Some(("tab_a".to_owned(), Some("hoyolab".to_owned())))
        );

        // At t0 + 21s (fresh) and exact t0 + 22s boundary: Tab A remains owner, passive Tab B blocked.
        for delta in [Duration::from_secs(21), Duration::from_secs(22)] {
            let t = t0 + delta;
            assert_eq!(
                inner.current_owner_snapshot(t),
                Some(("tab_a".to_owned(), Some("hoyolab".to_owned())))
            );
            assert!(!inner.claim_or_check_pin_owner(
                Some("tab_b"),
                Some("appsample"),
                Some(true),
                Some(false),
                false,
                t,
            ));
            assert!(!inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
                tab_id: "tab_b",
                provider: Some("appsample"),
                visible: true,
                focused: Some(false),
                interacted: false,
                closing: false,
                now: t,
            }));
        }

        // At t0 + 22.1s (expired > 22s): snapshot is None and passive Tab B takes over cleanly.
        let t_exp1 = t0 + Duration::from_millis(22_100);
        assert!(inner.current_owner_snapshot(t_exp1).is_none());
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_b"),
            Some("appsample"),
            Some(true),
            Some(false),
            false,
            t_exp1,
        ));
        assert_eq!(
            inner.current_owner_snapshot(t_exp1),
            Some(("tab_b".to_owned(), Some("appsample".to_owned())))
        );

        // After another 22.1s expiry, passive visible Tab C takes over via update_pin_owner_from_visibility.
        let t_exp2 = t_exp1 + Duration::from_millis(22_100);
        assert!(inner.current_owner_snapshot(t_exp2).is_none());
        assert!(inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_c",
            provider: Some("kongying"),
            visible: true,
            focused: Some(false),
            interacted: false,
            closing: false,
            now: t_exp2,
        }));
        assert_eq!(
            inner.current_owner_snapshot(t_exp2),
            Some(("tab_c".to_owned(), Some("kongying".to_owned())))
        );

        // closing=true from a non-owner must NOT release Tab C's ownership.
        assert!(!inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_other",
            provider: Some("hoyolab"),
            visible: false,
            focused: Some(false),
            interacted: false,
            closing: true,
            now: t_exp2 + Duration::from_secs(1),
        }));
        assert_eq!(
            inner.current_owner_snapshot(t_exp2 + Duration::from_secs(1)),
            Some(("tab_c".to_owned(), Some("kongying".to_owned())))
        );

        // closing=true from owner Tab C releases ownership immediately.
        let t_close = t_exp2 + Duration::from_secs(2);
        assert!(!inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_c",
            provider: Some("kongying"),
            visible: false,
            focused: Some(false),
            interacted: false,
            closing: true,
            now: t_close,
        }));
        assert!(inner.current_owner_snapshot(t_close).is_none());

        // Hidden-owner takeover: owner goes hidden (still owner), then visible peer takes over.
        let t_vis = t_close + Duration::from_secs(1);
        assert!(inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_a",
            provider: Some("hoyolab"),
            visible: true,
            focused: Some(true),
            interacted: true,
            closing: false,
            now: t_vis,
        }));
        assert!(inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_a",
            provider: Some("hoyolab"),
            visible: false,
            focused: Some(false),
            interacted: false,
            closing: false,
            now: t_vis + Duration::from_secs(1),
        }));
        assert_eq!(
            inner.current_owner_snapshot(t_vis + Duration::from_secs(1)),
            Some(("tab_a".to_owned(), Some("hoyolab".to_owned())))
        );
        // Visible Tab B takes over from hidden Tab A via claim_or_check_pin_owner.
        let t_take1 = t_vis + Duration::from_secs(2);
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_b"),
            Some("appsample"),
            Some(true),
            Some(false),
            false,
            t_take1,
        ));
        assert_eq!(
            inner.current_owner_snapshot(t_take1),
            Some(("tab_b".to_owned(), Some("appsample".to_owned())))
        );
        // Tab B goes hidden -> visible Tab A takes over via update_pin_owner_from_visibility.
        let t_hide_b = t_take1 + Duration::from_secs(1);
        assert!(inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_b",
            provider: Some("appsample"),
            visible: false,
            focused: Some(false),
            interacted: false,
            closing: false,
            now: t_hide_b,
        }));
        let t_take2 = t_hide_b + Duration::from_secs(1);
        assert!(inner.update_pin_owner_from_visibility(VisibilityOwnerUpdate {
            tab_id: "tab_a",
            provider: Some("hoyolab"),
            visible: true,
            focused: Some(false),
            interacted: false,
            closing: false,
            now: t_take2,
        }));
        assert_eq!(
            inner.current_owner_snapshot(t_take2),
            Some(("tab_a".to_owned(), Some("hoyolab".to_owned())))
        );
    }

    #[test]
    fn broadcast_inner_stamps_routed_events_respects_ttl_and_never_routes_non_routed_events() {
        let srv = SyncServer::new(loopback_test_config());
        let inner = &srv.inner;
        inner.is_running.store(true, Ordering::Release);

        let pop_event = |seq: u64| -> Value {
            let st = inner.poll_state.lock().expect("poll_state");
            st.event_log
                .iter()
                .find(|(s, _)| *s == seq)
                .map(|(_, b)| serde_json::from_slice(b).expect("valid event json"))
                .expect("event in log")
        };

        // Set active provider = appsample and fresh owner tab = tab_as.
        let _ = inner.update_active_provider(Some("appsample"));
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_as"),
            Some("appsample"),
            Some(true),
            Some(true),
            true,
            Instant::now(),
        ));

        // All 6 routed event types receive target_provider + owner_tab_id.
        let routed_cases = vec![
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "appsample:7301"}),
            json!({"type": "TARGET_LOCK_UPDATED", "locked_target": {"id": "appsample:7301"}}),
            json!({"type": "TSP_ROUTE_UPDATED", "map_id": 2}),
            json!({"type": "FOCUS_MAP_TAB"}),
            json!({"type": "LAN_FOCUS_PIN", "pin_id": "appsample:7301"}),
            json!({"type": "LAN_SET_FLOOR", "floor_id": "10"}),
        ];
        for msg in routed_cases {
            let seq = broadcast_inner(inner, msg, false, false);
            let ev = pop_event(seq);
            assert_eq!(ev["target_provider"], "appsample", "event={ev}");
            assert_eq!(ev["owner_tab_id"], "tab_as", "event={ev}");
        }

        // 2. Non-routed events (including GH_CMD_EXPORT_PINS) are NEVER stamped with owner_tab_id
        //    or non-HoYoLAB target_provider even when active provider is appsample or kongying.
        for active_prov in ["appsample", "kongying"] {
            let _ = inner.update_active_provider(Some(active_prov));
            let owner_tid = format!("tab_{active_prov}");
            assert!(inner.claim_or_check_pin_owner(
                Some(&owner_tid),
                Some(active_prov),
                Some(true),
                Some(true),
                true,
                Instant::now(),
            ));
            for non_routed in [
                json!({"type": "MINIMAP_POSITION", "lat": 10.0, "lng": 20.0}),
                json!({"type": "ENGINE_STATE_UPDATED", "engine_active": true}),
                json!({"type": "GH_CMD_EXPORT_PINS", "map_id": 2}),
            ] {
                let seq = broadcast_inner(inner, non_routed, false, false);
                let ev = pop_event(seq);
                assert!(
                    ev.get("owner_tab_id").is_none(),
                    "non-routed event must not carry owner_tab_id: {ev}"
                );
                assert!(
                    ev.get("target_provider").is_none(),
                    "non-routed event must not carry target_provider: {ev}"
                );
            }
        }

        // 3. NAV_MARK_PIN only stamps owner_tab_id when the owner's provider matches the pin's inferred provider.
        let _ = inner.update_active_provider(Some("appsample"));
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_as"),
            Some("appsample"),
            Some(true),
            Some(true),
            true,
            Instant::now(),
        ));
        let seq_hl_mismatch = broadcast_inner(
            inner,
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "12345"}),
            false,
            false,
        );
        let ev_hl_mismatch = pop_event(seq_hl_mismatch);
        assert_eq!(ev_hl_mismatch["target_provider"], "hoyolab");
        assert!(ev_hl_mismatch.get("owner_tab_id").is_none());

        let seq_ky_mismatch = broadcast_inner(
            inner,
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "kongying:777"}),
            false,
            false,
        );
        let ev_ky_mismatch = pop_event(seq_ky_mismatch);
        assert_eq!(ev_ky_mismatch["target_provider"], "kongying");
        assert!(ev_ky_mismatch.get("owner_tab_id").is_none());

        // Switching owner to HoYoLAB matches pure-digit pin and excludes appsample pin.
        let _ = inner.update_active_provider(Some("hoyolab"));
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_hl"),
            Some("hoyolab"),
            Some(true),
            Some(true),
            true,
            Instant::now(),
        ));
        let seq_hl_match = broadcast_inner(
            inner,
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "12345"}),
            false,
            false,
        );
        let ev_hl_match = pop_event(seq_hl_match);
        assert_eq!(ev_hl_match["target_provider"], "hoyolab");
        assert_eq!(ev_hl_match["owner_tab_id"], "tab_hl");

        let seq_as_mismatch = broadcast_inner(
            inner,
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "appsample:7301"}),
            false,
            false,
        );
        let ev_as_mismatch = pop_event(seq_as_mismatch);
        assert_eq!(ev_as_mismatch["target_provider"], "appsample");
        assert!(ev_as_mismatch.get("owner_tab_id").is_none());

        // 4. Stale owner (> 22s old) must NOT stamp owner_tab_id on routed events.
        let stale_ts = Instant::now()
            .checked_sub(Duration::from_secs(23))
            .expect("system uptime > 23s");
        {
            let mut guard = inner.pin_owner.lock().expect("pin_owner");
            guard.as_mut().expect("active owner").last_seen = stale_ts;
        }
        let seq_stale = broadcast_inner(
            inner,
            json!({"type": "NAV_MARK_PIN", "action": "mark", "pin_id": "12345"}),
            false,
            false,
        );
        let ev_stale = pop_event(seq_stale);
        assert_eq!(ev_stale["target_provider"], "hoyolab");
        assert!(
            ev_stale.get("owner_tab_id").is_none(),
            "expired owner (>22s) must not be stamped: {ev_stale}"
        );
    }

    #[tokio::test]
    async fn stop_completes_promptly_with_idle_keepalive_connection() {
        use std::io::Write;
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        let port = srv.start().await.expect("start SyncServer");

        let mut tcp = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect keepalive");
        tcp.write_all(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
            .expect("write GET /status");
        tcp.flush().expect("flush");
        std::thread::sleep(Duration::from_millis(40));

        // Intentionally keep `tcp` open to simulate an idle browser keep-alive connection.
        let t0 = std::time::Instant::now();
        srv.stop().await;
        assert!(
            t0.elapsed() < Duration::from_millis(2500),
            "SyncServer::stop() hung with open keep-alive socket: {:?}",
            t0.elapsed()
        );
        drop(tcp);
    }

    /// One connection per picture made the browser open 30 a second; some of them hung for a second.
    #[tokio::test]
    async fn video_pictures_share_one_connection_and_other_answers_still_close_theirs() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        srv.set_callbacks(Some(Arc::new(MockQuickSwitchCb)));
        let port = srv.start().await.expect("start SyncServer");

        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut ask = async |head: &str, body: &[u8]| {
            let head = format!("{head} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n", body.len());
            tcp.write_all(head.as_bytes()).await.unwrap();
            tcp.write_all(body).await.unwrap();
            let mut answer = vec![0u8; 4096];
            let n = tokio::time::timeout(Duration::from_secs(2), tcp.read(&mut answer))
                .await
                .expect("answer on the same connection")
                .unwrap();
            String::from_utf8_lossy(&answer[..n]).to_ascii_lowercase()
        };
        for _ in 0..5 {
            let answer = ask("POST /guide_video_frame?session_id=1", &[1u8; 40_000]).await;
            assert!(answer.starts_with("http/1.1 200"), "{answer}");
            assert!(!answer.contains("connection: close"), "{answer}");
        }
        assert!(ask("GET /status", b"").await.contains("connection: close"));
        srv.stop().await;
    }

    #[tokio::test]
    async fn gamepad_routes_roundtrip_and_broadcast_updates() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        let port = srv.start().await.expect("start SyncServer");
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();

        // 1. /set_gamepad with safe preset updates config and broadcasts GAMEPAD_UPDATED.
        let r1 = client
            .post(format!("{base}/set_gamepad"))
            .json(&json!({"enabled": true, "hud_safe_area": true, "preset": "safe"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        let val1: Value = r1.json().await.unwrap();
        assert_eq!(val1["ok"], true);
        assert_eq!(val1["gamepad"]["enabled"], true);
        assert_eq!(val1["gamepad"]["hud_safe_area"], true);
        assert_eq!(val1["gamepad"]["bindings"]["nav_mark"], "r3+x");

        // 2. Record status + check conflicts fallback return 200 OK cleanly.
        let r2 = client
            .get(format!("{base}/gamepad/record/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), StatusCode::OK);

        let r3 = client
            .post(format!("{base}/check_gamepad_conflicts"))
            .json(&json!({"bindings": {"nav_mark": "dpad_up"}}))
            .send()
            .await
            .unwrap();
        assert_eq!(r3.status(), StatusCode::OK);

        srv.stop().await;
    }

    #[tokio::test]
    async fn nav_target_updated_stamps_provider_and_coalesces_without_evicting_durable_log() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        let _port = srv.start().await.expect("start SyncServer");
        let inner = &srv.inner;
        let _ = inner.update_active_provider(Some("hoyolab"));
        assert!(inner.claim_or_check_pin_owner(
            Some("tab_hl"),
            Some("hoyolab"),
            Some(true),
            Some(true),
            true,
            Instant::now(),
        ));

        // Seed durable event log so we can verify ephemeral NAV_TARGET_UPDATED never evicts it.
        let durable_seq = srv.broadcast(
            json!({"type": "ENGINE_STATE_UPDATED", "engine_active": true}),
            false,
            false,
        );

        let seq1 = srv.broadcast_ephemeral(json!({
            "type": "NAV_TARGET_UPDATED",
            "target": {"id": "appsample:7301", "lat": 10.0, "lng": 20.0, "map_id": 2}
        }));
        let seq2 = srv.broadcast_ephemeral(json!({
            "type": "NAV_TARGET_UPDATED",
            "target": {"id": "998877", "lat": 30.0, "lng": 40.0, "map_id": 2}
        }));
        assert!(seq2 > seq1);

        {
            let st = inner.poll_state.lock().expect("poll_state lock");
            assert_eq!(st.event_log.len(), 1);
            assert_eq!(st.event_log[0].0, durable_seq);
            let (eph_seq, eph_bytes) = st
                .ephemeral_events
                .get("NAV_TARGET_UPDATED")
                .expect("NAV_TARGET_UPDATED stored in ephemeral_events");
            let eph_val: Value = serde_json::from_slice(eph_bytes).unwrap();
            assert_eq!(*eph_seq, seq2);
            assert_eq!(eph_val["target_provider"], "hoyolab");
            assert_eq!(eph_val["owner_tab_id"], "tab_hl");
        }

        // Pure appsample pin stamps appsample provider and does NOT stamp hoyolab owner_tab_id.
        let seq3 = srv.broadcast_ephemeral(json!({
            "type": "NAV_TARGET_UPDATED",
            "target": {"id": "appsample:7301", "lat": 10.0, "lng": 20.0, "map_id": 2}
        }));
        {
            let st = inner.poll_state.lock().expect("poll_state lock");
            let (eph_seq, eph_bytes) = st.ephemeral_events.get("NAV_TARGET_UPDATED").unwrap();
            let eph_val: Value = serde_json::from_slice(eph_bytes).unwrap();
            assert_eq!(*eph_seq, seq3);
            assert_eq!(eph_val["target_provider"], "appsample");
            assert!(eph_val.get("owner_tab_id").is_none());
        }

        // Null target falls back to current active provider ("hoyolab").
        let seq4 = srv.broadcast_ephemeral(json!({
            "type": "NAV_TARGET_UPDATED",
            "target": Value::Null
        }));
        {
            let st = inner.poll_state.lock().expect("poll_state lock");
            let (eph_seq, eph_bytes) = st.ephemeral_events.get("NAV_TARGET_UPDATED").unwrap();
            let eph_val: Value = serde_json::from_slice(eph_bytes).unwrap();
            assert_eq!(*eph_seq, seq4);
            assert_eq!(eph_val["target_provider"], "hoyolab");
            assert_eq!(eph_val["owner_tab_id"], "tab_hl");
        }
        srv.stop().await;
    }

    #[tokio::test]
    async fn sync_server_enforces_origin_host_fetch_metadata_methods_and_path_redaction() {
        let tmp = make_temp_dir("sec_hardening");
        let diag_dir = tmp.join("diagnostics");
        let valid_bundle = diag_dir.join("diag_20261206_010203");
        std::fs::create_dir_all(&valid_bundle).unwrap();
        std::fs::write(valid_bundle.join("03_report.json"), r#"{"ok":true}"#).unwrap();

        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(120),
            diagnostics_dir: Some(diag_dir),
            diagnostic_service: Some(Arc::new(MockDiagnosticService)),
            callbacks: Some(Arc::new(MockBorderlessCallbacks)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let pinned_ext_origin = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);
        let firefox_ext_origin = "moz-extension://12345678-1234-4abc-8def-0123456789ab";

        // 1. Pinned Chrome ext & Firefox ext (with valid per-session X-GH-Firefox-Token) work;
        //    Firefox ext without or with wrong token is rejected on GET/POST and never receives /internal/firefox_token.
        let tok_res: Value = cli
            .get(format!("{base}/internal/firefox_token"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tok_res["ok"], true);
        let ff_token = tok_res["token"].as_str().unwrap().to_owned();
        assert_eq!(ff_token, srv.firefox_auth_token());

        for origin in [pinned_ext_origin.as_str(), firefox_ext_origin] {
            let opt = cli
                .request(reqwest::Method::OPTIONS, format!("{base}/launch_borderless"))
                .header("Origin", origin)
                .header("Access-Control-Request-Method", "POST")
                .send()
                .await
                .unwrap();
            assert_eq!(opt.status(), 204, "OPTIONS for {origin}");
            assert_cors_pna_for_origin(opt.headers(), origin, "GET, POST, OPTIONS");

            let mut req = cli.get(format!("{base}/status")).header("Origin", origin);
            if origin == firefox_ext_origin {
                req = req.header("X-GH-Firefox-Token", &ff_token);
            }
            let st = req.send().await.unwrap();
            assert_eq!(st.status(), 200);
            assert_cors_pna_for_origin(st.headers(), origin, "GET, POST, OPTIONS");
            let body: Value = st.json().await.unwrap();
            assert!(body.get("hotkey_nav_mark").is_some());
        }

        // Firefox origin without token or with wrong token must return 403
        for wrong_tok in [None, Some("wrong_firefox_token")] {
            let mut req = cli.get(format!("{base}/status")).header("Origin", firefox_ext_origin);
            if let Some(tok) = wrong_tok {
                req = req.header("X-GH-Firefox-Token", tok);
            }
            let rejected = req.send().await.unwrap();
            assert_eq!(rejected.status(), 403);
            assert!(rejected.headers().get("access-control-allow-origin").is_none());
        }
        // Browser origins / Sec-Fetch headers must never read /internal/firefox_token
        assert_eq!(
            cli.get(format!("{base}/internal/firefox_token"))
                .header("Origin", pinned_ext_origin.as_str())
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/internal/firefox_token"))
                .header("Sec-Fetch-Site", "same-site")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // 2. Docs origin allowed ONLY for GET/OPTIONS /status with minimal payload
        let docs_opt = cli
            .request(reqwest::Method::OPTIONS, format!("{base}/status"))
            .header("Origin", DOCS_ALLOWED_ORIGIN)
            .header("Access-Control-Request-Method", "GET")
            .send()
            .await
            .unwrap();
        assert_eq!(docs_opt.status(), 204);
        assert_cors_pna_for_origin(docs_opt.headers(), DOCS_ALLOWED_ORIGIN, "GET, OPTIONS");

        let docs_opt_post = cli
            .request(reqwest::Method::OPTIONS, format!("{base}/status"))
            .header("Origin", DOCS_ALLOWED_ORIGIN)
            .header("Access-Control-Request-Method", "POST")
            .send()
            .await
            .unwrap();
        assert_eq!(docs_opt_post.status(), 403);
        assert!(docs_opt_post.headers().get("access-control-allow-origin").is_none());

        let docs_st = cli
            .get(format!("{base}/status"))
            .header("Origin", DOCS_ALLOWED_ORIGIN)
            .send()
            .await
            .unwrap();
        assert_eq!(docs_st.status(), 200);
        assert_cors_pna_for_origin(docs_st.headers(), DOCS_ALLOWED_ORIGIN, "GET, OPTIONS");
        let docs_body: Value = docs_st.json().await.unwrap();
        assert_eq!(
            docs_body,
            json!({"status": "connected", "version": gh_core::APP_VERSION})
        );

        let docs_other = cli
            .get(format!("{base}/poll?since=-1"))
            .header("Origin", DOCS_ALLOWED_ORIGIN)
            .send()
            .await
            .unwrap();
        assert_eq!(docs_other.status(), 403);
        assert!(docs_other.headers().get("access-control-allow-origin").is_none());

        // 3. Disallowed origins (arbitrary websites, null, unpinned extension, invalid moz-extension)
        for bad_origin in [
            "https://evil.example",
            "http://localhost:9000",
            "http://127.0.0.1:3000",
            "null",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "moz-extension://not-a-uuid",
            "https://tuanminh26596.github.io.evil.com",
        ] {
            let opt = cli
                .request(reqwest::Method::OPTIONS, format!("{base}/status"))
                .header("Origin", bad_origin)
                .send()
                .await
                .unwrap();
            assert_eq!(opt.status(), 403, "OPTIONS must reject {bad_origin}");
            assert!(opt.headers().get("access-control-allow-origin").is_none());

            let simple_post = cli
                .post(format!("{base}/launch_borderless"))
                .header("Origin", bad_origin)
                .header("Content-Type", "text/plain")
                .body(r#"{"exe_path":"C:\\Windows\\System32\\notepad.exe","force":true}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(simple_post.status(), 403, "simple POST must reject {bad_origin}");
            assert!(simple_post.headers().get("access-control-allow-origin").is_none());
        }

        // 4. DNS rebinding & wrong-port & duplicate Host/Origin checks via raw TCP
        let wrong_port = if port == 9999 { 9998 } else { 9999 };
        for bad_raw_req in [
            format!("GET /status HTTP/1.1\r\nHost: evil.example:{port}\r\nConnection: close\r\n\r\n"),
            format!("GET /status HTTP/1.1\r\nHost: 127.0.0.1:{wrong_port}\r\nConnection: close\r\n\r\n"),
            format!("GET /status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"),
            format!("OPTIONS /status HTTP/1.1\r\nHost: evil.example:{port}\r\nOrigin: {pinned_ext_origin}\r\n\r\n"),
            format!("OPTIONS /status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {pinned_ext_origin}\r\nOrigin: https://evil.example\r\n\r\n"),
        ] {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream.write_all(bad_raw_req.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            let (code, hdrs, _) = parse_raw_http_response(&raw);
            assert_eq!(code, 403, "bad raw request not rejected: {bad_raw_req:?}");
            assert!(!hdrs.contains_key("access-control-allow-origin"));
        }

        // 5. Fetch Metadata blocks cross-site no-cors/navigate without Origin, allows cors mode
        let fm_blocked = cli
            .post(format!("{base}/launch_borderless"))
            .header("Sec-Fetch-Site", "cross-site")
            .header("Sec-Fetch-Mode", "no-cors")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(fm_blocked.status(), 403);

        let fm_nav_blocked = cli
            .get(format!("{base}/status"))
            .header("Sec-Fetch-Site", "cross-site")
            .header("Sec-Fetch-Mode", "navigate")
            .send()
            .await
            .unwrap();
        assert_eq!(fm_nav_blocked.status(), 403);

        let fm_ext_cors_ok = cli
            .get(format!("{base}/status"))
            .header("Sec-Fetch-Site", "cross-site")
            .header("Sec-Fetch-Mode", "cors")
            .send()
            .await
            .unwrap();
        assert_eq!(fm_ext_cors_ok.status(), 200);

        // 6. State-changing routes forbid GET with 403
        for route in [
            "/launch_borderless",
            "/quick_switch",
            "/set_hotkey",
            "/set_hotkeys",
            "/set_engine_state",
            "/lan_companion",
            "/trigger_sync",
            "/shutdown",
            "/nav_command",
            "/set_language",
        ] {
            let r = cli.get(format!("{base}{route}")).send().await.unwrap();
            assert_eq!(r.status(), 403, "GET {route} should return 403");
        }

        // 7. Diagnostic endpoints strip absolute filesystem paths over HTTP
        let diag_resp: Value = cli
            .post(format!("{base}/trigger_diagnostic"))
            .json(&json!({"note": "sec check"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(diag_resp["bundle"].get("bundle_dir").is_none());
        assert!(diag_resp["bundle"].get("zip_path").is_none());

        let note_resp: Value = cli
            .post(format!("{base}/save_diagnostic_note"))
            .json(&json!({"folder_name": "diag_20261206_010203", "note": "sec note"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(note_resp["ok"], true);
        assert!(note_resp.get("note_path").is_none());

        srv.stop().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wave2_sync_server_hardening_trigger_sync_route_owner_and_lan_event() {
        let srv = SyncServer::new(loopback_test_config());
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. POST /trigger_sync cannot spoof `type: UNINSTALL_EXTENSION`, `owner_tab_id`, or `target_provider`
        let seq0 = srv.latest_seq();
        let trig: Value = cli
            .post(format!("{base}/trigger_sync"))
            .json(&json!({
                "type": "UNINSTALL_EXTENSION",
                "owner_tab_id": "forged_tab",
                "target_provider": "evil",
                "extra": 42
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(trig["broadcasted"]["type"], "SYNC_POSITION_ONLY");
        let ev: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev["type"], "SYNC_POSITION_ONLY");
        assert_eq!(ev["extra"], 42);
        assert_ne!(ev.get("owner_tab_id").and_then(Value::as_str), Some("forged_tab"));

        // 2. X-GH-Caller-Tier: map-tab is forbidden from saved route library / builder / community actions, allowed on status/clear
        for forbidden_act in [
            "save",
            "list_saved",
            "load_saved",
            "reset_saved",
            "delete_saved",
            "import",
            "import_multi",
            "build_from_pins",
            "community_catalog",
            "community_preview",
            "community_progress",
            "community_download",
            "open_routes_dir",
            "set_auto_pass",
            "set_auto_detour",
            "export",
        ] {
            let r = cli
                .post(format!("{base}/route"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"action": forbidden_act, "filename": "x.ghroute.json"}))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 403, "action {forbidden_act} must be blocked for map-tab");
        }
        assert_ne!(
            cli.post(format!("{base}/route"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"action": "export"}))
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "parameterless export remains allowed for #gh-route-bar"
        );
        assert_ne!(
            cli.post(format!("{base}/route"))
                .header("Origin", format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID))
                .json(&json!({"action": "list_saved"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/route"))
                .header("Origin", format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID))
                .json(&json!({
                    "action": "import",
                    "title": "Ext Origin Import",
                    "raw": { "retcode": 0, "data": { "sections": [{ "name": "S1", "system_points": [{ "id": 1, "label_id": 17, "x_pos": 10.0, "y_pos": 20.0 }] }] } }
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.post(format!("{base}/route"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"action": "status"}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );

        // 3. PinOwnerState isolation: non-owner /tab_visibility does not receive owner_tab_id;
        //    omitted/oversized tab_id or secondary map-tab /nav_command fails closed when owner exists.
        let v_own: Value = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({"tab_id": "tab_1", "provider_id": "hoyolab", "visible": true, "focused": true, "interacted": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_own["is_owner"], true);
        assert_eq!(v_own["owner_tab_id"], "tab_1");

        let v_other: Value = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({"tab_id": "tab_2", "provider_id": "hoyolab", "visible": false, "focused": false, "interacted": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_other["is_owner"], false);
        assert!(v_other["owner_tab_id"].is_null());

        let np_omitted: Value = cli
            .post(format!("{base}/nearby_pins"))
            .json(&json!({"map_id": 2, "pins": []}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(np_omitted["ignored_secondary_client"], true);

        let nav_omitted: Value = cli
            .post(format!("{base}/nav_command"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({"action": "next"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(nav_omitted["ignored_secondary_client"], true);

        // 4. LAN_COMPANION_UPDATED /poll broadcast omits `url` and `pin`
        let seq_lan = srv.latest_seq();
        let lan_resp: Value = cli
            .post(format!("{base}/lan_companion"))
            .json(&json!({"action": "start"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lan_resp["ok"], true);
        let ev_lan: Value = cli
            .get(format!("{base}/poll?since={seq_lan}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev_lan["type"], "LAN_COMPANION_UPDATED");
        assert!(ev_lan.get("url").is_none());
        assert!(ev_lan.get("pin").is_none());
        let _ = cli
            .post(format!("{base}/lan_companion"))
            .json(&json!({"action": "stop"}))
            .send()
            .await
            .unwrap();

        srv.stop().await;
    }

    #[tokio::test]
    async fn last_sync_info_captures_ids_and_updates_localized_fields() {
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            ..Default::default()
        });
        srv.start().await.expect("start sync server");
        srv.broadcast(
            json!({
                "type": "SYNC_POSITION_ONLY",
                "has_world_coords": true,
                "map_id": 2,
                "map_name": "Bản Đồ Tương Tác Teyvat",
                "area_id": 6,
                "area_name": "Vực Đá Sâu - Khu Mỏ Ngầm",
                "lat": -6949.0,
                "lng": -3618.0,
                "is_underground": true,
                "floor_id": 362,
                "hoyolab_floor_name": "Cung Điện Băng Phản Chiếu"
            }),
            false,
            false,
        );
        let initial = srv.last_sync_info().expect("last_sync_info");
        assert_eq!(initial["area_id"], 6);
        assert_eq!(initial["floor_id"], 362);
        assert_eq!(initial["floor"], "Cung Điện Băng Phản Chiếu");

        srv.update_last_sync_localized(
            2,
            "Teyvat Interactive Map",
            Some("The Chasm: Underground Mines"),
            Some("Palace of Glacial Reflections"),
        );
        let updated = srv.last_sync_info().expect("updated last_sync_info");
        assert_eq!(updated["map_name"], "Teyvat Interactive Map");
        assert_eq!(updated["area_name"], "The Chasm: Underground Mines");
        assert_eq!(updated["floor"], "Palace of Glacial Reflections");
        srv.stop().await;
    }

    struct MockWishCb;

    impl ServerCallbacks for MockWishCb {
        fn get_status_overrides(&self) -> Value {
            json!({})
        }
        fn on_engine_state_change(&self, active: bool) -> CoreResult<bool> {
            Ok(active)
        }
        fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_action_feedback(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_quick_switch(&self) -> CoreResult<String> {
            Ok("ok".to_owned())
        }
        fn on_shutdown(&self) {}
        fn on_set_hotkeys(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_language(&self, _lang: &str) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> {
            Ok(enabled)
        }
        fn on_set_nav_hud(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_set_audio(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_nearby_pins(&self, _payload: &Value) -> CoreResult<usize> {
            Ok(0)
        }
        fn on_nav_command(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_plan_tsp_route(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_lan_companion(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_launch_borderless(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_cross_map_export(&self, _payload: &Value) -> CoreResult<Value> {
            Ok(json!({}))
        }
        fn on_wish_url(&self, payload: &Value) -> CoreResult<Value> {
            let action = payload
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("status");
            Ok(json!({
                "ok": true,
                "action": action,
                "cache_found": true,
                "paimon_server": "Asia"
            }))
        }
    }

    #[tokio::test]
    async fn wish_url_enforces_post_only_blocks_map_tabs_and_sets_no_store() {
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            callbacks: Some(Arc::new(MockWishCb)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. GET /wish_url must fail with 403 (mutating/sensitive route is POST-only).
        assert_eq!(
            cli.get(format!("{base}/wish_url")).send().await.unwrap().status(),
            403
        );

        // 2. X-GH-Caller-Tier: map-tab must be rejected with 403 + no-store.
        let map_tab_resp = cli
            .post(format!("{base}/wish_url"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({"action": "extract"}))
            .send()
            .await
            .unwrap();
        assert_eq!(map_tab_resp.status(), 403);
        assert_eq!(
            map_tab_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store, private")
        );

        // 3. Untrusted origin and Docs origin must be rejected with 403.
        assert_eq!(
            cli.post(format!("{base}/wish_url"))
                .header("Origin", "https://evil.example.com")
                .json(&json!({"action": "extract"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/wish_url"))
                .header("Origin", DOCS_ALLOWED_ORIGIN)
                .json(&json!({"action": "status"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // 4. Pinned Chrome extension Origin succeeds with Cache-Control: no-store, private.
        let ok_resp = cli
            .post(format!("{base}/wish_url"))
            .header(
                "Origin",
                format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID),
            )
            .json(&json!({"action": "extract"}))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), 200);
        assert_eq!(
            ok_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store, private")
        );
        assert_eq!(
            ok_resp.headers().get("pragma").and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        let body: Value = ok_resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["paimon_server"], "Asia");

        srv.stop().await;
    }

    /// Browser as a standard user, app elevated through a separate admin account.
    #[tokio::test]
    async fn cross_account_extension_can_read_status_but_nothing_sensitive() {
        let foreign = LoopbackPeerVerdict {
            pid: 4242,
            same_pid: false,
            same_user_sid: false,
            same_session: true,
            is_app_container: false,
            is_low_integrity: false,
            is_browser_network_service: false,
            peer_is_elevated: false,
            server_is_elevated: true,
            peer_is_sibling_host_exe: false,
        };
        let slot = Arc::new(Mutex::new(foreign));
        let slot_ref = Arc::clone(&slot);
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            peer_inspector: Some(Arc::new(move |_| Some(*slot_ref.lock().unwrap()))),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let worker_get = |path: &str| {
            cli.get(format!("{base}{path}"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
        };

        for path in [
            "/status",
            "/poll?since=-1",
            "/route",
            "/app_update",
            "/gamepad/record/status",
        ] {
            let st = worker_get(path).send().await.unwrap().status();
            assert_ne!(st, 403, "extension must be able to read {path}");
        }
        for path in [
            "/internal/firefox_token",
            "/minimap_preview",
            "/browser_state",
            "/cross_map_import_history",
        ] {
            let st = worker_get(path).send().await.unwrap().status();
            assert_eq!(st, 403, "{path} must stay blocked across accounts");
        }

        // A plain native client (no Fetch Metadata) and Origin-less writes stay blocked.
        let st = cli.get(format!("{base}/status")).send().await.unwrap().status();
        assert_eq!(st, 403);
        for path in ["/set_engine_state", "/shutdown", "/wish_url"] {
            let st = cli.post(format!("{base}{path}")).body("{}").send().await.unwrap().status();
            assert_eq!(st, 403, "POST {path} without Origin must stay blocked");
        }

        // The extension itself (with its Origin) can still send commands across accounts.
        let ext_origin = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);
        let ext_post = || {
            cli.post(format!("{base}/set_engine_state"))
                .header("Origin", &ext_origin)
                .json(&json!({"active": true}))
        };
        assert_eq!(ext_post().send().await.unwrap().status(), 200);

        // Another logon session (fast user switching), AppContainer and Low-IL peers stay blocked,
        // even when they forge the extension's Origin header.
        for blocked in [
            LoopbackPeerVerdict { same_session: false, ..foreign },
            LoopbackPeerVerdict { is_app_container: true, ..foreign },
            LoopbackPeerVerdict { is_low_integrity: true, ..foreign },
        ] {
            *slot.lock().unwrap() = blocked;
            let st = worker_get("/status").send().await.unwrap().status();
            assert_eq!(st, 403, "{blocked:?}");
            let st = ext_post().send().await.unwrap().status();
            assert_eq!(st, 403, "forged Origin: {blocked:?}");
        }
        srv.stop().await;
    }

    #[tokio::test]
    async fn wave2_security_cross_il_map_tab_diag_token_and_path_scrub() {
        // 1. LoopbackPeerVerdict matrix in `evaluate_request_access`
        let make_verdict = |same_pid: bool,
                            same_user_sid: bool,
                            is_app_container: bool,
                            is_low_integrity: bool,
                            peer_is_elevated: bool,
                            server_is_elevated: bool,
                            peer_is_sibling_host_exe: bool| LoopbackPeerVerdict {
            pid: 4242,
            same_pid,
            same_user_sid,
            same_session: true,
            is_app_container,
            is_low_integrity,
            is_browser_network_service: false,
            peer_is_elevated,
            server_is_elevated,
            peer_is_sibling_host_exe,
        };
        let eval_peer = |path: &str, method: &Method, verdict: Option<LoopbackPeerVerdict>| {
            evaluate_request_access(RequestAccessInput {
                host: Some("127.0.0.1:8765"),
                host_count: 1,
                origin: None,
                origin_count: 0,
                sec_fetch_site: None,
                sec_fetch_site_count: 0,
                sec_fetch_mode: None,
                sec_fetch_mode_count: 0,
                sec_fetch_dest: None,
                sec_fetch_dest_count: 0,
                acrm: None,
                acrm_count: 0,
                firefox_token: None,
                firefox_token_count: 0,
                expected_firefox_token: "tok",
                caller_tier: None,
                caller_tier_count: 0,
                method,
                path,
                is_options: false,
                expected_port: 8765,
                peer_verdict: verdict,
                has_peer_inspector: true,
            })
        };

        assert!(eval_peer("/status", &Method::GET, None).is_err(), "missing peer verdict must fail closed");
        assert!(eval_peer("/status", &Method::GET, Some(make_verdict(false, false, false, false, false, true, false))).is_err(), "cross-user SID rejected");
        assert!(eval_peer("/status", &Method::GET, Some(make_verdict(false, true, true, false, false, true, false))).is_err(), "AppContainer rejected");
        assert!(eval_peer("/status", &Method::GET, Some(make_verdict(false, true, false, true, false, true, false))).is_err(), "Low-IL rejected");

        let med_non_host = Some(make_verdict(false, true, false, false, false, true, false));
        assert!(eval_peer("/status", &Method::GET, med_non_host).is_ok());
        assert!(eval_peer("/app_update", &Method::GET, med_non_host).is_ok());
        assert!(eval_peer("/app_update", &Method::POST, med_non_host).is_err());
        assert!(eval_peer("/internal/firefox_token", &Method::GET, med_non_host).is_err());
        assert!(eval_peer("/wish_url", &Method::POST, med_non_host).is_err());
        assert!(eval_peer("/shutdown", &Method::POST, med_non_host).is_err());

        let med_host = Some(make_verdict(false, true, false, false, false, true, true));
        assert!(eval_peer("/internal/firefox_token", &Method::GET, med_host).is_ok());
        assert!(eval_peer("/set_engine_state", &Method::POST, med_host).is_ok());
        assert!(eval_peer("/wish_url", &Method::POST, med_host).is_err());

        let high_peer = Some(make_verdict(false, true, false, false, true, true, false));
        assert!(eval_peer("/wish_url", &Method::POST, high_peer).is_ok());
        assert!(eval_peer("/shutdown", &Method::POST, high_peer).is_ok());

        // 2. Sanitize Windows local paths & reparse diagnostics
        let sample_win_path = format!(
            r#"Refusing symlink or NTFS reparse point at C:\{}\alice\AppData\Local\bundle\05_user_note.txt"#,
            "Users"
        );
        let scrubbed = sanitize_http_error_message(&sample_win_path);
        assert!(!scrubbed.contains(r"C:\") && !scrubbed.contains("AppData") && !scrubbed.contains("alice"), "got {scrubbed}");
        let scrubbed2 = sanitize_http_error_message(r#"Failed to open \\?\D:\Secret\file.txt: denied"#);
        assert!(!scrubbed2.contains(r"D:\") && !scrubbed2.contains("Secret"), "got {scrubbed2}");
        let sample_win_spaces = format!(
            r#"Failed to open C:\{}\First Last\AppData\Local\secret.json: Access denied"#,
            "Users"
        );
        let scrubbed_spaces = sanitize_http_error_message(&sample_win_spaces);
        assert_eq!(scrubbed_spaces, "Failed to open <local-path>: Access denied");
        let sample_msg = format!(r#"Bad file C:\{}\John Doe\x.json: denied"#, "Users");
        let resp_msg = json_response(
            StatusCode::BAD_REQUEST,
            &json!({"ok": false, "message": sample_msg}),
        );
        let resp_msg_bytes = axum::body::to_bytes(resp_msg.into_body(), 4096).await.unwrap();
        let resp_msg_str = String::from_utf8(resp_msg_bytes.to_vec()).unwrap();
        assert!(!resp_msg_str.contains("John Doe") && resp_msg_str.contains("<local-path>"), "got {resp_msg_str}");
        assert_eq!(
            sanitize_http_error_message("upstream https://sg-public-api.hoyolab.com/test timed out"),
            "upstream https://sg-public-api.hoyolab.com/test timed out"
        );

        // 3. Live server checks: map-tab tiering, duplicate X-GH-Caller-Tier, Fetch Metadata, diag_token & cooldown, route owner/action, error path scrub
        let tmp = std::env::temp_dir().join(format!("gh_w2_sec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("diag_20261216_010203")).unwrap();

        let verdict_slot = Arc::new(Mutex::new(make_verdict(false, true, false, false, false, true, false)));
        let v_ref = Arc::clone(&verdict_slot);
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            diagnostics_dir: Some(tmp.clone()),
            peer_inspector: Some(Arc::new(move |_| Some(*v_ref.lock().unwrap()))),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Medium-IL non-host caller against elevated server cannot uninstall extension or skip exit update
        assert_eq!(
            cli.post(format!("{base}/shutdown"))
                .json(&json!({"uninstall_extension": true}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        // Fetch Metadata: POST with Sec-Fetch-Site/Mode rejected, GET single-header Sec-Fetch-Site rejected, GET cors ok
        *verdict_slot.lock().unwrap() = make_verdict(false, true, false, false, true, false, false);
        assert_eq!(
            cli.post(format!("{base}/trigger_sync"))
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/status"))
                .header("Sec-Fetch-Site", "cross-site")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        // Chromium MV3 extension service worker GETs omit Origin and send none/cors/empty -> allowed on /status & /poll.
        assert_eq!(
            cli.get(format!("{base}/status"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.get(format!("{base}/poll?since=-1"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        broadcast_inner(
            &srv.inner,
            json!({"type": "AUTO_SYNC_UPDATED", "auto_sync_m": true}),
            false,
            false,
        );
        assert_eq!(
            cli.get(format!("{base}/poll?since=0"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.get(format!("{base}/status"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "navigate")
                .header("Sec-Fetch-Dest", "document")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/status"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "document")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/trigger_sync"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/internal/firefox_token"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // Duplicate X-GH-Caller-Tier or map-tab attempting privileged route -> 403
        assert_eq!(
            cli.post(format!("{base}/launch_borderless"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let mut dup_stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let raw_dup = format!(
            "GET /status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-GH-Caller-Tier: map-tab\r\nX-GH-Caller-Tier: trusted\r\nConnection: close\r\n\r\n"
        );
        dup_stream.write_all(raw_dup.as_bytes()).await.unwrap();
        dup_stream.flush().await.unwrap();
        let mut dup_resp = Vec::new();
        dup_stream.read_to_end(&mut dup_resp).await.unwrap();
        assert_eq!(parse_raw_http_response(&dup_resp).0, 403);

        // map-tab requires diag_token on /open_diagnostics & /save_diagnostic_note + rate limit
        assert_eq!(
            cli.post(format!("{base}/open_diagnostics"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/save_diagnostic_note"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"folder_name": "diag_20261216_010203", "note": "hi", "diag_token": "wrong"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let seq_d = srv.latest_seq();
        broadcast_inner(
            &srv.inner,
            json!({"type": "DIAGNOSTIC_CAPTURED", "folder_name": "diag_20261216_010203"}),
            false,
            false,
        );
        let ev_d: Value = cli.get(format!("{base}/poll?since={seq_d}")).send().await.unwrap().json().await.unwrap();
        let diag_tok = ev_d["diag_token"].as_str().expect("minted diag_token").to_owned();
        assert_eq!(
            cli.post(format!("{base}/save_diagnostic_note"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"folder_name": "diag_20261216_010203", "note": "valid token note", "create_zip": false, "diag_token": diag_tok}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );

        // map-tab /route requires explicit action and honors PinOwnerState
        assert_eq!(
            cli.post(format!("{base}/route"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"raw": {}}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let _ = cli
            .post(format!("{base}/tab_visibility"))
            .json(&json!({"tab_id": "owner_tab", "provider_id": "hoyolab", "visible": true, "focused": true, "interacted": true}))
            .send()
            .await
            .unwrap();
        let bg_route: Value = cli
            .post(format!("{base}/route"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({"action": "clear", "tab_id": "bg_tab", "tab_visible": true, "tab_focused": false, "user_initiated": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bg_route["ignored_secondary_client"], true);

        srv.stop().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wave3_body_limits_heavy_job_sem_and_tsp_waypoint_cap() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Default routes enforce 1 MiB limit -> >1 MiB rejected with 413
        let over_1m = vec![b'a'; DEFAULT_HTTP_BODY_BYTES + 1024];
        assert_eq!(
            cli.post(format!("{base}/report_state"))
                .header("Content-Type", "application/json")
                .body(over_1m)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );

        // TSP waypoints > MAX_TSP_TELEPORTS (2000) rejected upfront with 400
        let too_many_wps = vec![json!({"id": 1, "x": 0.0, "y": 0.0}); gh_core::tsp_route::MAX_TSP_TELEPORTS + 1];
        assert_eq!(
            cli.post(format!("{base}/plan_tsp_route"))
                .json(&json!({"map_id": 2, "pins": [], "waypoints": too_many_wps}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );

        // Exhausting heavy_job_sem returns 429 Too Many Requests on all 4 heavy endpoints
        let held = srv
            .inner
            .heavy_job_sem
            .clone()
            .acquire_many_owned(HEAVY_JOB_CONCURRENCY as u32)
            .await
            .unwrap();
        for (ep, payload) in [
            ("/plan_tsp_route", json!({"map_id": 2, "pins": []})),
            ("/cross_map_export", json!({"target_format": "canonical"})),
            ("/calibrate_provider", json!({"provider": "appsample", "map_id": 2})),
            ("/cross_map_import_preview", json!({"source": "appsample", "target": "hoyolab"})),
        ] {
            assert_eq!(
                cli.post(format!("{base}{ep}"))
                    .json(&payload)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::TOO_MANY_REQUESTS,
                "expected 429 on {ep} when heavy_job_sem exhausted"
            );
        }
        drop(held);

        srv.stop().await;
    }

    #[tokio::test]
    async fn set_audio_patches_cues_persists_and_broadcasts() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let seq0 = srv.latest_seq();
        let res: Value = cli
            .post(format!("{base}/set_audio"))
            .json(&json!({"audio_cues": {"map_sync": false}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(
            res["audio_cues"],
            json!({"map_sync": false, "pin_mark": true, "nav": true, "alerts": true})
        );

        let ev: Value = cli
            .get(format!("{base}/poll?since={seq0}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ev["type"], "AUDIO_UPDATED");
        assert_eq!(
            ev["audio_cues"],
            json!({"map_sync": false, "pin_mark": true, "nav": true, "alerts": true})
        );

        let res_keep: Value = cli
            .post(format!("{base}/set_audio"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(res_keep["ok"], true);
        assert_eq!(
            res_keep["audio_cues"],
            json!({"map_sync": false, "pin_mark": true, "nav": true, "alerts": true})
        );

        srv.stop().await;
    }

    #[tokio::test]
    async fn local_sync_route_enforces_methods_map_tab_gate_owner_and_no_store() {
        struct LocalSyncMock;
        impl ServerCallbacks for LocalSyncMock {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, active: bool) -> CoreResult<bool> { Ok(active) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok("none".into()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_local_sync(&self, method: &str, payload: &Value) -> CoreResult<Value> {
                Ok(json!({ "method": method, "action": payload.get("action"), "owner": payload.get("_active_owner_tab_id") }))
            }
        }

        assert!(is_dual_method_route("/local_sync"));
        assert!(is_cross_account_read_route("/local_sync"));
        assert!(!is_privileged_no_origin_route("/local_sync", &Method::GET));
        assert!(is_privileged_no_origin_route("/local_sync", &Method::POST));
        assert!(is_map_tab_route_allowed("/local_sync", &Method::GET, false, None));
        assert!(is_map_tab_route_allowed("/local_sync", &Method::POST, false, None));

        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            callbacks: Some(Arc::new(LocalSyncMock)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let ext_origin = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);

        // GET succeeds with Cache-Control: no-store and does NOT mark browser client active.
        let r_get = cli
            .get(format!("{base}/local_sync"))
            .header("Origin", &ext_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(r_get.status(), 200);
        assert!(
            r_get
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.contains("no-store"))
        );
        assert!(!srv.has_active_client(10.0));

        // DELETE rejected with 403.
        assert_eq!(
            cli.delete(format!("{base}/local_sync"))
                .header("Origin", &ext_origin)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // Map tab CANNOT mutate local filters.
        assert_eq!(
            cli.post(format!("{base}/local_sync"))
                .header("Origin", &ext_origin)
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({"action": "set_filters", "map_id": 2, "label_ids": [5]}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // Map tab ingest_snapshot succeeds and claims owner; secondary tab is ignored.
        let r1: Value = cli
            .post(format!("{base}/local_sync"))
            .header("Origin", &ext_origin)
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "ingest_snapshot",
                "tab_id": "tab_a",
                "provider": "hoyolab",
                "tab_visible": true,
                "tab_focused": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["owner"], "tab_a");
        assert!(srv.has_active_client(10.0));

        let r2: Value = cli
            .post(format!("{base}/local_sync"))
            .header("Origin", &ext_origin)
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "claim_flush_batch",
                "tab_id": "tab_b",
                "provider": "hoyolab",
                "tab_visible": false,
                "tab_focused": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r2["ignored_secondary_client"], true);

        // /set_autostart: GET rejected (403), privileged no-origin POST allowed, map-tab blocked.
        assert!(is_mutating_route("/set_autostart"));
        assert!(is_privileged_no_origin_route("/set_autostart", &Method::POST));
        assert!(!is_map_tab_route_allowed("/set_autostart", &Method::POST, false, None));
        assert_eq!(
            cli.get(format!("{base}/set_autostart"))
                .header("Origin", &ext_origin)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let r_auto: Value = cli
            .post(format!("{base}/set_autostart"))
            .header("Origin", &ext_origin)
            .json(&json!({"enabled": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_auto["ok"], false);
        assert_eq!(r_auto["reason"], "unconfigured");

        // Map tab with authoritative provider_id cannot spoof another provider.
        assert_eq!(
            cli.post(format!("{base}/local_sync"))
                .header("Origin", &ext_origin)
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({
                    "action": "ingest_snapshot",
                    "tab_id": "tab_a",
                    "provider_id": "kongying",
                    "provider": "hoyolab",
                    "tab_visible": true,
                    "tab_focused": true
                }))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        srv.stop().await;
    }

    #[tokio::test]
    async fn minimap_preview_route_enforces_get_origin_and_caller_tier() {
        assert!(is_read_only_route("/minimap_preview"));
        assert!(is_privileged_no_origin_route("/minimap_preview", &Method::GET));
        assert!(!is_map_tab_route_allowed("/minimap_preview", &Method::GET, false, None));

        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            diagnostic_service: Some(Arc::new(MockDiagnosticService)),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let ext_origin = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);

        // POST is forbidden (read-only GET route).
        assert_eq!(
            cli.post(format!("{base}/minimap_preview"))
                .header("Origin", &ext_origin)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // map-tab caller tier is forbidden on /minimap_preview.
        assert_eq!(
            cli.get(format!("{base}/minimap_preview"))
                .header("Origin", &ext_origin)
                .header("X-GH-Caller-Tier", "map-tab")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // Untrusted web Origin is forbidden.
        assert_eq!(
            cli.get(format!("{base}/minimap_preview"))
                .header("Origin", "https://evil.example")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // Trusted extension Origin GET succeeds with preview payload.
        let ok_resp = cli
            .get(format!("{base}/minimap_preview"))
            .header("Origin", &ext_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let body: Value = ok_resp.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["available"], true);
        assert_eq!(body["width"], 128);
        assert_eq!(body["height"], 128);
        assert_eq!(body["png_base64"], "iVBORw0KGgo=");

        srv.stop().await;
    }

    #[tokio::test]
    async fn poll_pre_serialized_bytes_match_poll_envelope_wire_parity() {
        use gh_core::protocol::PollEnvelope;

        // 1. Direct wire-level JSON equivalence for PollEnvelope::heartbeat (including `script_version`)
        //    and PollEnvelope::shutdown.
        let hb_bytes = heartbeat_bytes(42);
        let hb_parsed: Value = serde_json::from_slice(&hb_bytes).expect("valid heartbeat JSON");
        let hb_expected = serde_json::to_value(PollEnvelope::heartbeat(42)).unwrap();
        assert_eq!(hb_parsed, hb_expected);
        assert_eq!(hb_parsed["script_version"], gh_core::SCRIPT_VERSION);

        let shutdown_static = Bytes::from_static(br#"{"type":"SHUTDOWN"}"#);
        let shutdown_parsed: Value = serde_json::from_slice(&shutdown_static).unwrap();
        assert_eq!(
            shutdown_parsed,
            serde_json::to_value(PollEnvelope::shutdown()).unwrap()
        );

        // 2. End-to-end /poll?since= delivery across heartbeat, normal event, ephemeral event, and shutdown.
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(250),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Normal buffered event -> stamps _seq and matches /poll?since=0
        srv.broadcast(json!({"type": "NAV_PING", "n": 1}), false, false);
        let norm: Value = cli
            .get(format!("{base}/poll?since=0"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(norm["type"], "NAV_PING");
        assert_eq!(norm["n"], 1);
        let seq1 = norm["_seq"].as_u64().unwrap();
        assert_eq!(seq1, 1);

        // Initial heartbeat matches PollEnvelope::heartbeat(seq1)
        let hb_http: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb_http, serde_json::to_value(PollEnvelope::heartbeat(seq1)).unwrap());

        // Ephemeral events coalesce in place, keeping latest payload & higher _seq
        srv.broadcast(
            json!({"type": "SYNC_POS_TEST", "x": 10}),
            false,
            true,
        );
        srv.broadcast(
            json!({"type": "SYNC_POS_TEST", "x": 20}),
            false,
            true,
        );
        let eph: Value = cli
            .get(format!("{base}/poll?since={seq1}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(eph["type"], "SYNC_POS_TEST");
        assert_eq!(eph["x"], 20);
        assert!(eph["_seq"].as_u64().unwrap() > seq1);

        // Shutdown wakeup returns exact PollEnvelope::shutdown() wire payload
        let seq_now = srv.latest_seq();
        let shut_post = cli.post(format!("{base}/shutdown")).send().await.unwrap();
        assert_eq!(shut_post.status(), StatusCode::OK);
        let shut_poll: Value = cli
            .get(format!("{base}/poll?since={seq_now}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(shut_poll, serde_json::to_value(PollEnvelope::shutdown()).unwrap());

        srv.stop().await;
    }

    #[tokio::test]
    async fn poll_since_negative_delivers_latest_minimap_position_immediately() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_millis(250),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Before any position exists, since=-1 returns HEARTBEAT.
        let initial_hb: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(initial_hb["type"], "HEARTBEAT");
        assert_eq!(initial_hb["_seq"], 0);

        // Character stands still after first MINIMAP_POSITION, followed by another event.
        srv.broadcast_ephemeral(json!({
            "type": "MINIMAP_POSITION",
            "map_id": 2,
            "lat": 123.4,
            "lng": -456.7,
            "heading": 90.0,
        }));
        let tip_seq = srv.broadcast(
            json!({"type": "AUTO_SYNC_UPDATED", "auto_sync_m": true}),
            false,
            false,
        );
        assert_eq!(tip_seq, 2);

        // A newly opened or reloaded tab polling since=-1 gets the current position at once,
        // stamped with the current tip seq so it does not replay older durable events.
        for qs in ["since=-1", "since=-1&batch=1"] {
            let ev: Value = cli
                .get(format!("{base}/poll?{qs}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(ev["type"], "MINIMAP_POSITION", "query={qs} got {ev}");
            assert_eq!(ev["lat"], 123.4);
            assert_eq!(ev["lng"], -456.7);
            assert_eq!(ev["_seq"], tip_seq);
        }

        // Next poll at tip_seq does not replay seq 1 or seq 2.
        let next: Value = cli
            .get(format!("{base}/poll?since={tip_seq}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(next["type"], "HEARTBEAT");
        assert_eq!(next["_seq"], tip_seq);

        srv.stop().await;
    }

    #[tokio::test]
    async fn poll_since_ahead_of_server_seq_resyncs_immediately() {
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_secs(10),
            ..Default::default()
        });
        let port = srv.start().await.expect("start");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // New server starts at seq 0; an existing tab from before restart polls since=500.
        let t0 = Instant::now();
        let res0: Value = cli
            .get(format!("{base}/poll?since=500&batch=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "since > event_seq must respond immediately instead of waiting for poll_timeout (took {:?})",
            t0.elapsed()
        );
        assert_eq!(res0["type"], "HEARTBEAT");
        assert_eq!(res0["_seq"], 0);

        // After a new event arrives (seq=1), an old tab polling since=500 still resyncs at once,
        // without consuming the event for another tab polling since=0.
        let seq1 = srv.broadcast_ephemeral(json!({
            "type": "MINIMAP_POSITION",
            "map_id": 2,
            "lat": 10.0,
            "lng": 20.0,
        }));
        assert_eq!(seq1, 1);

        let t1 = Instant::now();
        let res1: Value = cli
            .get(format!("{base}/poll?since=500"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "since > event_seq must respond immediately at seq=1 (took {:?})",
            t1.elapsed()
        );
        assert_eq!(res1["type"], "HEARTBEAT");
        assert_eq!(res1["_seq"], seq1);

        // Second tab at since=0 still receives seq1 losslessly.
        let tab2: Value = cli
            .get(format!("{base}/poll?since=0"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tab2["type"], "MINIMAP_POSITION");
        assert_eq!(tab2["_seq"], seq1);

        srv.stop().await;
    }

    #[tokio::test]
    async fn shutdown_answers_waiting_and_subsequent_polls_with_shutdown_within_budget() {
        // 1. POST /shutdown must wake already-waiting polls AND answer subsequent polls arriving
        //    after a busy-PC delay (> 10 ms) with SHUTDOWN, while still exiting within 1.5 s.
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_secs(5),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let wait_seq = srv.latest_seq();
        let cli_w = cli.clone();
        let u_w = format!("{base}/poll?since={wait_seq}");
        let waiting = tokio::spawn(async move {
            cli_w
                .get(u_w)
                .send()
                .await
                .expect("waiting poll send")
                .json::<Value>()
                .await
                .expect("waiting poll json")
        });
        let dl = Instant::now() + Duration::from_secs(5);
        while srv.active_poll_waiters() < 1 {
            assert!(Instant::now() < dl, "timed out waiting for poller to park");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let t_shut = Instant::now();
        let shut_resp = cli.post(format!("{base}/shutdown")).send().await.unwrap();
        assert_eq!(shut_resp.status(), StatusCode::OK);

        let ev_wait = waiting.await.expect("waiting poll task");
        assert_eq!(ev_wait["type"], "SHUTDOWN");

        // Simulate busy CPU delay (60 ms > old 10 ms grace) before next map tab polls.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let ev_next: Value = cli
            .get(format!("{base}/poll?since={wait_seq}"))
            .send()
            .await
            .expect("subsequent /poll after /shutdown must not reset/refuse")
            .json()
            .await
            .expect("subsequent /poll json");
        assert_eq!(ev_next["type"], "SHUTDOWN");

        let ev_neg: Value = cli
            .get(format!("{base}/poll?since=-1"))
            .send()
            .await
            .expect("since=-1 /poll after /shutdown must return SHUTDOWN")
            .json()
            .await
            .expect("since=-1 json");
        assert_eq!(ev_neg["type"], "SHUTDOWN");

        srv.stop().await;
        assert!(
            t_shut.elapsed() < Duration::from_millis(1500),
            "shutdown exceeded 1.5 s budget: {:?}",
            t_shut.elapsed()
        );

        // 2. Direct stop() (tray quit without POST /shutdown) must also answer a waiting poller
        //    and a map tab that starts its next poll shortly after stop() begins, within 1.5 s.
        let srv2 = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            poll_timeout: Duration::from_secs(5),
            ..Default::default()
        });
        let port2 = srv2.start().await.expect("start srv2");
        let base2 = format!("http://127.0.0.1:{port2}");

        let cli_w2 = cli.clone();
        let u_w2 = format!("{base2}/poll?since=0");
        let waiting2 = tokio::spawn(async move {
            cli_w2
                .get(u_w2)
                .send()
                .await
                .expect("srv2 waiting poll send")
                .json::<Value>()
                .await
                .expect("srv2 waiting poll json")
        });
        let dl2 = Instant::now() + Duration::from_secs(5);
        while srv2.active_poll_waiters() < 1 {
            assert!(Instant::now() < dl2, "timed out waiting for srv2 poller");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let cli_next2 = cli.clone();
        let u_next2 = format!("{base2}/poll?since=0");
        let next2 = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(35)).await;
            cli_next2
                .get(u_next2)
                .send()
                .await
                .expect("srv2 follow-up poll during stop() must receive SHUTDOWN")
                .json::<Value>()
                .await
                .expect("srv2 follow-up json")
        });

        let t_stop = Instant::now();
        srv2.stop().await;
        assert!(
            t_stop.elapsed() < Duration::from_millis(1500),
            "srv2 stop() exceeded 1.5 s budget: {:?}",
            t_stop.elapsed()
        );
        assert_eq!(waiting2.await.unwrap()["type"], "SHUTDOWN");
        assert_eq!(next2.await.unwrap()["type"], "SHUTDOWN");
    }

    #[tokio::test]
    async fn closing_last_tab_clears_active_client_and_adopt_offline_ops_enforces_security_gates() {
        type OwnerEvents = Arc<Mutex<Vec<(Option<String>, String)>>>;
        type ActionEvents = Arc<Mutex<Vec<(String, String)>>>;
        let owner_events: OwnerEvents = Arc::new(Mutex::new(Vec::new()));
        let seen_actions: ActionEvents = Arc::new(Mutex::new(Vec::new()));
        struct Cb {
            owners: OwnerEvents,
            actions: ActionEvents,
        }
        impl ServerCallbacks for Cb {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok(String::new()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_active_owner_change(&self, owner_tab_id: Option<&str>, provider_id: &str) {
                self.owners
                    .lock()
                    .unwrap()
                    .push((owner_tab_id.map(str::to_owned), provider_id.to_owned()));
            }
            fn on_local_sync(&self, _method: &str, payload: &Value) -> CoreResult<Value> {
                let action = payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let owner = payload
                    .get("_active_owner_tab_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                self.actions.lock().unwrap().push((action, owner));
                Ok(json!({ "ok": true }))
            }
        }
        let srv = SyncServer::new(SyncServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            callbacks: Some(Arc::new(Cb {
                owners: Arc::clone(&owner_events),
                actions: Arc::clone(&seen_actions),
            })),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // Tab becomes active via /tab_visibility -> server marks client active.
        let r_open = cli
            .post(format!("{base}/tab_visibility"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "tab_id": "tab-a",
                "provider_id": "hoyolab",
                "visible": true,
                "focused": true,
                "interacted": true,
                "closing": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_open.status(), StatusCode::OK);
        assert!(srv.has_active_client(10.0));

        // Closing the last tab must NOT reset the 10s poll timer: client becomes inactive instantly.
        let r_close = cli
            .post(format!("{base}/tab_visibility"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "tab_id": "tab-a",
                "provider_id": "hoyolab",
                "visible": false,
                "focused": false,
                "interacted": false,
                "closing": true,
                "no_tabs_remaining": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_close.status(), StatusCode::OK);
        assert!(
            !srv.has_active_client(10.0),
            "closing last tab must immediately clear has_active_client"
        );
        assert!(
            owner_events.lock().unwrap().iter().any(|(o, _)| o.is_none()),
            "closing last tab must notify on_active_owner_change(None, _)"
        );

        // adopt_offline_ops and discard_offline_ops enforce caller_is_map_tab provider mismatch and owner gate.
        let r_mismatch = cli
            .post(format!("{base}/local_sync"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "adopt_offline_ops",
                "tab_id": "tab-1",
                "provider_id": "hoyolab",
                "provider": "appsample",
                "account_hash": "abc12345"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_mismatch.status(), StatusCode::FORBIDDEN);

        let r_ok = cli
            .post(format!("{base}/local_sync"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "adopt_offline_ops",
                "tab_id": "tab-1",
                "provider_id": "hoyolab",
                "provider": "hoyolab",
                "account_hash": "abc12345",
                "tab_visible": true,
                "tab_focused": true,
                "_active_owner_tab_id": "spoofed-tab"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        let r_disc = cli
            .post(format!("{base}/local_sync"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "discard_offline_ops",
                "tab_id": "tab-1",
                "provider_id": "hoyolab",
                "provider": "hoyolab",
                "account_hash": "abc12345",
                "tab_visible": true,
                "tab_focused": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_disc.status(), StatusCode::OK);
        let recorded = seen_actions.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ("adopt_offline_ops".to_owned(), "tab-1".to_owned()),
                ("discard_offline_ops".to_owned(), "tab-1".to_owned()),
            ],
            "spoofed _active_owner_tab_id must be stripped and replaced with active owner"
        );
        srv.stop().await;
    }

    #[tokio::test]
    async fn waiter_guard_drop_notifies_disconnect_after_clear_client_poll() {
        type DisconnectEvents = Arc<Mutex<Vec<(Option<String>, String)>>>;
        struct DisconnectCb {
            events: DisconnectEvents,
        }
        impl ServerCallbacks for DisconnectCb {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok(String::new()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_active_owner_change(&self, owner_tab_id: Option<&str>, provider_id: &str) {
                self.events
                    .lock()
                    .unwrap()
                    .push((owner_tab_id.map(str::to_owned), provider_id.to_owned()));
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            ..Default::default()
        });
        srv.set_callbacks(Some(Arc::new(DisconnectCb {
            events: Arc::clone(&events),
        })));
        let _ = srv.inner.update_active_provider(Some("appsample"));

        // Simulate a live long-poll waiter while `/tab_visibility { closing: true, no_tabs_remaining: true }`
        // calls `clear_client_poll`, leaving `has_active_client` true until `WaiterGuard` drops.
        let guard = {
            let mut st = srv.inner.poll_state.lock().unwrap();
            let now = Instant::now();
            st.last_client_poll_ts = Some(now);
            st.last_map_tab_poll_ts = Some(now);
            st.active_waiters = 1;
            WaiterGuard {
                inner: Arc::clone(&srv.inner),
            }
        };
        clear_client_poll(&srv.inner);
        assert!(srv.has_active_client(10.0));
        assert!(srv.has_active_map_client(10.0));
        // Even if Popup calls `/status` before the final waiter drops, map-tab disconnect still fires.
        mark_client_poll(&srv.inner);
        drop(guard);
        assert!(!srv.has_active_map_client(10.0));

        // Wait briefly for the spawned blocking callback to fire.
        for _ in 0..40 {
            if !events.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![(None, "appsample".to_owned())],
            "dropping the final waiter after clear_client_poll must notify disconnect"
        );
    }

    #[tokio::test]
    async fn browser_network_service_lpac_peer_policy_and_restrictions() {
        let lpac_browser_ns = LoopbackPeerVerdict {
            pid: 5151,
            same_pid: false,
            same_user_sid: true,
            same_session: true,
            is_app_container: true,
            is_low_integrity: true,
            is_browser_network_service: true,
            peer_is_elevated: false,
            server_is_elevated: true,
            peer_is_sibling_host_exe: false,
        };
        let slot = Arc::new(Mutex::new(lpac_browser_ns));
        let slot_ref = Arc::clone(&slot);
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            peer_inspector: Some(Arc::new(move |_| Some(*slot_ref.lock().unwrap()))),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();
        let ext_origin = format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID);
        let worker_get = |path: &str| {
            cli.get(format!("{base}{path}"))
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
        };

        // LPAC Chromium NetworkService passes for pinned ChromeExtension Origin and MV3 SW GETs.
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .header("Origin", &ext_origin)
                .json(&json!({"active": true}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(worker_get("/status").send().await.unwrap().status(), 200);
        assert_eq!(worker_get("/poll?since=-1").send().await.unwrap().status(), 200);

        // Must STILL fail 403 for un-Origined POSTs, plain GETs, and /internal/firefox_token.
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .json(&json!({"active": false}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.post(format!("{base}/shutdown"))
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/status"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            worker_get("/internal/firefox_token")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/internal/firefox_token"))
                .header("Origin", &ext_origin)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // Arbitrary AppContainer (is_browser_network_service == false) stays blocked on all routes.
        *slot.lock().unwrap() = LoopbackPeerVerdict {
            is_browser_network_service: false,
            ..lpac_browser_ns
        };
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .header("Origin", &ext_origin)
                .json(&json!({"active": true}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(worker_get("/status").send().await.unwrap().status(), 403);

        // Cross-user or cross-session LPAC remains blocked even if flagged.
        *slot.lock().unwrap() = LoopbackPeerVerdict {
            same_user_sid: false,
            ..lpac_browser_ns
        };
        assert_eq!(worker_get("/status").send().await.unwrap().status(), 403);
        *slot.lock().unwrap() = LoopbackPeerVerdict {
            same_session: false,
            ..lpac_browser_ns
        };
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .header("Origin", &ext_origin)
                .json(&json!({"active": true}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        srv.stop().await;
    }

    #[tokio::test]
    async fn cross_account_sibling_host_can_fetch_firefox_token_and_control_server() {
        let sibling_host = LoopbackPeerVerdict {
            pid: 6161,
            same_pid: false,
            same_user_sid: false,
            same_session: true,
            is_app_container: false,
            is_low_integrity: false,
            is_browser_network_service: false,
            peer_is_elevated: false,
            server_is_elevated: true,
            peer_is_sibling_host_exe: true,
        };
        let slot = Arc::new(Mutex::new(sibling_host));
        let slot_ref = Arc::clone(&slot);
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            peer_inspector: Some(Arc::new(move |_| Some(*slot_ref.lock().unwrap()))),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        let tok_resp = cli
            .get(format!("{base}/internal/firefox_token"))
            .send()
            .await
            .unwrap();
        assert_eq!(tok_resp.status(), 200);
        let tok_body: Value = tok_resp.json().await.unwrap();
        assert_eq!(tok_body["ok"], true);
        assert!(tok_body["token"].as_str().is_some_and(|s| !s.is_empty()));

        assert_eq!(
            cli.get(format!("{base}/status"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            cli.post(format!("{base}/set_engine_state"))
                .json(&json!({"active": true}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        // Sensitive unrelated routes remain 403 for cross-account sibling host.
        assert_eq!(
            cli.post(format!("{base}/wish_url"))
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/minimap_preview"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        // /shutdown POST is allowed for same-session cross-account sibling host, denied off-session.
        let eval_shutdown = |verdict: LoopbackPeerVerdict| {
            evaluate_request_access(RequestAccessInput {
                host: Some("127.0.0.1:8765"),
                host_count: 1,
                origin: None,
                origin_count: 0,
                sec_fetch_site: None,
                sec_fetch_site_count: 0,
                sec_fetch_mode: None,
                sec_fetch_mode_count: 0,
                sec_fetch_dest: None,
                sec_fetch_dest_count: 0,
                acrm: None,
                acrm_count: 0,
                firefox_token: None,
                firefox_token_count: 0,
                expected_firefox_token: "tok",
                caller_tier: None,
                caller_tier_count: 0,
                method: &Method::POST,
                path: "/shutdown",
                is_options: false,
                expected_port: 8765,
                peer_verdict: Some(verdict),
                has_peer_inspector: true,
            })
        };
        assert!(eval_shutdown(sibling_host).is_ok());
        assert!(eval_shutdown(LoopbackPeerVerdict {
            same_session: false,
            ..sibling_host
        })
        .is_err());

        // Cross-session sibling host is rejected on live /internal/firefox_token as well.
        *slot.lock().unwrap() = LoopbackPeerVerdict {
            same_session: false,
            ..sibling_host
        };
        assert_eq!(
            cli.get(format!("{base}/internal/firefox_token"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        srv.stop().await;
    }

    #[tokio::test]
    async fn map_client_liveness_multi_browser_close_and_ack_flush_exemption() {
        type AckCalls = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;
        struct LocalSyncTestCb {
            calls: AckCalls,
        }
        impl ServerCallbacks for LocalSyncTestCb {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok(String::new()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_local_sync(&self, _method: &str, payload: &Value) -> CoreResult<Value> {
                let action = payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tab = payload
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let active_owner = payload
                    .get("_active_owner_tab_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.calls.lock().unwrap().push((action, tab, active_owner));
                Ok(json!({ "ok": true, "acked": true }))
            }
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            callbacks: Some(Arc::new(LocalSyncTestCb {
                calls: Arc::clone(&calls),
            })),
            ..Default::default()
        });
        let port = srv.start().await.expect("start sync server");
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. Popup `/status` flips `has_active_client` but MUST NOT flip `has_active_map_client`.
        assert!(!srv.has_active_client(10.0));
        assert!(!srv.has_active_map_client(10.0));
        assert_eq!(
            cli.get(format!("{base}/status"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(srv.has_active_client(10.0));
        assert!(
            !srv.has_active_map_client(10.0),
            "Popup /status must not mark has_active_map_client active"
        );

        // 2. Multi-browser: Browser A (`tab-a`) and Browser B (`tab-b`) both open map tabs.
        for (tid, focused) in [("tab-a", true), ("tab-b", false)] {
            assert_eq!(
                cli.post(format!("{base}/tab_visibility"))
                    .header("X-GH-Caller-Tier", "map-tab")
                    .json(&json!({
                        "tab_id": tid,
                        "provider_id": "hoyolab",
                        "visible": true,
                        "focused": focused,
                        "interacted": focused,
                        "closing": false
                    }))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                200
            );
        }
        assert!(srv.has_active_map_client(10.0));

        // Closing Browser A's last map tab sends `no_tabs_remaining: true`, but Browser B's `tab-b`
        // is still registered -> MUST NOT clear live map-client state.
        assert_eq!(
            cli.post(format!("{base}/tab_visibility"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({
                    "tab_id": "tab-a",
                    "provider_id": "hoyolab",
                    "visible": false,
                    "focused": false,
                    "closing": true,
                    "no_tabs_remaining": true
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(
            srv.has_active_map_client(10.0),
            "closing Browser A's last tab must not disconnect active Browser B"
        );

        // 3. `ack_flush_batch` multi-tab exemption: `tab-b` is active owner; `tab-a` flushes and
        // sends `ack_flush_batch` after owner switched to `tab-b` -> must NOT be rejected.
        assert_eq!(
            cli.post(format!("{base}/tab_visibility"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({
                    "tab_id": "tab-b",
                    "provider_id": "hoyolab",
                    "visible": true,
                    "focused": true,
                    "interacted": true,
                    "closing": false
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        // Secondary `tab-a` claiming a new batch is still rejected.
        let r_claim: Value = cli
            .post(format!("{base}/local_sync"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "claim_flush_batch",
                "tab_id": "tab-a",
                "provider_id": "hoyolab",
                "provider": "hoyolab",
                "tab_visible": false,
                "tab_focused": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_claim["ignored_secondary_client"], true);

        // Secondary `tab-a` acking an in-flight flush batch MUST succeed without clobbering owner.
        let r_ack: Value = cli
            .post(format!("{base}/local_sync"))
            .header("X-GH-Caller-Tier", "map-tab")
            .json(&json!({
                "action": "ack_flush_batch",
                "tab_id": "tab-a",
                "lease_id": "lease-123",
                "provider_id": "hoyolab",
                "provider": "hoyolab",
                "tab_visible": false,
                "tab_focused": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r_ack["ok"], true);
        assert_eq!(r_ack["acked"], true);
        assert!(r_ack.get("ignored_secondary_client").is_none());
        assert_eq!(
            *calls.lock().unwrap(),
            vec![("ack_flush_batch".to_owned(), Some("tab-a".to_owned()), None)]
        );
        assert_eq!(
            srv.inner.current_owner_snapshot(Instant::now()).map(|(t, _)| t),
            Some("tab-b".to_owned()),
            "ack_flush_batch must not steal ownership back from tab-b"
        );

        // Now closing Browser B's last tab empties `tab_visibility` and clears map-client state.
        assert_eq!(
            cli.post(format!("{base}/tab_visibility"))
                .header("X-GH-Caller-Tier", "map-tab")
                .json(&json!({
                    "tab_id": "tab-b",
                    "provider_id": "hoyolab",
                    "visible": false,
                    "focused": false,
                    "closing": true,
                    "no_tabs_remaining": true
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert!(!srv.has_active_map_client(10.0));

        srv.stop().await;
    }

    #[tokio::test]
    async fn video_follow_frame_route_enforces_post_only_map_tab_block_and_size_cap() {
        struct VfCb;
        impl ServerCallbacks for VfCb {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok(String::new()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_video_follow_frame(&self, meta: &Value, jpeg_bytes: &[u8]) -> CoreResult<Value> {
                Ok(json!({
                    "ok": true,
                    "enabled": true,
                    "action": "none",
                    "state": "watching",
                    "tab_id": meta["tab_id"],
                    "browser_id": meta["browser_id"],
                    "bytes": jpeg_bytes.len(),
                }))
            }
        }

        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            callbacks: Some(Arc::new(VfCb)),
            ..Default::default()
        });
        let port = srv.start().await.unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. Non-POST rejected with 403 Forbidden.
        let r_get = cli.get(format!("{base}/video_follow_frame")).send().await.unwrap();
        assert_eq!(r_get.status(), 403);

        // 2. Map-tab caller tier rejected with 403 Forbidden.
        let r_map = cli
            .post(format!("{base}/video_follow_frame?tab_id=7"))
            .header("X-GH-Caller-Tier", "map-tab")
            .body(vec![0xFFu8, 0xD8, 0xFF, 0xD9])
            .send()
            .await
            .unwrap();
        assert_eq!(r_map.status(), 403);

        // 3. Oversized body (> VIDEO_FOLLOW_FRAME_MAX_BYTES) rejected with 413 Payload Too Large.
        let r_big = cli
            .post(format!("{base}/video_follow_frame?tab_id=7"))
            .body(vec![0u8; VIDEO_FOLLOW_FRAME_MAX_BYTES + 128])
            .send()
            .await
            .unwrap();
        assert_eq!(r_big.status(), 413);

        // 4. Valid POST passes query metadata (including browser_id) and bytes to callback cleanly.
        let r_ok = cli
            .post(format!(
                "{base}/video_follow_frame?tab_id=42&browser_id=br-chrome-1&paused=true&manual_resume=false&cut=true"
            ))
            .body(vec![1u8; 64])
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), 200);
        let body: Value = r_ok.json().await.unwrap();
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["tab_id"], json!(42));
        assert_eq!(body["browser_id"], json!("br-chrome-1"));
        assert_eq!(body["bytes"], json!(64));

        srv.stop().await;
    }

    #[tokio::test]
    async fn video_follow_ws_enforces_security_and_relays_bidirectional_commands() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let received = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let disconnected = Arc::new(Mutex::new(Vec::<String>::new()));

        struct WsCb {
            received: Arc<Mutex<Vec<(String, Value)>>>,
            disconnected: Arc<Mutex<Vec<String>>>,
        }
        impl ServerCallbacks for WsCb {
            fn get_status_overrides(&self) -> Value { json!({}) }
            fn on_engine_state_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_auto_sync_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_single_monitor_change(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_action_feedback(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_quick_switch(&self) -> CoreResult<String> { Ok(String::new()) }
            fn on_shutdown(&self) {}
            fn on_set_hotkeys(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_language(&self, _l: &str) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_minimap_tracking(&self, enabled: bool) -> CoreResult<bool> { Ok(enabled) }
            fn on_set_nav_hud(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_set_audio(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_nearby_pins(&self, _p: &Value) -> CoreResult<usize> { Ok(0) }
            fn on_nav_command(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_plan_tsp_route(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_lan_companion(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_launch_borderless(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_cross_map_export(&self, _p: &Value) -> CoreResult<Value> { Ok(json!({})) }
            fn on_video_follow_ws_message(&self, browser_id: &str, msg: &Value) {
                self.received.lock().unwrap().push((browser_id.to_owned(), msg.clone()));
            }
            fn on_video_follow_ws_disconnect(&self, browser_id: &str) {
                self.disconnected.lock().unwrap().push(browser_id.to_owned());
            }
        }

        let srv = SyncServer::new(SyncServerConfig {
            port: 0,
            callbacks: Some(Arc::new(WsCb {
                received: Arc::clone(&received),
                disconnected: Arc::clone(&disconnected),
            })),
            ..Default::default()
        });
        let port = srv.start().await.unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let cli = reqwest::Client::new();

        // 1. POST rejected with 403; map-tab caller rejected with 403; untrusted origin rejected with 403.
        assert_eq!(cli.post(format!("{base}/ws/video_follow")).send().await.unwrap().status(), 403);
        assert_eq!(
            cli.get(format!("{base}/ws/video_follow"))
                .header("X-GH-Caller-Tier", "map-tab")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/ws/video_follow"))
                .header("Origin", "https://evil.example")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            cli.get(format!("{base}/ws/video_follow"))
                .header("Origin", "moz-extension://12345678-1234-1234-1234-123456789abc")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        // Plain HTTP GET without Upgrade returns 426 Upgrade Required with Cache-Control: no-store.
        let r_426 = cli
            .get(format!("{base}/ws/video_follow"))
            .header("Origin", format!("chrome-extension://{}", gh_core::PINNED_EXTENSION_ID))
            .send()
            .await
            .unwrap();
        assert_eq!(r_426.status(), 426);
        assert_eq!(
            r_426
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store, private")
        );

        // Firefox moz-extension:// Origin with valid ?firefox_token= succeeds (101).
        let ff_tok = srv.inner.firefox_auth_token.clone();
        let mut ff_tcp = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let ff_req = format!(
            "GET /ws/video_follow?browser_id=br-ff-1&firefox_token={ff_tok} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Origin: moz-extension://12345678-1234-1234-1234-123456789abc\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        ff_tcp.write_all(ff_req.as_bytes()).await.unwrap();
        let mut ff_hdr = Vec::new();
        let mut ff_tmp = [0u8; 256];
        loop {
            let n = ff_tcp.read(&mut ff_tmp).await.unwrap();
            assert!(n > 0);
            ff_hdr.extend_from_slice(&ff_tmp[..n]);
            if ff_hdr.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        assert!(
            String::from_utf8_lossy(&ff_hdr).starts_with("HTTP/1.1 101"),
            "Firefox WS with valid ?firefox_token= must upgrade cleanly"
        );
        drop(ff_tcp);
        // The callback comes after the client count drops, on another thread: wait for the callback itself.
        for _ in 0..500 {
            if !disconnected.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::mem::take(&mut *disconnected.lock().unwrap()), ["br-ff-1"]);

        // 2. Real RFC 6455 WebSocket handshake with pinned Chrome extension Origin succeeds (101)
        //    and preserves Connection: upgrade (never overwritten by Connection: close).
        let mut tcp = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
        let req_str = format!(
            "GET /ws/video_follow?browser_id=br-ws-1 HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Origin: chrome-extension://{}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n",
            gh_core::PINNED_EXTENSION_ID
        );
        tcp.write_all(req_str.as_bytes()).await.unwrap();
        let mut hdr_buf = Vec::new();
        let mut tmp = [0u8; 512];
        let hdr_end = loop {
            let n = tcp.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF before 101");
            hdr_buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = hdr_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let hdr_text = String::from_utf8_lossy(&hdr_buf[..hdr_end]);
        assert!(hdr_text.starts_with("HTTP/1.1 101"), "expected 101, got: {hdr_text}");
        assert!(
            !hdr_text.to_ascii_lowercase().contains("connection: close"),
            "WS 101 response must not overwrite Connection: upgrade with close: {hdr_text}"
        );

        // Wait until active WS client counter reaches 1, then push a command from Rust -> client.
        for _ in 0..500 {
            if srv.video_follow_ws_client_count() >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(srv.video_follow_ws_client_count(), 1);
        let pushed = srv.push_video_follow_ws_cmd(&json!({"type": "VIDEO_FOLLOW_CMD", "action": "seek_to", "time_s": 55.0}));
        assert_eq!(pushed, 1);

        // Send a masked RFC 6455 text frame from client -> Rust callback.
        let payload = br#"{"type":"telemetry","tab_id":42,"current_time_s":12.5,"duration_s":600.0}"#;
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut frame = vec![0x81u8, 0x80 | (payload.len() as u8)];
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        tcp.write_all(&frame).await.unwrap();

        let mut got_tel = false;
        for _ in 0..500 {
            if !received.lock().unwrap().is_empty() {
                got_tel = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(got_tel, "expected server callback to receive WS telemetry");
        {
            let rec = received.lock().unwrap();
            assert_eq!(rec[0].0, "br-ws-1");
            assert_eq!(rec[0].1["tab_id"], json!(42));
        }

        // Drop client socket -> disconnect callback fires cleanly and client count drops to 0.
        drop(tcp);
        for _ in 0..500 {
            if srv.video_follow_ws_client_count() == 0 && !disconnected.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(srv.video_follow_ws_client_count(), 0);
        assert_eq!(disconnected.lock().unwrap().as_slice(), &["br-ws-1".to_owned()]);

        srv.stop().await;
    }
}
