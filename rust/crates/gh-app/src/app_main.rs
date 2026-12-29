//! The whole desktop app: wires `gh-core`, `gh-win32`, `gh-net`, `gh-cv` and `gh-hud` together.
//! `GenshinHelper.exe` runs it as is; `gh-sim play-host` runs the same code against a recorded
//! game through [`RunOverrides`].

use clap::Parser;
use crate::callbacks::{
    AppConflictAdvisor, AppServerCallbacks, prefetch_startup_labels_if_online,
};
use crate::capture_backend::FrameCapturer;
use crate::config_watcher::run_config_watcher;
use crate::diagnostics::{self, DiagnosticManager};
use crate::log_buffer::LogRingBuffer;
use crate::minimap_recorder::MinimapRecorder;
use crate::mmap_view;
use crate::session_recorder::{
    DEFAULT_SESSION_FPS, SessionCodec, SessionRecorder, SessionRecorderConfig,
    validate_ffmpeg_path,
};
use crate::state::{
    AppState, GameState, HotkeySuppressContext, NavMarkConfirm, RouteState,
    TrackingPerfCounters, WINDOW_TITLES, get_hotkey_field,
};
use crate::tracking_loop::run_tracking_loop;
use crate::tracking_stack::{TrackingStackOptions, build_tracking_stack};
use crate::updater::AppUpdater;
use gh_core::assets::{EnsureDataOptions, REQUIRED_ASSETS, ensure_data_ready};
use gh_core::config::AppConfig;
use gh_core::i18n::{get_language, set_language, t};
use gh_core::map_bridge::PerMapAffineRegistry;
use gh_core::nav_controller::NavigationController;
use gh_core::paths::{AppPaths, RuntimeMode};
use gh_core::traits::{ConflictAdvisor, DiagnosticService, OcrProvider, ServerCallbacks};
use gh_core::{APP_VERSION, CoreResult, DEFAULT_SYNC_HOST};
use gh_hud::mmap_overlay::MMapOverlayController;
use gh_hud::nav_hud::{GuideZoomMode, HudPalette, NavHudConfig, NavMiniHud, PositionMode};
use gh_hud::toast::HudToastOverlay;
use gh_net::hoyolab_sync::{
    HoyolabSyncClient, StartupUpdateOutcome, check_and_apply_startup_update,
};
use gh_net::lan_companion::{LanCompanionConfig, LanCompanionServer};
use gh_net::pin_guide::{HoYoLABLabelCatalog, LabelCatalogConfig, PinGuideConfig, PinGuideFetcher, PinIconCache};
use gh_net::sync_server::{HOTKEY_ACTIONS, SyncServer, SyncServerConfig};
use gh_win32::audio::AudioFeedback;
use gh_win32::capture::{DIB_POOL_SLOTS, ScreenCapturer};
use gh_win32::game_settings::GenshinDisplayPrefs;
use gh_win32::gamepad::GamepadManager;
use gh_win32::hotkey::UnifiedHotkeyManager;
use gh_win32::hotkey_conflicts::HotkeyConflictAdvisor;
use gh_win32::locale::Win32LocaleProvider;
use gh_win32::runtime::SingleInstanceMutex;
use gh_win32::tray::{SystemTrayApp, TrayCallbacks};
use gh_win32::win_ocr::WindowsOcrService;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
#[cfg(windows)]
use windows::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
#[cfg(windows)]
use windows::core::{PCWSTR, w};

fn clone_slot<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "GenshinHelper",
    version = APP_VERSION,
    about = "Genshin Impact Exploration & HoYoLAB Auto-Sync Tool"
)]
pub struct CliArgs {
    /// Disable Windows System Tray icon
    #[arg(long)]
    pub no_tray: bool,

    /// Start in Standby mode (0% CPU until awakened)
    #[arg(long)]
    pub standby: bool,

    /// Start silently in background tray
    #[arg(long)]
    pub minimized: bool,

    /// Sync/hydrate HoYoLAB map datasets into the data directory and exit
    #[arg(long)]
    pub sync_data: bool,

    /// Losslessly record SECONDS of in-game minimap/HUD frames (30 fps)
    #[arg(long, value_name = "SECONDS", default_value_t = 0.0)]
    pub record_minimap: f64,

    /// Dev-only hidden lossless full-frame gameplay session recorder (requires explicit --ffmpeg).
    /// Pass without a number (`--record-session`) for unlimited manual-stop recording, or with
    /// SECONDS (`--record-session 90`) to auto-stop after real elapsed seconds.
    #[arg(
        long,
        value_name = "SECONDS",
        num_args = 0..=1,
        default_missing_value = "0",
        hide = true
    )]
    pub record_session: Option<f64>,

    /// Target FPS for --record-session (default 20 fps matching minimap full-step cadence)
    #[arg(long, value_name = "FPS", default_value_t = DEFAULT_SESSION_FPS, hide = true)]
    pub record_fps: f64,

    /// Lossless RGB codec for --record-session: libx264rgb (default) or ffv1
    #[arg(long, value_name = "CODEC", default_value = "libx264rgb", hide = true)]
    pub record_codec: String,

    /// Explicit absolute path to ffmpeg.exe for --record-session (never resolved via PATH)
    #[arg(long, value_name = "ABS_PATH", hide = true)]
    pub ffmpeg: Option<PathBuf>,

    /// Dev-only toggle hotkey to start/stop --record-session (default alt+f8, off NVIDIA Alt+F9)
    #[arg(long, value_name = "COMBO", default_value = "alt+f8", hide = true)]
    pub record_hotkey: String,

    /// Override Sync Server bind port (`AppConfig.ws_port`)
    #[arg(long)]
    pub port: Option<u16>,

    /// Override LAN Companion port (`AppConfig.lan_companion_port`)
    #[arg(long)]
    pub lan_port: Option<u16>,

    /// Override explicit `config.json` path
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Skip acquiring the Win32 single-instance mutex
    #[arg(long)]
    pub no_mutex: bool,

    /// Disable automatic UAC elevation prompt on startup
    #[arg(long)]
    pub no_elevate: bool,
}

fn env_flag_truthy(val: Option<&str>) -> bool {
    val.map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn should_auto_elevate(args: &CliArgs, env_no_elevate: bool, is_elevated: bool) -> bool {
    !is_elevated && !args.no_elevate && !args.no_tray && !args.sync_data && !env_no_elevate
}

#[cfg(windows)]
const HOST_EXE_NAME: &str = "GenshinHelperHost.exe";
#[cfg(not(windows))]
const HOST_EXE_NAME: &str = "GenshinHelperHost";

#[cfg(not(windows))]
pub(crate) fn open_shell_target(target: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(windows)]
pub(crate) fn open_shell_target(target: &str) {
    if let Some(desk) = gh_win32::virtual_desktop::active() {
        desk.on_open(target);
        return;
    }
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated for the duration of `ShellExecuteW`.
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn run_sync_data_mode(paths: &AppPaths, cfg: &AppConfig) -> CoreResult<()> {
    let target_dir = if paths.mode == RuntimeMode::Dev
        && let Some(ref dev_dir) = paths.dev_data_dir
    {
        dev_dir.clone()
    } else {
        paths.data_dir.clone()
    };
    let client = HoyolabSyncClient::new();
    let out = client.sync_to_directory_with_cfg(&target_dir, &cfg.hoyolab_sync, None, None)?;
    tracing::info!("[--sync-data] Hydrated map datasets into {}", out.display());
    Ok(())
}

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub type OnReady = Box<dyn FnOnce(Arc<AppState>, TrayCallbacks) + Send>;

/// What `gh-sim play-host` replaces around the app. The shipped exe always uses the default.
#[derive(Default)]
pub struct RunOverrides {
    /// Game picture source instead of the real screen.
    pub capturer: Option<Arc<dyn FrameCapturer>>,
    /// Game settings instead of the ones in this PC's registry.
    pub game_display_prefs: Option<GenshinDisplayPrefs>,
    /// Called once everything is running.
    pub on_ready: Option<OnReady>,
}

pub fn run_from_cli() {
    run(CliArgs::parse(), RunOverrides::default());
}

/// Scales the global CV rayon worker count by logical CPUs so weak machines keep cores free for the game.
pub fn compute_cv_rayon_threads(logical_cpus: usize) -> usize {
    match logical_cpus {
        0..=2 => 1,
        3..=6 => 2,
        7..=12 => 3,
        _ => 4,
    }
}

pub fn run(args: CliArgs, overrides: RunOverrides) {
    gh_core::register_thread_priority_hook(gh_win32::runtime::set_current_thread_priority);
    let rayon_threads = std::thread::available_parallelism()
        .map(|n| compute_cv_rayon_threads(n.get()))
        .unwrap_or(1);
    let _ = gh_cv::rayon::ThreadPoolBuilder::new()
        .num_threads(rayon_threads)
        .thread_name(|i| format!("gh-cv-rayon-{i}"))
        .start_handler(|_| gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal))
        .build_global();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .on_thread_start(|| gh_core::apply_worker_priority(gh_core::WorkerPriority::BelowNormal))
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async_main(args, overrides));
}

async fn async_main(args: CliArgs, overrides: RunOverrides) {
    let log_buffer = LogRingBuffer::default();
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer())
        .with(log_buffer.clone())
        .try_init();

    let session_rec_spec = if let Some(raw_secs) = args.record_session {
        let ffmpeg_abs = match validate_ffmpeg_path(args.ffmpeg.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                tracing::error!("[--record-session] {err}");
                std::process::exit(2);
            }
        };
        let codec = match SessionCodec::parse(&args.record_codec) {
            Ok(c) => c,
            Err(err) => {
                tracing::error!("[--record-session] {err}");
                std::process::exit(2);
            }
        };
        Some((raw_secs.max(0.0), ffmpeg_abs, codec))
    } else {
        None
    };

    let env_no_elevate = env_flag_truthy(std::env::var("GH_NO_ELEVATE").ok().as_deref());
    if should_auto_elevate(
        &args,
        env_no_elevate,
        gh_win32::game_settings::is_process_elevated(),
    ) && gh_win32::game_settings::relaunch_current_exe_elevated(&["--no-elevate"])
    {
        return;
    }

    let elevated = gh_win32::game_settings::is_process_elevated();
    let redirection_trust_enabled = gh_win32::game_settings::enable_redirection_trust_policy();
    if elevated && !redirection_trust_enabled {
        tracing::warn!(
            "[Startup] ProcessRedirectionTrustPolicy unsupported/failed while running elevated; NTFS junction defense relies on userland no-follow checks."
        );
    }
    let paths = AppPaths::resolve();
    let config_path = args.config.clone().unwrap_or_else(|| paths.config_path.clone());
    let mut cfg = AppConfig::load_or_create(&config_path);
    let disk_ports = (cfg.ws_port, cfg.lan_companion_port);
    let cli_port = args.port.filter(|&p| p > 0);
    let cli_lan_port = args.lan_port.filter(|&lp| lp > 0);
    if let Some(p) = cli_port {
        cfg.ws_port = p;
    }
    if let Some(lp) = cli_lan_port {
        cfg.lan_companion_port = lp;
    }

    set_language(Some(&cfg.language), Some(&Win32LocaleProvider::new()));

    if args.sync_data {
        if let Err(err) = run_sync_data_mode(&paths, &cfg) {
            tracing::error!("[--sync-data] Failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    let _mutex_guard = if args.no_mutex {
        None
    } else {
        match SingleInstanceMutex::acquire_for_port(cfg.ws_port) {
            Ok(Some(g)) => Some(g),
            Ok(None) => {
                tracing::info!("Another GenshinHelper instance is already running. Exiting.");
                return;
            }
            Err(err) => {
                tracing::warn!("SingleInstanceMutex warning: {err}; continuing anyway.");
                None
            }
        }
    };

    let sync_client = HoyolabSyncClient::new();
    let offline_mode = !cfg.hoyolab_sync.auto_check_on_startup
        || cfg
            .hoyolab_sync
            .auto_update_mode
            .eq_ignore_ascii_case("off");
    let ensure_opts = EnsureDataOptions {
        cache_dir: Some(&paths.data_dir),
        fallback_bundle_dir: paths.dev_data_dir.as_deref(),
        required_assets: &REQUIRED_ASSETS,
        auto_sync: !offline_mode,
        sync_cfg: &cfg.hoyolab_sync,
    };
    let initial_data_ready = match ensure_data_ready(&ensure_opts, Some(&sync_client)) {
        Ok(dir) => {
            tracing::info!("[Startup] Map data ready: {}", dir.display());
            true
        }
        Err(err) => {
            tracing::warn!("[Startup] Map data hydration skipped/incomplete ({err}); using available assets.");
            false
        }
    };

    let game_display_prefs = overrides
        .game_display_prefs
        .or_else(gh_win32::game_settings::read_genshin_display_prefs);
    if let Some(ref prefs) = game_display_prefs {
        tracing::info!(
            "[Startup] Game display prefs (read-only, non-PII): ocr_lang={:?}, minimap_follow_view={:?}, gamma={:?}, gamma_non_default={}, custom_map_vk={:?}",
            prefs.bcp47_ocr_tag(),
            prefs.minimap_is_follow_view(),
            prefs.gamma_value,
            prefs.gamma_is_non_default(),
            prefs.map_open_vk,
        );
    }

    let capturer: Arc<dyn FrameCapturer> = overrides
        .capturer
        .unwrap_or_else(|| Arc::new(ScreenCapturer::new(DIB_POOL_SLOTS)));
    let ocr: Option<Arc<dyn OcrProvider>> = game_display_prefs
        .as_ref()
        .and_then(|p| p.bcp47_ocr_tag())
        .and_then(|tag| WindowsOcrService::try_with_language(tag).ok())
        .or_else(|| WindowsOcrService::try_new().ok())
        .map(|s| Arc::new(s) as Arc<dyn OcrProvider>);
    let mut stack = build_tracking_stack(TrackingStackOptions::for_live(&paths, offline_mode, ocr))
        .expect("build_tracking_stack init");
    if let Some(follow_view) = game_display_prefs
        .as_ref()
        .and_then(|p| p.minimap_is_follow_view())
    {
        stack.minimap_tracker.set_initial_minimap_mode(if follow_view {
            gh_cv::minimap_tracker::MinimapMode::FollowView
        } else {
            gh_cv::minimap_tracker::MinimapMode::LockDirection
        });
    }
    let locator = stack.locator;
    let maps_db = stack.maps_db;
    let hd_provider = stack.hd_provider;
    let ug_provider = stack.ug_provider;
    let minimap_tracker = stack.minimap_tracker;
    let state_machine = stack.state_machine;
    let loaded_data_dir = stack.data_dir;
    let loaded_data_source = stack.data_source;

    let lan_bind_host = gh_net::lan_companion::resolve_lan_bind_host(
        std::env::var("GH_LAN_BIND_HOST").ok().as_deref(),
    );
    let lan_companion = Arc::new(LanCompanionServer::new(LanCompanionConfig {
        host: lan_bind_host,
        port: cfg.lan_companion_port,
        ..Default::default()
    }));
    lan_companion.set_host_runtime(tokio::runtime::Handle::current());
    let self_pid = std::process::id();
    let server_is_elevated = gh_win32::game_settings::is_process_elevated();
    let expected_host_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(HOST_EXE_NAME)))
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    let peer_cache = Arc::new(Mutex::new(PeerInspectorCache::new(
        64,
        Duration::from_secs(10),
    )));
    let foreign_peer_cache: Mutex<Option<(u32, Instant, bool)>> = Mutex::new(None);
    let peer_inspector: gh_net::sync_server::LoopbackPeerInspector = std::sync::Arc::new(move |pid| {
        let now = Instant::now();
        let Some(ct) = gh_win32::peer_auth::query_process_creation_time(pid) else {
            // Windows denies opening processes of another account (standard user + separate admin
            // account at the UAC prompt). Only the logon session can be read; the short cache
            // keeps polling cheap without a creation time to detect PID reuse.
            let mut cached = foreign_peer_cache.lock().unwrap_or_else(|e| e.into_inner());
            let same_session = match *cached {
                Some((p, ts, s)) if p == pid && now.duration_since(ts) < FOREIGN_PEER_TTL => s,
                _ => {
                    let s = gh_win32::peer_auth::is_process_in_current_session(pid);
                    *cached = Some((pid, now, s));
                    s
                }
            };
            return Some(foreign_account_verdict(pid, same_session, server_is_elevated));
        };
        {
            let guard = peer_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(verdict) = guard.get_valid(pid, ct, now) {
                return Some(verdict);
            }
        }
        let info = gh_win32::peer_auth::inspect_process_identity(pid)?;
        if info.creation_time_100ns != Some(ct) {
            return None;
        }
        let peer_is_sibling_host_exe = match (info.exe_path.as_ref(), expected_host_exe.as_ref()) {
            (Some(peer_exe), Some(expected)) => {
                let canon_peer = std::fs::canonicalize(peer_exe).unwrap_or_else(|_| peer_exe.clone());
                canon_peer == *expected
                    || peer_exe
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&expected.to_string_lossy())
            }
            (Some(peer_exe), None) => peer_exe
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(HOST_EXE_NAME)),
            (None, _) => false,
        };
        let verdict = gh_net::sync_server::LoopbackPeerVerdict {
            pid,
            same_pid: pid == self_pid,
            same_user_sid: info.same_user_sid,
            same_session: info.same_user_sid
                || gh_win32::peer_auth::is_process_in_current_session(pid),
            is_app_container: info.is_app_container,
            is_low_integrity: info.is_low_integrity,
            peer_is_elevated: info.is_elevated,
            server_is_elevated,
            peer_is_sibling_host_exe,
        };
        {
            let mut guard = peer_cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(pid, ct, now, verdict);
        }
        Some(verdict)
    });
    let server = SyncServer::new(SyncServerConfig {
        host: DEFAULT_SYNC_HOST.to_owned(),
        port: cfg.ws_port,
        config: cfg.clone(),
        config_path: Some(config_path.clone()),
        diagnostics_dir: Some(paths.diagnostics_dir.clone()),
        lan_companion: Some(Arc::clone(&lan_companion)),
        peer_inspector: Some(peer_inspector),
        ..Default::default()
    });
    server.set_engine_active(!args.standby);

    let config_arc = Arc::new(RwLock::new(cfg.clone()));
    let audio = Arc::new(AudioFeedback::new(cfg.audio_enabled, cfg.audio_volume));
    audio.set_cues(cfg.audio_cues);
    let hud_toast = Arc::new(HudToastOverlay::new());
    hud_toast.set_capture_visible(cfg.nav_hud_capture_visible && session_rec_spec.is_none());
    if gh_hud::layered::is_hud_offscreen_env() {
        tracing::info!(
            "[Startup] HUD offscreen mode active (offset={:?})",
            gh_hud::layered::OFFSCREEN_TEST_OFFSET
        );
    }
    if gh_win32::runtime::is_desktop_sandbox_env() {
        tracing::info!(
            "[Startup] Desktop sandbox mode active (no window focus changes, no global input hooks)"
        );
    }
    let guide_fetcher = PinGuideFetcher::with_config(PinGuideConfig {
        lang_getter: Arc::new(get_language),
        cache_dir: Some(paths.cache_dir.join("pin_guides")),
        ..Default::default()
    });

    let label_hud_holder: Arc<Mutex<Option<Arc<NavMiniHud>>>> = Arc::new(Mutex::new(None));
    let label_hud_ref = Arc::clone(&label_hud_holder);
    let state_slot: Arc<Mutex<Option<Arc<AppState>>>> = Arc::new(Mutex::new(None));
    let state_slot_lbl = Arc::clone(&state_slot);
    let label_catalog = HoYoLABLabelCatalog::with_config(LabelCatalogConfig {
        cache_dir: Some(paths.cache_dir.clone()),
        on_loaded: Some(Arc::new(move |_, loaded_lang| {
            if let Some(hud) = clone_slot(&label_hud_ref) {
                hud.invalidate_render();
            }
            if get_language().eq_ignore_ascii_case(loaded_lang)
                && let Some(st) = clone_slot(&state_slot_lbl)
            {
                st.refresh_last_sync_localization(loaded_lang);
                st.push_lan_snapshot(true);
                st.refresh_world_map_if_open();
            }
        })),
        ..Default::default()
    });

    // Create NavMiniHud and UnifiedHotkeyManager before wrapping in AppState

    let suppress_ctx = Arc::new(HotkeySuppressContext::new(cfg.hotkey_suppress_conflicts));
    let suppress_ctx_hook = Arc::clone(&suppress_ctx);
    let hotkey_mgr = Arc::new(UnifiedHotkeyManager::new(
        cfg.hotkey_suppress_conflicts,
        Some(Arc::new(move |_act: &str| {
            suppress_ctx_hook.should_suppress()
        })),
    ));

    let state_slot_pos = Arc::clone(&state_slot);
    let state_slot_scale = Arc::clone(&state_slot);
    let catalog_for_hud = label_catalog.clone();
    let nav_hud = Arc::new(
        NavMiniHud::new(NavHudConfig {
            position_mode: PositionMode::from_str_lossy(&cfg.nav_hud_position),
            custom_pos: cfg.nav_hud_custom_pos,
            user_scale: cfg.nav_hud_scale,
            gamepad_mode: cfg.gamepad.hud_safe_area,
            lang: Some(get_language()),
            hotkey_label: hotkey_mgr.get_display_name("nav_mark"),
            guide_hotkey_label: hotkey_mgr.get_display_name("nav_guide"),
            layout_hotkey_label: hotkey_mgr.get_display_name("nav_layout"),
            capture_visible: cfg.nav_hud_capture_visible && session_rec_spec.is_none(),
            guide_zoom_mode: GuideZoomMode::from_str_lossy(&cfg.nav_hud_guide_zoom_mode),
            screen_offset: (0, 0),
        })
        .with_position_callback(Arc::new(move |mode, pos| {
            if let Some(st) = clone_slot(&state_slot_pos) {
                st.on_hud_position_changed(mode, pos);
            }
        }))
        .with_scale_callback(Arc::new(move |scale| {
            if let Some(st) = clone_slot(&state_slot_scale) {
                st.on_hud_scale_changed(scale);
            }
        }))
        .with_label_resolver(Arc::new(move |mid, lid, lang| {
            catalog_for_hud.get_label(mid, lid, Some(lang))
        })),
    );
    nav_hud.set_user_enabled(cfg.nav_hud_enabled);
    *label_hud_holder.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&nav_hud));

    let srv_for_diag = server.clone();
    let nav_snap_reader_slot: Arc<Mutex<Option<Arc<AppState>>>> = Arc::clone(&state_slot);
    let game_rect_reader_slot: Arc<Mutex<Option<Arc<AppState>>>> = Arc::clone(&state_slot);
    let env_health_reader_slot: Arc<Mutex<Option<Arc<AppState>>>> = Arc::clone(&state_slot);
    let minimap_ring = diagnostics::MinimapPreLostRingBuffer::default();
    let event_ring = diagnostics::RuntimeEventRing::default();
    let previous_session = diagnostics::record_session_start(&paths.cache_dir);
    if let Some(ref prev) = previous_session
        && prev.get("clean_exit").and_then(|v| v.as_bool()) == Some(false)
    {
        let ver = prev
            .get("app_version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let reason = prev
            .get("exit_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        event_ring.record(0.0, "prev_unclean_exit", &format!("ver={ver} reason={reason}"));
        tracing::warn!("[Startup] Previous session did not exit cleanly (ver={ver}, reason={reason})");
    }
    let diagnostics = Arc::new(
        DiagnosticManager::new(
            paths.clone(),
            Arc::clone(&capturer),
            Some(Arc::clone(&locator)),
            Arc::clone(&config_arc),
            Arc::new(move || srv_for_diag.last_browser_state()),
            Arc::new(move || {
                clone_slot(&nav_snap_reader_slot).and_then(|st| st.build_nav_diag_snapshot_json())
            }),
            Arc::new(move || {
                clone_slot(&game_rect_reader_slot)
                    .and_then(|st| st.game_state.lock().unwrap_or_else(|e| e.into_inner()).rect)
            }),
        )
        .with_log_buffer(log_buffer)
        .with_minimap_ring(minimap_ring.clone())
        .with_event_ring(event_ring.clone())
        .with_env_health_reader(Arc::new(move || {
            clone_slot(&env_health_reader_slot)
                .map(|st| st.build_diag_env_health())
                .unwrap_or(serde_json::Value::Null)
        })),
    );

    let (stop_tx, shutdown_rx) = watch::channel(false);

    let mmap_registrar = Arc::new(mmap_view::LocatorRegistrar::new(Arc::clone(&locator)));
    let mmap_view = Arc::new(mmap_view::MMapViewEngine::new(Arc::clone(&mmap_registrar)));
    let state_slot_gp = Arc::clone(&state_slot);
    let gamepad_mgr = GamepadManager::new(
        cfg.gamepad.clone(),
        Arc::new(move |act: &str| {
            if let Some(st) = clone_slot(&state_slot_gp) {
                if let Some(srec) = clone_slot(&st.session_recorder)
                    && srec.active()
                {
                    srec.record_hotkey_event(st.start_instant.elapsed().as_secs_f64(), act);
                }
                crate::dispatch_hotkey_action(&st, act);
            }
        }),
    );

    let (sync_journal_init, journal_src) =
        gh_core::sync_journal::SyncJournalStore::load_with_backup(&paths.sync_journal_path())
            .unwrap_or_else(|_| {
                (
                    gh_core::sync_journal::SyncJournalStore::new(),
                    gh_core::sync_journal::JournalLoadSource::Fresh,
                )
            });
    if journal_src == gh_core::sync_journal::JournalLoadSource::BackupRecovered {
        event_ring.record(0.0, "sync_journal", "backup_recovered");
    }
    let local_filters_init =
        gh_core::local_pins::LocalFilterState::load_or_default(&paths.local_filters_path());
    let local_catalog = Arc::new(gh_net::local_catalog::LocalCatalogManager::new(
        paths.cache_dir.clone(),
        false,
    ));

    let state = Arc::new(AppState {
        paths: paths.clone(),
        config_path: config_path.clone(),
        config: config_arc,
        config_gen: AtomicU64::new(0),
        cli_port,
        cli_lan_port,
        disk_ports: Mutex::new(disk_ports),
        config_io_lock: Mutex::new(()),
        last_self_saved_mtime: Mutex::new(None),
        engine_active: AtomicBool::new(!args.standby),
        engine_wake: tokio::sync::Notify::new(),
        anchor_seq: AtomicU64::new(0),
        engine_sync_chimed_seqs: std::sync::Mutex::default(),
        game_state: Mutex::new(GameState::default()),
        game_display_prefs,
        nav_diag_state: Mutex::new(None),
        cached_hud_labels: Mutex::new(None),
        nav_controller: Mutex::new(NavigationController::new().with_space_debounce_frames(4)),
        route_state: Mutex::new(RouteState::default()),
        route_publish: Mutex::new(()),
        radar_legs_gen: AtomicU64::new(0),
        nav_mark_confirm: Mutex::new(NavMarkConfirm::default()),
        floor_cycle: Mutex::new(None),
        last_bcast_active_target_sig: Mutex::new(String::new()),
        community_download_active: std::sync::atomic::AtomicUsize::new(0),
        tracker: Mutex::new(Some((minimap_tracker, 0.0))),
        state_machine: Mutex::new(state_machine),
        capturer,
        server: server.clone(),
        lan_companion: Arc::clone(&lan_companion),
        nav_hud: Arc::clone(&nav_hud),
        mmap_overlay: Arc::new(MMapOverlayController::new()),
        mmap_view: Some(mmap_view),
        mmap_registrar: Some(mmap_registrar),
        teleport_intent: crate::teleport_intent::TeleportIntent::new(),
        radar_map: Mutex::new(None),
        radar_active: AtomicBool::new(false),
        radar_pins: Mutex::new(None),
        radar_pins_gen: AtomicU64::new(0),
        radar_overlay_cache: Mutex::new(None),
        radar_nearby_coverage: Mutex::new(None),
        radar_screen_offset: (0, 0),
        pin_icon_cache: PinIconCache::new(
            paths.cache_dir.join("lan_icons"),
            Arc::new(label_catalog.clone()),
            Duration::from_secs(6),
        ),
        hud_toast: Arc::clone(&hud_toast),
        audio: Arc::clone(&audio),
        tray: Mutex::new(None),
        hotkey_mgr: Arc::clone(&hotkey_mgr),
        gamepad_mgr: Arc::clone(&gamepad_mgr),
        suppress_ctx: Arc::clone(&suppress_ctx),
        conflict_advisor: Arc::new(HotkeyConflictAdvisor::new()),
        guide_fetcher,
        guide_video_state: Mutex::new(crate::state::GuideVideoRuntimeState {
            runtime: Some(tokio::runtime::Handle::current()),
            ..Default::default()
        }),
        kongying_video_index: Arc::new(gh_net::guide_video::KongyingVideoIndex::new()),
        label_catalog,
        local_catalog,
        local_filters: Mutex::new(local_filters_init),
        local_filters_edited_offline: Mutex::new(std::collections::BTreeSet::new()),
        live_web_filters: Mutex::new(None),
        sync_journal: Mutex::new(sync_journal_init),
        local_pin_feed: Mutex::new(crate::state::LocalPinFeedCache::default()),
        world_map: Arc::new(gh_hud::world_map::WorldMapHandle::new()),
        wm_selected_map_id: std::sync::atomic::AtomicI32::new(2),
        wm_selected_area_id: std::sync::atomic::AtomicI32::new(0),
        wm_show_waypoints: AtomicBool::new(true),
        wm_selected_pin_id: Mutex::new(None),
        wm_disk_meta_cache: Mutex::new(None),
        wm_disk_meta_refreshing: AtomicBool::new(false),
        wm_pins_cache: Mutex::new(None),
        wm_snapshot_rev: std::sync::atomic::AtomicU64::new(0),
        wm_refresh_pending: AtomicBool::new(false),
        wm_comm_skip_marked: AtomicBool::new(true),
        wm_action_tx: Mutex::new(None),
        sync_journal_writer: Mutex::new(None),
        restored_route_notice_pending: Mutex::new(None),
        wm_routes: Mutex::new(crate::state::WmRoutesRuntimeState::default()),
        live_assets: Arc::new(RwLock::new(crate::state::LiveMapAssets {
            locator: Some(locator),
            maps_db: Arc::clone(&maps_db),
            hd_provider,
            ug_provider,
        })),
        affine_registry: PerMapAffineRegistry::new(),
        minimap_recorder: Mutex::new(None),
        session_recorder: Mutex::new(None),
        minimap_ring,
        event_ring,
        diag_perf: TrackingPerfCounters::default(),
        previous_session,
        diagnostics: Arc::clone(&diagnostics),
        updater: Arc::new(AppUpdater::new_from_env()),
        stop_tx: stop_tx.clone(),
        start_instant: Instant::now(),
    });
    *state_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&state));

    lan_companion.set_map_assets(gh_net::lan_companion::LanMapAssets {
        maps_db: state.maps_db(),
        tile_cache_dir: paths.tiles_dir.clone(),
        ug_provider: state.ug_provider(),
        guide_fetcher: state.guide_fetcher.clone(),
        icon_cache: state.pin_icon_cache.clone(),
    });
    if cfg.radar_enabled {
        state.apply_radar_enabled(true);
    }
    state.sync_toast_top_clearance();
    let st_wm_hwnd = Arc::clone(&state);
    state.world_map.set_on_hwnd_changed(Some(Arc::new(move |hwnd| {
        st_wm_hwnd.suppress_ctx.set_world_map_hwnd(hwnd);
    })));
    let st_wm_diag = Arc::clone(&state);
    state
        .diagnostics
        .set_native_ui_png_provider(Some(Arc::new(move || {
            st_wm_diag.world_map.snapshot_png_bytes()
        })));
    let state_for_lan = Arc::clone(&state);
    lan_companion.set_on_client_message(Some(Arc::new(move |msg| {
        state_for_lan.handle_lan_client_message(msg);
    })));
    let state_for_gv = Arc::clone(&state);
    nav_hud.set_on_guide_video_action(Some(Arc::new(move |act| {
        state_for_gv.handle_guide_video_control_action(act);
    })));

    // Register all global hotkeys
    let active_init = !args.standby;
    for act in HOTKEY_ACTIONS {
        let st = Arc::clone(&state);
        let hk = get_hotkey_field(&cfg, act);
        let enabled = active_init;
        let act_owned = act.to_owned();
        hotkey_mgr.register(
            act,
            &hk,
            Arc::new(move || {
                if let Some(srec) = st
                    .session_recorder
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    && srec.active()
                {
                    srec.record_hotkey_event(st.start_instant.elapsed().as_secs_f64(), &act_owned);
                }
                crate::dispatch_hotkey_action(&st, &act_owned);
            }),
            enabled,
            None,
        );
    }
    // Hidden non-config Escape binding armed only while HUD or Radar edit mode is active.
    let st_esc = Arc::clone(&state);
    hotkey_mgr.register(
        "edit_mode_cancel",
        "esc",
        Arc::new(move || {
            st_esc.handle_edit_mode_cancel();
        }),
        false,
        Some(true),
    );
    hotkey_mgr.start();
    let st_gp_fg = Arc::clone(&state);
    gamepad_mgr.set_foreground_check(Arc::new(move || st_gp_fg.is_foreground_for_gamepad()));
    let st_gp_conn = Arc::clone(&state);
    gamepad_mgr.set_on_controllers_changed(Arc::new(move || {
        st_gp_conn.handle_controllers_changed();
    }));
    gamepad_mgr.start();
    state.refresh_nav_hud_labels();
    state.init_route_persistence();
    state.maybe_spawn_route_guide_enrichment();

    // Optional MinimapRecorder (--record-minimap)
    if args.record_minimap > 0.0 {
        let hud_for_rec = Arc::clone(&nav_hud);
        let rec = MinimapRecorder::new(
            args.record_minimap,
            &paths.minimap_rec_dir(),
            30.0,
            180,
            Some(Box::new(move |_out_dir, frames| {
                hud_for_rec.flash(
                    &format!("REC OK - {frames} frames"),
                    HudPalette::Success,
                    6.0,
                );
            })),
        );
        *state
            .minimap_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(rec);
    }

    // Optional hidden SessionRecorder (--record-session [SECONDS] --ffmpeg <ABS_PATH>)
    // Supports Alt+F8 (or --record-hotkey) toggle to start/stop multiple takes without restarting.
    let session_rec_toggle: Option<Arc<dyn Fn() + Send + Sync>> =
        if let Some((rec_secs, ffmpeg_abs, codec)) = session_rec_spec.clone() {
            let st_rec = Arc::clone(&state);
            let hud_rec = Arc::clone(&nav_hud);
            let paths_rec = paths.clone();
            let data_dir_rec = loaded_data_dir.clone();
            let data_source_rec = loaded_data_source.clone();
            let fps_rec = args.record_fps;
            let hk_label = args.record_hotkey.trim().to_ascii_uppercase();

            let spawn_take = Arc::new(move |seconds: f64| {
                let st_done = Arc::clone(&st_rec);
                let hud_done = Arc::clone(&hud_rec);
                let hk_done = hk_label.clone();
                match SessionRecorder::new(
                    SessionRecorderConfig {
                        seconds,
                        fps: fps_rec,
                        codec,
                        ffmpeg_path: ffmpeg_abs.clone(),
                        out_root: paths_rec.session_rec_dir(),
                        tiles_dir: paths_rec.tiles_dir.clone(),
                        ug_overlays_dir: paths_rec.ug_overlays_dir.clone(),
                        paimon_cache_path: paths_rec.paimon_cache_path(),
                        data_dir: data_dir_rec.clone(),
                        data_source: data_source_rec.clone(),
                        maps_db: st_rec.maps_db(),
                        max_queue: 64,
                    },
                    Some(Box::new(move |out_dir, frames| {
                        if let Some(tray) = st_done
                            .tray
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                        {
                            tray.set_session_recording(false);
                        }
                        let mb = std::fs::metadata(out_dir.join("video.mkv"))
                            .map(|m| m.len() as f64 / (1024.0 * 1024.0))
                            .unwrap_or(0.0);
                        let folder = out_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("session");
                        hud_done.flash(
                            &format!("SESSION REC OK - {frames} frames"),
                            HudPalette::Success,
                            6.0,
                        );
                        let frames_str = frames.to_string();
                        let mb_str = format!("{mb:.1}");
                        let title = t(
                            "toast.session_rec.saved_title",
                            &[("frames", &frames_str), ("mb", &mb_str)],
                        );
                        let sub = format!("{folder} · {hk_done}");
                        st_done.hud_toast.show_toast(
                            &title,
                            &sub,
                            gh_hud::toast::ToastKind::Success,
                            6000,
                            None,
                        );
                    })),
                ) {
                    Ok(srec) => {
                        st_rec.attach_session_recorder(srec);
                        if let Some(tray) = st_rec
                            .tray
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                        {
                            tray.set_session_recording(true);
                        }
                        let title = t("toast.session_rec.started_title", &[]);
                        let sub = t(
                            "toast.session_rec.started_detail",
                            &[("hotkey", &hk_label)],
                        );
                        st_rec.hud_toast.show_toast(
                            &title,
                            &sub,
                            gh_hud::toast::ToastKind::Info,
                            4500,
                            None,
                        );
                    }
                    Err(err) => {
                        tracing::error!("[--record-session] Init failed: {err}");
                    }
                }
            });

            // `--record-session <SECONDS>` (> 0) starts immediately; bare `--record-session`
            // starts armed in standby so the user presses Alt+F8 when ready in-game.
            if rec_secs > 0.0 {
                spawn_take(rec_secs);
            }

            let st_tog = Arc::clone(&state);
            let spawn_for_tog = Arc::clone(&spawn_take);
            let toggle: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let active_srec = {
                    let mut guard = st_tog
                        .session_recorder
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if guard.as_ref().is_some_and(|r| r.active()) {
                        guard.take()
                    } else {
                        *guard = None;
                        None
                    }
                };
                if let Some(srec) = active_srec {
                    let title = t("toast.session_rec.stopping_title", &[]);
                    st_tog.hud_toast.show_toast(
                        &title,
                        "ffmpeg",
                        gh_hud::toast::ToastKind::Info,
                        3000,
                        None,
                    );
                    let _ = std::thread::Builder::new()
                        .name("GH_StopSessionRec".to_owned())
                        .spawn(move || {
                            srec.finish();
                            srec.join_timeout(Duration::from_secs(15));
                        });
                } else {
                    spawn_for_tog(rec_secs);
                }
            });

            let hk_combo = args.record_hotkey.trim().to_owned();
            if !hk_combo.is_empty() {
                hotkey_mgr.register(
                    "dev_record_toggle",
                    &hk_combo,
                    Arc::clone(&toggle),
                    true,
                    None,
                );
            }
            Some(toggle)
        } else {
            None
        };
    let _ = &session_rec_toggle;

    // Opt-in LAN Companion startup
    if cfg.lan_companion_enabled {
        lan_companion.set_port(cfg.lan_companion_port);
        if let Err(err) = lan_companion.start().await {
            tracing::error!("Failed to start opt-in LAN Companion: {err}");
        }
    }

    // Wire SyncServer traits & start HTTP server
    server.set_callbacks(Some(
        Arc::new(AppServerCallbacks::new(Arc::clone(&state))) as Arc<dyn ServerCallbacks>,
    ));
    server.set_conflict_advisor(Some(
        Arc::new(AppConflictAdvisor::new(Arc::clone(&state))) as Arc<dyn ConflictAdvisor>,
    ));
    server.set_diagnostic_service(Some(diagnostics as Arc<dyn DiagnosticService>));

    if let Err(err) = server.start().await {
        tracing::error!("Failed to start SyncServer: {err}");
        std::process::exit(1);
    }

    // Optional System Tray
    let tray_callbacks = {
        let st_toggle = Arc::clone(&state);
        let st_wm = Arc::clone(&state);
        let st_map = Arc::clone(&state);
        let st_hud = Arc::clone(&state);
        let st_radar = Arc::clone(&state);
        let st_lang = Arc::clone(&state);
        let st_diag = Arc::clone(&state);
        let st_cfg = Arc::clone(&state);
        let st_quit = Arc::clone(&state);
        let st_borderless = Arc::clone(&state);
        let st_update = Arc::clone(&state);
        let st_stop_rec = Arc::clone(&state);
        TrayCallbacks {
            on_toggle_engine: Some(Arc::new(move || {
                let next = !st_toggle.engine_active.load(Ordering::Acquire);
                st_toggle.set_engine_active(next);
                st_toggle.server.broadcast(
                    serde_json::json!({
                        "type": "ENGINE_STATE_UPDATED",
                        "engine_active": next,
                    }),
                    false,
                    false,
                );
            })),
            on_open_world_map: Some(Arc::new(move || {
                st_wm.open_world_map();
            })),
            on_open_map: Some(Arc::new(move || {
                let prov = st_map.server.active_provider();
                let url = match prov.as_str() {
                    "miyoushe" => {
                        "https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2"
                    }
                    "kongying" => "https://v3.yuanshen.site/",
                    "appsample" => "https://genshin-impact-map.appsample.com/",
                    _ => "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2",
                };
                open_shell_target(url);
            })),
            on_toggle_mini_hud: Some(Arc::new(move || {
                let next = !st_hud
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .nav_hud_enabled;
                if let Ok(res) = st_hud.set_nav_hud(&serde_json::json!({ "enabled": next })) {
                    let mut bcast = match res {
                        serde_json::Value::Object(m) => m,
                        _ => serde_json::Map::new(),
                    };
                    bcast.insert(
                        "type".to_owned(),
                        serde_json::Value::String("NAV_HUD_UPDATED".to_owned()),
                    );
                    st_hud
                        .server
                        .broadcast(serde_json::Value::Object(bcast), false, false);
                }
                st_hud.refresh_tray_state();
            })),
            on_toggle_radar: Some(Arc::new(move || {
                st_radar.handle_radar_toggle_hotkey();
                st_radar.refresh_tray_state();
            })),
            on_set_language: Some(Arc::new(move |lang: &'static str| {
                if let Ok(res) = st_lang.set_language(lang) {
                    let mut bcast = match res {
                        serde_json::Value::Object(m) => m,
                        _ => serde_json::Map::new(),
                    };
                    bcast.insert(
                        "type".to_owned(),
                        serde_json::Value::String("LANGUAGE_UPDATED".to_owned()),
                    );
                    st_lang
                        .server
                        .broadcast(serde_json::Value::Object(bcast), false, false);
                }
            })),
            on_open_diagnostics: Some(Arc::new(move || {
                let _ = st_diag.diagnostics.open_diagnostics_folder(None);
            })),
            on_open_config_dir: Some(Arc::new(move || {
                let dir = st_cfg.config_path.parent().unwrap_or(st_cfg.paths.config_dir());
                if gh_core::atomic_io::create_dir_all_no_reparse(dir).is_ok() {
                    #[cfg(windows)]
                    {
                        let _ = gh_win32::sys_info::reveal_path_in_explorer(dir);
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = gh_linux::sys_info::reveal_path_in_explorer(dir);
                    }
                }
            })),
            on_quit: Some(Arc::new(move || {
                let _ = st_quit.stop_tx.send(true);
            })),
            on_launch_borderless: Some(Arc::new(move || {
                if let Ok(cb) = AppServerCallbacks::new(Arc::clone(&st_borderless))
                    .on_launch_borderless(&serde_json::json!({}))
                {
                    tracing::info!("[Tray] Borderless launch: {cb}");
                }
            })),
            on_open_support: Some(Arc::new(|| {
                let url = if get_language() == "vi" {
                    "https://github.com/tuanminh26596/Genshin-helper/blob/main/README.vi.md#%E1%BB%A7ng-h%E1%BB%99-t%C3%A1c-gi%E1%BA%A3-donate"
                } else {
                    "https://ko-fi.com/minmories"
                };
                open_shell_target(url);
            })),
            on_check_update: Some(Arc::new(move || {
                st_update.handle_tray_update_click();
            })),
            on_stop_session_rec: Some(Arc::new(move || {
                let srec_opt = st_stop_rec
                    .session_recorder
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(srec) = srec_opt {
                    srec.finish();
                    srec.join_timeout(Duration::from_secs(15));
                }
                if let Some(tray) = st_stop_rec
                    .tray
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    tray.set_session_recording(false);
                }
            })),
        }
    };
    if !args.no_tray {
        let tray = Arc::new(SystemTrayApp::new(
            tray_callbacks.clone(),
            active_init,
            Some(get_language()),
        ));
        if tray.start() {
            let srec_active = state
                .session_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|r| r.active());
            if srec_active {
                tray.set_session_recording(true);
            } else if session_rec_spec.is_some() {
                let hk_disp = args.record_hotkey.trim().to_ascii_uppercase();
                let title = t("toast.session_rec.ready_title", &[]);
                let sub = t(
                    "toast.session_rec.ready_detail",
                    &[("hotkey", &hk_disp)],
                );
                state.hud_toast.show_toast(
                    &title,
                    &sub,
                    gh_hud::toast::ToastKind::Info,
                    5000,
                    None,
                );
            } else if !args.minimized
                && !args.no_tray
                && gh_win32::virtual_desktop::active().is_none()
                && !state.server.has_active_client(10.0)
            {
                let wm_hk = state.hotkey_mgr.get_display_name("world_map_toggle");
                state.hud_toast.show_toast(
                    &t("toast.ready_no_browser.title", &[]),
                    &t("toast.ready_no_browser.detail", &[("wm_hk", &wm_hk)]),
                    gh_hud::toast::ToastKind::Info,
                    4000,
                    None,
                );
            }
            *state.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
            state.refresh_tray_state();
        }
    }

    // Startup online checks (strictly gated on auto_check_on_startup && auto_update_mode != "off")
    let update_handle = state.spawn_app_update_scheduler(
        offline_mode,
        args.no_tray,
        shutdown_rx.clone(),
    );
    let mut hydration_retry_handle = None;
    if !offline_mode && !initial_data_ready {
        state.updater.record_map_data_phase(
            "error",
            Some("initial hydration incomplete; retrying in background".to_owned()),
        );
        hydration_retry_handle = Some(tokio::spawn(run_data_hydration_retry_loop(
            Arc::clone(&state),
            shutdown_rx.clone(),
            &[15, 30, 60, 120, 300],
        )));
    } else if !offline_mode {
        prefetch_startup_labels_if_online(&state);
        let st_map_up = Arc::clone(&state);
        let paths_up = paths.clone();
        let sync_up = cfg.hoyolab_sync.clone();
        let mut local_vers: BTreeMap<i32, String> = BTreeMap::new();
        for (&mid, meta) in &maps_db.maps {
            if let Some(ref d2) = meta.detail_v2
                && !d2.map_version.trim().is_empty()
            {
                local_vers.insert(mid, d2.map_version.clone());
            }
        }
        let _ = std::thread::Builder::new()
            .name("gh-startup-update".to_owned())
            .spawn(move || {
                gh_core::apply_worker_priority(gh_core::WorkerPriority::Lowest);
                st_map_up.updater.record_map_data_phase("checking", None);
                let runner = HoyolabSyncClient::new();
                match check_and_apply_startup_update(&runner, &paths_up, &sync_up, &local_vers) {
                    Ok(outcome) => {
                        match &outcome {
                            StartupUpdateOutcome::Disabled => {}
                            StartupUpdateOutcome::UpToDate(_) => {
                                tracing::info!("[Startup] HoYoLAB map dataset is up to date.");
                            }
                            StartupUpdateOutcome::UpdateAvailable(res) => {
                                tracing::info!(
                                    "[Startup] HoYoLAB map update available: {:?} (new={:?})",
                                    res.updated_maps.keys().collect::<Vec<_>>(),
                                    res.new_map_ids
                                );
                            }
                            StartupUpdateOutcome::Updated(res) => {
                                tracing::info!(
                                    "[Startup] HoYoLAB map dataset updated atomically: {:?}",
                                    res.updated_maps.keys().collect::<Vec<_>>()
                                );
                                if let Err(err) = st_map_up.reload_tracking_stack_from_dir(
                                    st_map_up.paths.data_dir.clone(),
                                    false,
                                ) {
                                    tracing::warn!(
                                        "[Startup] Failed to hot-reload updated map data: {err}"
                                    );
                                }
                            }
                        }
                        st_map_up.handle_map_data_update_outcome(&outcome, false);
                    }
                    Err(e) => {
                        tracing::debug!("[Startup] HoYoLAB version check skipped: {e}");
                        st_map_up.updater.record_map_data_phase("idle", None);
                    }
                }
            });
    }

    if !args.minimized {
        tracing::info!(
            "GenshinHelper v{} ready on http://{}:{}",
            APP_VERSION,
            DEFAULT_SYNC_HOST,
            server.port()
        );
    }
    let _ = (t("app.name", &[]), &WINDOW_TITLES);

    // Spawn tracking loop & config hot-reload watcher
    let track_handle = tokio::spawn(run_tracking_loop(
        Arc::clone(&state),
        shutdown_rx.clone(),
    ));
    let watch_handle = tokio::spawn(run_config_watcher(
        Arc::clone(&state),
        shutdown_rx.clone(),
    ));

    if let Some(on_ready) = overrides.on_ready {
        on_ready(Arc::clone(&state), tray_callbacks);
    }

    // Wait for shutdown signal (/shutdown, tray quit, or Ctrl+C)
    let mut main_rx = shutdown_rx;
    loop {
        if *main_rx.borrow() {
            break;
        }
        tokio::select! {
            res = main_rx.changed() => {
                if res.is_err() || *main_rx.borrow() {
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = stop_tx.send(true);
                break;
            }
        }
    }

    // Deterministic shutdown cleanup: close topmost overlays & tray FIRST, bound all awaits/joins,
    // and arm a hard watchdog so a wedged Win32/Tokio call can never leave a zombie mutex holder.
    let rec_opt = state
        .minimap_recorder
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(rec) = rec_opt {
        rec.finish();
        rec.join_timeout(Duration::from_secs(10));
    }
    let srec_opt = state
        .session_recorder
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(srec) = srec_opt {
        srec.finish();
        srec.join_timeout(Duration::from_secs(15));
    }

    let shutdown_done = Arc::new(AtomicBool::new(false));
    let watchdog_done = Arc::clone(&shutdown_done);
    let watchdog_cache_dir = paths.cache_dir.clone();
    let _ = std::thread::Builder::new()
        .name("gh-shutdown-watchdog".to_owned())
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !watchdog_done.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            if !watchdog_done.load(Ordering::Acquire) {
                tracing::error!(
                    "[Shutdown] Watchdog expired after 8s; forcing process exit to prevent zombie lock"
                );
                diagnostics::record_session_exit(&watchdog_cache_dir, "watchdog");
                std::process::exit(0);
            }
        });

    state.updater.cancel_download();
    state.shutdown_radar();
    state.close_world_map();
    state.flush_sync_journal_sync();
    state.mmap_overlay.close();
    state.nav_hud.close();
    state.hud_toast.close();
    if let Some(tray) = state
        .tray
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        tray.close();
    }

    let mut track_handle = track_handle;
    if tokio::time::timeout(Duration::from_millis(1500), &mut track_handle)
        .await
        .is_err()
    {
        tracing::warn!("[Shutdown] tracking_loop did not stop within 1500ms; aborting");
        track_handle.abort();
    }
    let mut watch_handle = watch_handle;
    if tokio::time::timeout(Duration::from_millis(1000), &mut watch_handle)
        .await
        .is_err()
    {
        tracing::warn!("[Shutdown] config_watcher did not stop within 1000ms; aborting");
        watch_handle.abort();
    }
    let mut update_handle = update_handle;
    if tokio::time::timeout(Duration::from_millis(1000), &mut update_handle)
        .await
        .is_err()
    {
        tracing::warn!("[Shutdown] update_scheduler did not stop within 1000ms; aborting");
        update_handle.abort();
    }
    if let Some(mut retry_handle) = hydration_retry_handle.take()
        && tokio::time::timeout(Duration::from_millis(1000), &mut retry_handle)
            .await
            .is_err()
    {
        tracing::warn!("[Shutdown] hydration_retry_loop did not stop within 1000ms; aborting");
        retry_handle.abort();
    }

    state.lan_companion.stop().await;
    state.guide_fetcher.stop();
    state.server.stop().await;

    // Break Arc reference cycles between SyncServer, NavMiniHud, and AppState
    state.server.set_callbacks(None);
    state.server.set_conflict_advisor(None);
    state.server.set_diagnostic_service(None);
    *state_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *label_hud_holder.lock().unwrap_or_else(|e| e.into_inner()) = None;

    state.hotkey_mgr.stop();
    state.gamepad_mgr.stop();
    state.audio.close();
    state.capturer.close();
    let assets = state.live_assets();
    assets.hd_provider.close();
    assets.ug_provider.close();

    // Release single-instance mutex before optionally launching silent install-on-exit
    // so Inno Setup never encounters a live port, tray window, or mutex lock.
    // Skip install-on-exit when shutdown came from a Setup/Uninstaller process (`skip_exit_update`).
    drop(_mutex_guard);
    if !state.server.should_skip_exit_update() {
        let _ = state.apply_pending_update_on_exit(false);
    }
    shutdown_done.store(true, Ordering::Release);
    diagnostics::record_session_exit(&paths.cache_dir, "clean");
    // Avoid waiting forever on detached startup HTTP/spawn_blocking threads during Tokio drop.
    std::process::exit(0);
}

async fn run_data_hydration_retry_loop(
    state: Arc<AppState>,
    mut shutdown_rx: watch::Receiver<bool>,
    backoff_secs: &[u64],
) {
    if backoff_secs.is_empty() {
        return;
    }
    let mut attempt: usize = 0;
    let mut idx: usize = 0;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let delay = Duration::from_secs(backoff_secs[idx]);
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
        if *shutdown_rx.borrow() {
            break;
        }
        let sync_cfg = state
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .hoyolab_sync
            .clone();
        if !sync_cfg.auto_check_on_startup || sync_cfg.auto_update_mode.eq_ignore_ascii_case("off") {
            continue;
        }

        attempt += 1;
        if !state.updater.try_begin_map_data_sync("updating") {
            continue;
        }
        state.broadcast_app_update_state();

        let st_sync = Arc::clone(&state);
        let ensure_res = tokio::task::spawn_blocking(move || {
            if gh_core::assets::verify_data_dir(
                &st_sync.paths.data_dir,
                &REQUIRED_ASSETS,
                true,
                "cache",
            )
            .ready
            {
                return Ok((st_sync.paths.data_dir.clone(), true));
            }
            let runner = HoyolabSyncClient::new();
            let opts = EnsureDataOptions {
                cache_dir: Some(&st_sync.paths.data_dir),
                fallback_bundle_dir: st_sync.paths.dev_data_dir.as_deref(),
                required_assets: &REQUIRED_ASSETS,
                auto_sync: true,
                sync_cfg: &sync_cfg,
            };
            ensure_data_ready(&opts, Some(&runner)).map(|dir| (dir, false))
        })
        .await;

        match ensure_res {
            Ok(Ok((hydrated_dir, already_ready))) => {
                if already_ready {
                    if state.maps_db().maps.is_empty() {
                        let st_reload = Arc::clone(&state);
                        match tokio::task::spawn_blocking(move || {
                            st_reload.reload_tracking_stack_from_dir(hydrated_dir, false)
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    "[StartupRetry] Reload failed for already-ready data (attempt={attempt}): {err}"
                                );
                                state
                                    .updater
                                    .record_map_data_phase("error", Some(err.to_string()));
                                state.broadcast_app_update_state();
                                continue;
                            }
                            Err(join_err) => {
                                tracing::warn!(
                                    "[StartupRetry] Reload task panicked for already-ready data (attempt={attempt}): {join_err}"
                                );
                                state
                                    .updater
                                    .record_map_data_phase("error", Some(join_err.to_string()));
                                state.broadcast_app_update_state();
                                continue;
                            }
                        }
                    }
                    state.updater.record_map_data_phase("up_to_date", None);
                    state.broadcast_app_update_state();
                    prefetch_startup_labels_if_online(&state);
                    break;
                }
                let st_reload = Arc::clone(&state);
                let reload_res = tokio::task::spawn_blocking(move || {
                    st_reload.reload_tracking_stack_from_dir(hydrated_dir, false)
                })
                .await;
                match reload_res {
                    Ok(Ok(())) => {
                        tracing::info!(
                            "[StartupRetry] Map data hydrated and tracking stack reloaded (attempt={attempt})"
                        );
                        prefetch_startup_labels_if_online(&state);
                        let outcome = StartupUpdateOutcome::Updated(
                            gh_core::traits::MapVersionCheckResult {
                                updated_maps: BTreeMap::new(),
                                new_map_ids: state.maps_db().maps.keys().copied().collect(),
                                teyvat_changed: true,
                            },
                        );
                        state.handle_map_data_update_outcome(&outcome, false);
                        break;
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(
                            "[StartupRetry] Reload failed after hydration (attempt={attempt}): {err}"
                        );
                        state
                            .updater
                            .record_map_data_phase("error", Some(err.to_string()));
                        state.broadcast_app_update_state();
                    }
                    Err(join_err) => {
                        tracing::warn!(
                            "[StartupRetry] Reload task panicked (attempt={attempt}): {join_err}"
                        );
                        state
                            .updater
                            .record_map_data_phase("error", Some(join_err.to_string()));
                        state.broadcast_app_update_state();
                    }
                }
            }
            Ok(Err(err)) => {
                let next_idx = (idx + 1).min(backoff_secs.len() - 1);
                tracing::warn!(
                    "[StartupRetry] Hydration attempt {attempt} failed ({err}); next retry in {}s",
                    backoff_secs[next_idx]
                );
                state
                    .updater
                    .record_map_data_phase("error", Some(err.to_string()));
                state.broadcast_app_update_state();
                idx = next_idx;
            }
            Err(join_err) => {
                let next_idx = (idx + 1).min(backoff_secs.len() - 1);
                tracing::warn!(
                    "[StartupRetry] Hydration task panicked (attempt={attempt}): {join_err}; next retry in {}s",
                    backoff_secs[next_idx]
                );
                state
                    .updater
                    .record_map_data_phase("error", Some(join_err.to_string()));
                state.broadcast_app_update_state();
                idx = next_idx;
            }
        }
    }
}

const FOREIGN_PEER_TTL: Duration = Duration::from_secs(2);

/// Verdict for a peer whose process cannot be opened because another Windows account owns it.
/// AppContainer and integrity level are unknown here, so `same_user_sid: false` must keep it
/// limited to the few read-only extension routes in `gh-net::sync_server`.
fn foreign_account_verdict(
    pid: u32,
    same_session: bool,
    server_is_elevated: bool,
) -> gh_net::sync_server::LoopbackPeerVerdict {
    gh_net::sync_server::LoopbackPeerVerdict {
        pid,
        same_pid: false,
        same_user_sid: false,
        same_session,
        is_app_container: false,
        is_low_integrity: false,
        peer_is_elevated: false,
        server_is_elevated,
        peer_is_sibling_host_exe: false,
    }
}

struct PeerInspectorCache {
    cap: usize,
    ttl: Duration,
    entries: std::collections::HashMap<u32, (u64, Instant, gh_net::sync_server::LoopbackPeerVerdict)>,
}

impl PeerInspectorCache {
    fn new(cap: usize, ttl: Duration) -> Self {
        Self {
            cap: cap.max(1),
            ttl,
            entries: std::collections::HashMap::new(),
        }
    }

    fn get_valid(
        &self,
        pid: u32,
        creation_time_100ns: u64,
        now: Instant,
    ) -> Option<gh_net::sync_server::LoopbackPeerVerdict> {
        let &(cached_ct, cached_ts, ref verdict) = self.entries.get(&pid)?;
        if cached_ct == creation_time_100ns && now.duration_since(cached_ts) < self.ttl {
            Some(*verdict)
        } else {
            None
        }
    }

    fn insert(
        &mut self,
        pid: u32,
        creation_time_100ns: u64,
        now: Instant,
        verdict: gh_net::sync_server::LoopbackPeerVerdict,
    ) {
        if self.entries.len() >= self.cap {
            self.entries
                .retain(|_, (_, ts, _)| now.duration_since(*ts) < self.ttl);
            if self.entries.len() >= self.cap
                && let Some(&oldest_pid) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, ts, _))| *ts)
                    .map(|(k, _)| k)
            {
                self.entries.remove(&oldest_pid);
            }
        }
        self.entries.insert(pid, (creation_time_100ns, now, verdict));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_defaults_and_all_override_flags() {
        let def = CliArgs::try_parse_from(["GenshinHelper"]).unwrap();
        assert!(!def.no_tray);
        assert!(!def.standby);
        assert!(!def.minimized);
        assert!(!def.sync_data);
        assert_eq!(def.record_minimap, 0.0);
        assert_eq!(def.port, None);
        assert_eq!(def.lan_port, None);
        assert_eq!(def.config, None);
        assert!(!def.no_mutex);
        assert!(!def.no_elevate);

        let full = CliArgs::try_parse_from([
            "GenshinHelper",
            "--no-tray",
            "--standby",
            "--minimized",
            "--sync-data",
            "--record-minimap",
            "15",
            "--port",
            "18765",
            "--lan-port",
            "18766",
            "--config",
            "custom_cfg.json",
            "--no-mutex",
            "--no-elevate",
        ])
        .unwrap();
        assert!(full.no_tray);
        assert!(full.standby);
        assert!(full.minimized);
        assert!(full.sync_data);
        assert_eq!(full.record_minimap, 15.0);
        assert_eq!(full.port, Some(18765));
        assert_eq!(full.lan_port, Some(18766));
        assert_eq!(full.config, Some(PathBuf::from("custom_cfg.json")));
        assert!(full.no_mutex);
        assert!(full.no_elevate);

        // Hidden dev session recorder flags parse cleanly yet stay hidden from user-facing --help
        let rec = CliArgs::try_parse_from([
            "GenshinHelper",
            "--record-session",
            "30",
            "--record-fps",
            "20",
            "--record-codec",
            "ffv1",
            "--ffmpeg",
            "C:\\tools\\ffmpeg.exe",
        ])
        .unwrap();
        assert_eq!(rec.record_session, Some(30.0));
        assert_eq!(rec.record_fps, 20.0);
        assert_eq!(rec.record_codec, "ffv1");
        assert_eq!(rec.ffmpeg, Some(PathBuf::from("C:\\tools\\ffmpeg.exe")));

        let rec_manual = CliArgs::try_parse_from([
            "GenshinHelper",
            "--record-session",
            "--ffmpeg",
            "C:\\tools\\ffmpeg.exe",
        ])
        .unwrap();
        assert_eq!(rec_manual.record_session, Some(0.0));

        let def_no_rec = CliArgs::try_parse_from(["GenshinHelper"]).unwrap();
        assert_eq!(def_no_rec.record_session, None);

        use clap::CommandFactory;
        let help = CliArgs::command().render_help().to_string();
        assert!(!help.contains("--record-session"), "hidden flag leaked into --help:\n{help}");
        assert!(!help.contains("--ffmpeg"), "hidden flag leaked into --help:\n{help}");
    }

    #[test]
    fn env_flag_truthy_and_should_auto_elevate_respect_guards() {
        assert!(!env_flag_truthy(None));
        assert!(!env_flag_truthy(Some("")));
        assert!(!env_flag_truthy(Some("0")));
        assert!(!env_flag_truthy(Some("false")));
        assert!(env_flag_truthy(Some("1")));
        assert!(env_flag_truthy(Some(" True ")));
        assert!(env_flag_truthy(Some("YES")));
        assert!(env_flag_truthy(Some("on")));

        let def = CliArgs::try_parse_from(["GenshinHelper"]).unwrap();
        assert!(should_auto_elevate(&def, false, false));
        assert!(!should_auto_elevate(&def, false, true));
        assert!(!should_auto_elevate(&def, true, false));

        let no_el = CliArgs::try_parse_from(["GenshinHelper", "--no-elevate"]).unwrap();
        assert!(!should_auto_elevate(&no_el, false, false));

        let no_tray = CliArgs::try_parse_from(["GenshinHelper", "--no-tray"]).unwrap();
        assert!(!should_auto_elevate(&no_tray, false, false));

        let sync = CliArgs::try_parse_from(["GenshinHelper", "--sync-data"]).unwrap();
        assert!(!should_auto_elevate(&sync, false, false));
    }

    #[test]
    fn peer_inspector_cache_hits_ttl_expiry_and_pid_reuse_invalidation() {
        let mk_verdict = |pid: u32, same_pid: bool| gh_net::sync_server::LoopbackPeerVerdict {
            pid,
            same_pid,
            same_user_sid: true,
            same_session: true,
            is_app_container: false,
            is_low_integrity: false,
            peer_is_elevated: false,
            server_is_elevated: false,
            peer_is_sibling_host_exe: false,
        };

        let t0 = Instant::now();
        let mut cache = PeerInspectorCache::new(2, Duration::from_secs(10));
        cache.insert(100, 111, t0, mk_verdict(100, true));

        // Hit within TTL with matching creation_time_100ns.
        let hit = cache
            .get_valid(100, 111, t0 + Duration::from_secs(5))
            .expect("valid cache entry");
        assert!(hit.same_pid);

        // PID-reuse: different creation_time_100ns must miss even within TTL.
        assert!(cache.get_valid(100, 222, t0 + Duration::from_secs(5)).is_none());

        // TTL expiry at >= 10s must miss.
        assert!(cache.get_valid(100, 111, t0 + Duration::from_secs(10)).is_none());

        // Inserting beyond capacity prunes expired PID 100 first, keeping fresh entries.
        cache.insert(101, 1001, t0 + Duration::from_secs(11), mk_verdict(101, false));
        cache.insert(102, 1002, t0 + Duration::from_secs(12), mk_verdict(102, false));
        assert!(cache.get_valid(101, 1001, t0 + Duration::from_secs(12)).is_some());
        assert!(cache.get_valid(102, 1002, t0 + Duration::from_secs(12)).is_some());

        // Inserting another fresh entry when at capacity evicts oldest fresh entry (PID 101).
        cache.insert(103, 1003, t0 + Duration::from_secs(13), mk_verdict(103, false));
        assert!(cache.get_valid(101, 1001, t0 + Duration::from_secs(13)).is_none());
        assert!(cache.get_valid(102, 1002, t0 + Duration::from_secs(13)).is_some());
        assert!(cache.get_valid(103, 1003, t0 + Duration::from_secs(13)).is_some());
    }

    #[test]
    fn compute_cv_rayon_threads_scales_conservatively_for_weak_cpus() {
        assert_eq!(compute_cv_rayon_threads(1), 1);
        assert_eq!(compute_cv_rayon_threads(2), 1);
        assert_eq!(compute_cv_rayon_threads(4), 2);
        assert_eq!(compute_cv_rayon_threads(6), 2);
        assert_eq!(compute_cv_rayon_threads(8), 3);
        assert_eq!(compute_cv_rayon_threads(12), 3);
        assert_eq!(compute_cv_rayon_threads(16), 4);
        assert_eq!(compute_cv_rayon_threads(24), 4);
    }

    #[test]
    fn clone_slot_releases_mutex_before_if_let_body_runs() {
        let slot = Mutex::new(Some(Arc::new(42usize)));
        if let Some(v) = clone_slot(&slot) {
            assert!(
                slot.try_lock().is_ok(),
                "slot mutex must be released before entering the if-let body"
            );
            assert_eq!(*v, 42);
        } else {
            panic!("expected Some value");
        }
    }
}
