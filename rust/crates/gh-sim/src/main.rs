//! Dev-only CLI (`gh-sim`) for deterministic offline replay and diagnostic GT import.

// Linux provides the gh-win32 module paths from gh-linux, so `gh_win32::...` resolves on both.
#[cfg(target_os = "linux")]
extern crate gh_linux as gh_win32;

use clap::{Parser, Subcommand};
use gh_sim::compact::{CompactOptions, CompactProfile, run_compact};
use gh_sim::frames::{DEFAULT_DATA_DIR, DEFAULT_FRAME_FIXTURES_DIR, FramesOptions, run_frames};
use gh_sim::import_diag::{ImportDiagArgs, import_diagnostic_bundle};
use gh_sim::qa::{QaOptions, QaThresholdOverrides, run_qa};
use gh_sim::replay::{DEFAULT_DRIFT_THRESHOLD_W, ReplayOptions, run_replay};
use gh_sim::web_bench::{
    DEFAULT_CONNECT_TIMEOUT_S, DEFAULT_EVENT_TIMEOUT_S, DEFAULT_GAP_S, DEFAULT_WEB_BENCH_PORT,
    WebBenchOptions, WebScenarioOptions, run_web_bench, run_web_scenario,
};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "gh-sim",
    about = "Genshin-Helper deterministic offline replay harness & diagnostic GT importer (dev-only)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run the whole app on a virtual desktop showing a recorded game (driven by tests/player).
    #[cfg(windows)]
    PlayHost {
        /// Recorded session directory (video.mkv + meta.jsonl).
        #[arg(long)]
        session: PathBuf,

        /// Explicit absolute path to ffmpeg.exe (never resolved via PATH).
        #[arg(long)]
        ffmpeg: PathBuf,

        #[arg(long)]
        port: u16,

        #[arg(long)]
        lan_port: u16,

        /// Start the app in standby, as with GenshinHelper.exe --standby.
        #[arg(long)]
        standby: bool,
    },

    /// Measure the FPS of the real game in this Windows session (driven by tests/realgame).
    #[cfg(windows)]
    GameFps {
        #[arg(long, default_value_t = 20.0)]
        seconds: f64,
    },

    /// Replay a recorded session or diagnostic bundle synchronously through production run_tick_worker.
    Replay {
        /// Path to session directory (minimap_rec, lossless video session, or diag_* bundle).
        source: PathBuf,

        /// Path to map datasets directory containing multimap_v4.json & terrain_n2_v4.npz.
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,

        /// Path to git-tracked verified_gt.json.
        #[arg(long, default_value = "tests/verified_gt.json")]
        gt_file: PathBuf,

        /// Optional offline HD tiles directory (overridden by <source>/assets_cache/tiles if present).
        #[arg(long)]
        tiles_dir: Option<PathBuf>,

        /// Optional offline underground overlays directory (overridden by <source>/assets_cache/ug_overlays if present).
        #[arg(long)]
        ug_dir: Option<PathBuf>,

        /// Optional offline paimon_tpl.npz cache file (overridden by <source>/assets_cache/paimon_tpl.npz if present).
        #[arg(long)]
        paimon_cache: Option<PathBuf>,

        /// Explicit absolute path to ffmpeg.exe (required for lossless video sessions; never resolved via PATH).
        #[arg(long)]
        ffmpeg: Option<PathBuf>,

        /// Optional maximum number of frames to process.
        #[arg(long)]
        max_frames: Option<usize>,

        /// Position delta threshold (world units) for regression drift-rate and streak metrics.
        #[arg(long, default_value_t = DEFAULT_DRIFT_THRESHOLD_W)]
        drift_threshold_w: f64,

        /// Exercise synchronous MMapViewEngine registration during M-Map ticks.
        #[arg(long)]
        verify_mmap_view: bool,

        /// Directory to save composited HUD/Radar preview PNGs overlaid on real frames.
        #[arg(long)]
        render_out: Option<PathBuf>,

        /// Burn the Mini-HUD (arrow, pin card, flashes) into every frame and write it as a demo
        /// clip: a .mp4/.mkv/.mov file (needs --ffmpeg) or a directory of PNG frames.
        #[arg(long)]
        video_out: Option<PathBuf>,

        /// Place the --video-out Mini-HUD and Radar as this GenshinHelper config.json does (read
        /// only), e.g. %APPDATA%\GenshinHelper\config.json. Without it the HUD sits under the
        /// minimap and no Radar is drawn.
        #[arg(long, requires = "video_out")]
        video_config: Option<PathBuf>,

        /// Frame rate of the --video-out clip. Above the session's rate each recorded frame is
        /// shown several times while the HUD and Radar keep moving smoothly, as in game.
        #[arg(long, requires = "video_out", default_value_t = 60.0)]
        video_fps: f64,

        /// The app's pin icon cache, read only, for Radar pin icons in --video-out, e.g.
        /// %LOCALAPPDATA%\GenshinHelper\cache\lan_icons. Default: the session's
        /// assets_cache\lan_icons if it has one, else plain markers.
        #[arg(long, requires = "video_out")]
        video_icons: Option<PathBuf>,

        /// HUD language for --video-out (vi or en); default: the replay's language.
        #[arg(long, requires = "video_out", value_parser = ["vi", "en"])]
        video_lang: Option<String>,

        /// Output height in pixels for a --video-out file (width keeps the aspect ratio).
        #[arg(long, requires = "video_out")]
        video_height: Option<u32>,

        /// x264 quality for a --video-out file, lower is better.
        #[arg(long, requires = "video_out", default_value_t = 18)]
        video_crf: u8,

        /// Pixelate x,y,w,h (source pixels) in every --video-out frame, e.g. an overlay showing a
        /// name. Repeat for more regions.
        #[arg(long, requires = "video_out", value_parser = gh_sim::video::parse_rect)]
        video_pixelate: Vec<gh_core::frame::RectI32>,

        /// Write structured report.json to this path.
        #[arg(long)]
        out: Option<PathBuf>,

        /// Bypass reading/writing the `.ghfc` decoded-frame cache for this replay.
        #[arg(long)]
        no_frame_cache: bool,

        /// Timing only: also run N 60 Hz heading ticks after each tracked frame, as the live loop
        /// does (3 is typical). Poses then differ from a normal replay.
        #[arg(long, default_value_t = 0)]
        heading_ticks: usize,
    },

    /// Copy an Alt+F12 diagnostic folder into scratch/diagnostics/ and record human-verified GT in tests/verified_gt.json.
    ImportDiag {
        /// Source diag_* directory to import.
        source: PathBuf,

        /// Destination diagnostics directory.
        #[arg(long, default_value = "scratch/diagnostics")]
        diagnostics_root: PathBuf,

        /// Git-tracked verified_gt.json path.
        #[arg(long, default_value = "tests/verified_gt.json")]
        gt_file: PathBuf,

        /// Mark bundle as non-M-Map / edge-compass that MUST be rejected (zero false-lock).
        #[arg(long)]
        expect_rejected: bool,

        /// Expected map_id for valid M-Map diagnostic bundles.
        #[arg(long)]
        map_id: Option<i32>,

        /// Optional human-verified world_x coordinate (must be paired with --y).
        #[arg(long, allow_hyphen_values = true)]
        x: Option<f64>,

        /// Optional human-verified world_y coordinate (must be paired with --x).
        #[arg(long, allow_hyphen_values = true)]
        y: Option<f64>,

        /// Short human note explaining this regression case.
        #[arg(long, default_value = "")]
        note: String,

        /// Overwrite existing destination directory or GT entry.
        #[arg(long)]
        force: bool,
    },

    /// Losslessly re-encode and/or trim a recorded video session (keeps 100% bit-exact RGB pixels).
    Compact {
        /// Source video session directory containing video.mkv & meta.jsonl.
        source: PathBuf,

        /// Explicit absolute path to ffmpeg.exe (never resolved via PATH).
        #[arg(long)]
        ffmpeg: PathBuf,

        /// Destination session directory (default: <source>_compact).
        #[arg(long)]
        out: Option<PathBuf>,

        /// First frame to keep (1-based inclusive, default 1).
        #[arg(long, default_value_t = 1)]
        start_frame: usize,

        /// Last frame to keep (1-based inclusive, default last frame).
        #[arg(long)]
        end_frame: Option<usize>,

        /// Compaction profile: archive (libx265 4:4:4 crf 22, ~39x smaller), near-lossless (libx264rgb crf 18), or lossless (libx264rgb qp 0).
        #[arg(long, default_value = "archive")]
        profile: String,

        /// Optional CRF override for archive (default 22) or near-lossless (default 18).
        #[arg(long)]
        crf: Option<u8>,

        /// Encoder speed/compression preset (e.g. fast, medium, slow).
        #[arg(long, default_value = "fast")]
        preset: String,

        /// Overwrite existing destination directory.
        #[arg(long)]
        force: bool,
    },

    /// Run offline QA regression checks across all recorded sessions against blessed poses.
    Qa {
        /// Directory containing recorded QA sessions (default: scratch/qa_sessions).
        #[arg(long, default_value = "scratch/qa_sessions")]
        sessions: PathBuf,

        /// Path to map datasets directory containing multimap_v4.json & terrain_n2_v4.npz.
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,

        /// Explicit absolute path to ffmpeg.exe (required for video sessions; never resolved via PATH).
        #[arg(long)]
        ffmpeg: Option<PathBuf>,

        /// Path to git-tracked QA baseline JSON (default: tests/qa_baseline.json).
        #[arg(long, default_value = "tests/qa_baseline.json")]
        baseline: PathBuf,

        /// Path to git-tracked verified_gt.json.
        #[arg(long, default_value = "tests/verified_gt.json")]
        gt_file: PathBuf,

        /// Directory containing scripted scenario JSON files (default: tests/scenarios).
        #[arg(long)]
        scenarios: Option<PathBuf>,

        /// Optional session name filter (repeatable: --only sess_A --only sess_B).
        #[arg(long)]
        only: Vec<String>,

        /// Optional output directory where qa_report.json will be written.
        #[arg(long)]
        out: Option<PathBuf>,

        /// Record fresh blessed_poses.jsonl and update tests/qa_baseline.json (requires explicit user approval).
        #[arg(long)]
        bless: bool,

        /// Number of parallel worker threads (`1` = serial path; omit = auto from CPU/RAM).
        #[arg(long, short = 'j')]
        jobs: Option<usize>,

        /// Disable input-keyed QA result caching for this run.
        #[arg(long)]
        no_cache: bool,

        /// Bypass reading/writing the `.ghfc` decoded-frame cache (and OCR cache) for this run.
        #[arg(long)]
        no_frame_cache: bool,

        /// Optional override directory for QA result cache files.
        #[arg(long)]
        cache_dir: Option<PathBuf>,

        /// Optional directory to write `<session>.jsonl` ObservedFrame poses (bypasses cache read).
        #[arg(long)]
        dump_poses_dir: Option<PathBuf>,

        /// Run only scripted scenarios matching --only (skipping full video session replays).
        #[arg(long)]
        scenarios_only: bool,

        /// Optional CLI override for per-frame position drift threshold (world units).
        #[arg(long, allow_hyphen_values = true)]
        pos_threshold_w: Option<f64>,

        /// Optional CLI override for max frames allowed above pos-threshold-w.
        #[arg(long)]
        max_over_threshold: Option<usize>,

        /// Optional CLI override for max map_id mismatches vs blessed.
        #[arg(long)]
        max_map_mismatches: Option<usize>,

        /// Optional CLI override for max frames that lost tracking vs blessed.
        #[arg(long)]
        max_lost_pos_frames: Option<usize>,

        /// Optional CLI override for max drop in map_m_synced_count vs baseline.
        #[arg(long)]
        max_map_m_synced_drop: Option<usize>,

        /// Optional CLI override for max drop in mmap_view_acquired vs baseline.
        #[arg(long)]
        max_mmap_view_drop: Option<usize>,

        /// Optional CLI stricter floor for mmap_view_acquired per session.
        #[arg(long)]
        min_mmap_view_acquired: Option<usize>,

        /// Optional CLI stricter ceiling for p95 position delta vs blessed (world units).
        #[arg(long, allow_hyphen_values = true)]
        max_p95_pos_delta_w: Option<f64>,

        /// Optional CLI stricter ceiling for max position delta vs blessed (world units).
        #[arg(long, allow_hyphen_values = true)]
        max_pos_delta_w: Option<f64>,
    },

    /// Replay recorded sessions and extract every M-Map SYNC_POSITION_ONLY payload into a scenario JSON.
    WebScenario {
        /// Directory containing recorded sessions (default: scratch/qa_sessions).
        #[arg(long, default_value = "scratch/qa_sessions")]
        sessions: PathBuf,

        /// Path to map datasets directory containing multimap_v4.json & terrain_n2_v4.npz.
        #[arg(long, default_value = "data")]
        data_dir: PathBuf,

        /// Explicit absolute path to ffmpeg.exe (required for video sessions; never resolved via PATH).
        #[arg(long)]
        ffmpeg: Option<PathBuf>,

        /// Optional session name filter (repeatable: --only sess_A --only sess_B).
        #[arg(long)]
        only: Vec<String>,

        /// Output JSON file path for the extracted web benchmark scenario.
        #[arg(long)]
        out: PathBuf,
    },

    /// Benchmark HoYoLAB web map SYNC_POSITION_ONLY response latency against a scenario file.
    WebBench {
        /// Path to scenario JSON generated by `gh-sim web-scenario`.
        #[arg(long)]
        scenario: PathBuf,

        /// Localhost port for SyncServer (refuses with exit 2 if already bound).
        #[arg(long, default_value_t = DEFAULT_WEB_BENCH_PORT)]
        port: u16,

        /// Max seconds to wait for extension poll + warm-up feedback.
        #[arg(long, default_value_t = DEFAULT_CONNECT_TIMEOUT_S)]
        connect_timeout_s: f64,

        /// Max seconds to wait for each measured event's SYNC_POSITION_ONLY feedback.
        #[arg(long, default_value_t = DEFAULT_EVENT_TIMEOUT_S)]
        event_timeout_s: f64,

        /// Delay in seconds between consecutive broadcast events.
        #[arg(long, default_value_t = DEFAULT_GAP_S)]
        gap_s: f64,

        /// Optional maximum number of measured events after the warm-up event.
        #[arg(long)]
        limit: Option<usize>,

        /// Optional output directory where web_bench_report.json will be written.
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// Render unified HoYoLAB-style Native World Map screenshots across 5 languages x 2 DPIs (dev-only).
    RenderWorldMap {
        /// Output directory for PNG screenshots.
        #[arg(long)]
        out: PathBuf,
    },

    /// Validate data-driven still-frame UI layout, crop, M-Map locate, and global-relocate fixtures.
    Frames {
        /// Directory containing frame fixture JSON files.
        #[arg(long, default_value = DEFAULT_FRAME_FIXTURES_DIR)]
        dir: PathBuf,

        /// Optional repository root override for resolving repo-relative fixture image paths.
        #[arg(long)]
        repo_root: Option<PathBuf>,

        /// Path to map datasets directory containing multimap_v4.json & terrain_n2_v4.npz.
        #[arg(long, default_value = DEFAULT_DATA_DIR)]
        data_dir: PathBuf,

        /// Optional directory containing recorded QA sessions (for `session_frame` fixtures).
        #[arg(long)]
        sessions: Option<PathBuf>,

        /// Explicit absolute path to ffmpeg.exe (for `session_frame` fixtures; never resolved via PATH).
        #[arg(long)]
        ffmpeg: Option<PathBuf>,

        /// Number of parallel worker threads (`1` = serial path; omit = auto).
        #[arg(long, short = 'j')]
        jobs: Option<usize>,

        /// Disable persistent crop & relocator caches for this run.
        #[arg(long)]
        no_cache: bool,

        /// Optional path to write structured FramesReport JSON.
        #[arg(long)]
        json_out: Option<PathBuf>,
    },
}

/// Windows may put a hidden, windowless process on the efficiency cores, which made the same QA run
/// take 100 s instead of 56 s. Priority is unaffected, so `check.ps1` still runs this at BelowNormal.
#[cfg(windows)]
fn opt_out_of_efficiency_mode() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: `state` is a valid, correctly sized struct for `ProcessPowerThrottling`.
    let res = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            std::ptr::from_ref(&state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if let Err(e) = res {
        tracing::warn!("could not opt out of Windows efficiency mode: {e}");
    }
}

fn main() {
    let cli = Cli::parse();
    // The app sets up its own logging, so it must run before the subscriber below exists.
    #[cfg(windows)]
    if let Cmd::PlayHost { session, ffmpeg, port, lan_port, standby } = cli.cmd {
        opt_out_of_efficiency_mode();
        if let Err(err) = gh_sim::play::run_play_host(gh_sim::play::PlayHostOptions {
            session,
            ffmpeg,
            port,
            lan_port,
            standby,
        }) {
            eprintln!("[gh-sim play-host] ERROR: {err}");
            std::process::exit(2);
        }
        return;
    }
    #[cfg(windows)]
    if let Cmd::GameFps { seconds } = cli.cmd {
        match gh_sim::game_fps::run_game_fps(seconds) {
            Ok(v) => println!("{v}"),
            Err(err) => {
                eprintln!("[gh-sim game-fps] ERROR: {err}");
                std::process::exit(2);
            }
        }
        return;
    }
    let targets = std::env::var("RUST_LOG")
        .ok()
        .filter(|raw| !raw.trim().is_empty())
        .and_then(|raw| raw.parse::<tracing_subscriber::filter::Targets>().ok())
        .unwrap_or_else(|| {
            tracing_subscriber::filter::Targets::new()
                .with_default(tracing_subscriber::filter::LevelFilter::WARN)
        });
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        let _ = tracing_subscriber::registry()
            .with(targets)
            .with(tracing_subscriber::fmt::layer())
            .try_init();
    }
    #[cfg(windows)]
    opt_out_of_efficiency_mode();

    match cli.cmd {
        #[cfg(windows)]
        Cmd::PlayHost { .. } | Cmd::GameFps { .. } => unreachable!("handled above"),
        Cmd::Replay {
            source,
            data_dir,
            gt_file,
            tiles_dir,
            ug_dir,
            paimon_cache,
            ffmpeg,
            max_frames,
            drift_threshold_w,
            verify_mmap_view,
            render_out,
            video_out,
            video_lang,
            video_height,
            video_crf,
            video_pixelate,
            video_config,
            video_fps,
            video_icons,
            out,
            no_frame_cache,
            heading_ticks,
        } => {
            let layout = match video_config
                .as_deref()
                .map(gh_sim::video::VideoLayout::load)
                .transpose()
            {
                Ok(layout) => layout,
                Err(err) => {
                    eprintln!("[gh-sim replay] ERROR: {err}");
                    std::process::exit(2);
                }
            };
            let video = video_out.map(|out| gh_sim::video::VideoRenderOptions {
                out,
                lang: video_lang,
                height: video_height,
                crf: video_crf,
                pixelate: video_pixelate,
                layout,
                fps: Some(video_fps),
                icons: video_icons,
            });
            let res = run_replay(&ReplayOptions {
                heading_ticks,
                source_dir: source,
                data_dir,
                gt_file,
                tiles_dir,
                ug_dir,
                paimon_cache_path: paimon_cache,
                ffmpeg_path: ffmpeg,
                ffmpeg_threads: None,
                max_frames,
                drift_threshold_w,
                verify_mmap_view,
                render_out,
                out_report: out.clone(),
                video,
                no_frame_cache,
                frame_cache_dir: None,
            });
            match res {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).expect("serialize replay report")
                    );
                    if report.accuracy.has_verified_gt && report.accuracy.false_lock_count > 0 {
                        std::process::exit(1);
                    }
                }
                Err(err) => {
                    eprintln!("[gh-sim replay] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::ImportDiag {
            source,
            diagnostics_root,
            gt_file,
            expect_rejected,
            map_id,
            x,
            y,
            note,
            force,
        } => {
            let ref_xy = match (x, y) {
                (Some(wx), Some(wy)) if wx.is_finite() && wy.is_finite() => Some([wx, wy]),
                (None, None) => None,
                _ => {
                    eprintln!("[gh-sim import-diag] ERROR: --x and --y must be specified together");
                    std::process::exit(2);
                }
            };
            match import_diagnostic_bundle(&ImportDiagArgs {
                source_dir: source,
                diagnostics_root,
                gt_file,
                expect_rejected,
                expected_map_id: map_id,
                ref_xy,
                note,
                force,
            }) {
                Ok(outcome) => {
                    println!(
                        "Imported {} ({} files copied -> {}), updated {}",
                        outcome.bundle_name,
                        outcome.files_copied,
                        outcome.dest_dir.display(),
                        outcome.gt_file.display()
                    );
                }
                Err(err) => {
                    eprintln!("[gh-sim import-diag] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::Compact {
            source,
            ffmpeg,
            out,
            start_frame,
            end_frame,
            profile,
            crf,
            preset,
            force,
        } => {
            let parsed_profile = match CompactProfile::parse(&profile) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("[gh-sim compact] ERROR: {err}");
                    std::process::exit(2);
                }
            };
            match run_compact(&CompactOptions {
                source_dir: source,
                out_dir: out,
                ffmpeg_path: ffmpeg,
                start_frame,
                end_frame,
                profile: parsed_profile,
                crf,
                preset,
                force,
            }) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).expect("serialize compact report")
                    );
                }
                Err(err) => {
                    eprintln!("[gh-sim compact] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::Qa {
            sessions,
            data_dir,
            ffmpeg,
            baseline,
            gt_file,
            scenarios,
            only,
            out,
            bless,
            jobs,
            no_cache,
            no_frame_cache,
            cache_dir,
            dump_poses_dir,
            scenarios_only,
            pos_threshold_w,
            max_over_threshold,
            max_map_mismatches,
            max_lost_pos_frames,
            max_map_m_synced_drop,
            max_mmap_view_drop,
            min_mmap_view_acquired,
            max_p95_pos_delta_w,
            max_pos_delta_w,
        } => {
            let res = run_qa(&QaOptions {
                sessions_dir: sessions,
                data_dir,
                ffmpeg_path: ffmpeg,
                baseline_path: baseline,
                gt_file,
                scenarios_dir: scenarios,
                only,
                out_dir: out,
                bless,
                overrides: QaThresholdOverrides {
                    pos_threshold_w,
                    max_over_threshold_frames: max_over_threshold,
                    max_map_mismatches,
                    max_lost_pos_frames,
                    max_map_m_synced_drop,
                    max_mmap_view_drop,
                    min_mmap_view_acquired,
                    max_p95_pos_delta_w,
                    max_pos_delta_w,
                },
                jobs,
                no_cache,
                no_frame_cache,
                cache_dir,
                dump_poses_dir,
                scenarios_only,
            });
            match res {
                Ok(report) => {
                    if !report.passed {
                        std::process::exit(1);
                    }
                }
                Err(err) => {
                    eprintln!("[gh-sim qa] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::WebScenario {
            sessions,
            data_dir,
            ffmpeg,
            only,
            out,
        } => {
            let res = run_web_scenario(&WebScenarioOptions {
                sessions_dir: sessions,
                data_dir,
                ffmpeg_path: ffmpeg,
                only,
                out_path: out,
            });
            match res {
                Ok(_) => {}
                Err(err) => {
                    eprintln!("[gh-sim web-scenario] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::WebBench {
            scenario,
            port,
            connect_timeout_s,
            event_timeout_s,
            gap_s,
            limit,
            out,
        } => {
            let res = run_web_bench(&WebBenchOptions {
                scenario_path: scenario,
                port,
                connect_timeout_s,
                event_timeout_s,
                gap_s,
                limit,
                out_dir: out,
            });
            match res {
                Ok(report) => {
                    if !report.passed {
                        std::process::exit(1);
                    }
                }
                Err(err) => {
                    eprintln!("[gh-sim web-bench] ERROR: {err}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::RenderWorldMap { out } => {
            if let Err(err) = std::fs::create_dir_all(&out) {
                eprintln!("[gh-sim render-world-map] ERROR: {err}");
                std::process::exit(2);
            }
            let mut count = 0usize;
            let mut write_shot = |fname: &str,
                                  snap: &gh_hud::world_map::WorldMapSnapshot,
                                  ui: &gh_hud::world_map::WorldMapUiState,
                                  w: f32,
                                  h: f32,
                                  dpi: f32| {
                match gh_hud::world_map::render_world_map_png(snap, ui, w, h, dpi, None) {
                    Ok(bytes) => {
                        if let Err(e) = std::fs::write(out.join(fname), bytes) {
                            eprintln!("[gh-sim render-world-map] write {fname}: {e}");
                            std::process::exit(2);
                        }
                        count += 1;
                    }
                    Err(e) => {
                        eprintln!("[gh-sim render-world-map] render {fname}: {e}");
                        std::process::exit(2);
                    }
                }
            };
            let dw = gh_hud::world_map::DEFAULT_WM_W;
            let dh = gh_hud::world_map::DEFAULT_WM_H;
            for lang in ["vi", "en", "ja", "ru", "zh-hans"] {
                let snap = gh_hud::world_map::sample_snapshot(lang, false);
                let mut ui = gh_hud::world_map::WorldMapUiState::default();
                ui.sync_to_player(&snap, true);
                write_shot(&format!("{lang}_100_map.png"), &snap, &ui, dw, dh, 1.0);

                let snap_pin = gh_hud::world_map::sample_snapshot(lang, true);
                let mut ui_pin = gh_hud::world_map::WorldMapUiState::default();
                ui_pin.sync_to_player(&snap_pin, true);
                ui_pin.selected_pin_id = Some("900101".to_owned());
                ui_pin.right_drawer =
                    gh_hud::world_map::RightDrawerMode::PinDetail("900101".to_owned());
                write_shot(&format!("{lang}_100_pin_drawer.png"), &snap_pin, &ui_pin, dw, dh, 1.0);
            }
            for lang in ["vi", "en"] {
                let snap = gh_hud::world_map::sample_snapshot(lang, false);
                for (tab, slug) in [
                    (gh_hud::world_map::SettingsTab::Control, "control"),
                    (gh_hud::world_map::SettingsTab::Hotkeys, "hotkeys"),
                    (gh_hud::world_map::SettingsTab::RoutesDiag, "routes"),
                ] {
                    let mut ui = gh_hud::world_map::WorldMapUiState::default();
                    ui.sync_to_player(&snap, true);
                    ui.right_drawer = gh_hud::world_map::RightDrawerMode::Settings(tab);
                    write_shot(&format!("{lang}_100_settings_{slug}.png"), &snap, &ui, dw, dh, 1.0);
                }
                for (rtab, slug) in [
                    (gh_hud::world_map::RoutesDrawerTab::Library, "library"),
                    (gh_hud::world_map::RoutesDrawerTab::Import, "import"),
                    (gh_hud::world_map::RoutesDrawerTab::Community, "community"),
                ] {
                    let mut ui = gh_hud::world_map::WorldMapUiState::default();
                    ui.sync_to_player(&snap, true);
                    ui.right_drawer = gh_hud::world_map::RightDrawerMode::Routes(rtab);
                    write_shot(&format!("{lang}_100_routes_{slug}.png"), &snap, &ui, dw, dh, 1.0);
                }
            }
            let snap_vi_extra = gh_hud::world_map::sample_snapshot("vi", false);
            let mut ui_rp = gh_hud::world_map::WorldMapUiState::default();
            ui_rp.sync_to_player(&snap_vi_extra, true);
            ui_rp.region_picker_open = true;
            write_shot("vi_100_region_picker.png", &snap_vi_extra, &ui_rp, dw, dh, 1.0);

            let mut ui_rs = gh_hud::world_map::WorldMapUiState::default();
            ui_rs.sync_to_player(&snap_vi_extra, true);
            ui_rs.right_drawer = gh_hud::world_map::RightDrawerMode::RouteSections;
            write_shot("vi_100_route_sections.png", &snap_vi_extra, &ui_rs, dw, dh, 1.0);

            let mut ui_rr = gh_hud::world_map::WorldMapUiState::default();
            ui_rr.sync_to_player(&snap_vi_extra, true);
            ui_rr.route_reset_menu_open = true;
            write_shot("vi_100_route_reset_menu.png", &snap_vi_extra, &ui_rr, dw, dh, 1.0);

            let mut ui_ctrl_bot = gh_hud::world_map::WorldMapUiState::default();
            ui_ctrl_bot.sync_to_player(&snap_vi_extra, true);
            ui_ctrl_bot.right_drawer =
                gh_hud::world_map::RightDrawerMode::Settings(gh_hud::world_map::SettingsTab::Control);
            ui_ctrl_bot.drawer_scroll_y = 9999.0;
            write_shot("vi_100_settings_control_bottom.png", &snap_vi_extra, &ui_ctrl_bot, dw, dh, 1.0);

            let mut ui_lang = gh_hud::world_map::WorldMapUiState::default();
            ui_lang.sync_to_player(&snap_vi_extra, true);
            ui_lang.lang_menu_open = true;
            write_shot("vi_100_lang_menu.png", &snap_vi_extra, &ui_lang, dw, dh, 1.0);

            let mut snap_vi_empty = gh_hud::world_map::sample_snapshot("vi", false);
            snap_vi_empty.pins = std::sync::Arc::new(Vec::new());
            snap_vi_empty.target = None;
            snap_vi_empty.pin_source_mode = "no_browser_local".to_owned();
            let ui_empty = gh_hud::world_map::WorldMapUiState::default();
            write_shot("vi_100_empty_onboarding.png", &snap_vi_empty, &ui_empty, dw, dh, 1.0);
            write_shot("vi_100_empty_onboarding_min.png", &snap_vi_empty, &ui_empty, 900.0, 600.0, 1.0);
            let mut snap_en_empty = gh_hud::world_map::sample_snapshot("en", false);
            snap_en_empty.pins = std::sync::Arc::new(Vec::new());
            snap_en_empty.target = None;
            snap_en_empty.pin_source_mode = "no_browser_local".to_owned();
            write_shot("en_100_empty_onboarding_min.png", &snap_en_empty, &ui_empty, 900.0, 600.0, 1.0);

            let mut snap_vi_live_ov = gh_hud::world_map::sample_snapshot("vi", false);
            snap_vi_live_ov.pin_source_mode = "browser_live".to_owned();
            snap_vi_live_ov.active_web_provider = "hoyolab".to_owned();
            snap_vi_live_ov.web_filter_overridden = true;
            let mut ui_live_ov = gh_hud::world_map::WorldMapUiState::default();
            ui_live_ov.sync_to_player(&snap_vi_live_ov, true);
            write_shot("vi_100_live_override.png", &snap_vi_live_ov, &ui_live_ov, dw, dh, 1.0);

            let mut snap_vi_prev = gh_hud::world_map::sample_snapshot("vi", false);
            snap_vi_prev.comm_preview = Some(gh_hud::world_map::CommunityPreviewUiData {
                pack_id: "pack_a".to_owned(),
                source: "bettergi".to_owned(),
                title: "Nấm Philia".to_owned(),
                map_id: 2,
                branches: vec![gh_hud::world_map::CommunityPreviewBranchRow {
                    label: "Mondstadt".to_owned(),
                    segments: vec![
                        gh_hud::world_map::CommunityPreviewSegRow {
                            rel_path: "a/seg1.json".to_owned(),
                            label: "Thanh Tuyền Trấn".to_owned(),
                            spot_count_hint: 12,
                            default_selected: true,
                        },
                        gh_hud::world_map::CommunityPreviewSegRow {
                            rel_path: "a/seg2.json".to_owned(),
                            label: "Tửu Trang Dawn".to_owned(),
                            spot_count_hint: 8,
                            default_selected: false,
                        },
                    ],
                }],
            });
            let mut ui_comm_prev = gh_hud::world_map::WorldMapUiState::default();
            ui_comm_prev.sync_to_player(&snap_vi_prev, true);
            ui_comm_prev.right_drawer = gh_hud::world_map::RightDrawerMode::Routes(
                gh_hud::world_map::RoutesDrawerTab::Community,
            );
            ui_comm_prev.comm_preview_pack_key = Some("bettergi:pack_a".to_owned());
            write_shot("vi_100_routes_comm_preview.png", &snap_vi_prev, &ui_comm_prev, dw, dh, 1.0);
            let snap_vi = gh_hud::world_map::sample_snapshot("vi", false);
            let mut ui_col = gh_hud::world_map::WorldMapUiState::default();
            ui_col.sync_to_player(&snap_vi, true);
            ui_col.sidebar_collapsed = true;
            ui_col.follow_player = false;
            write_shot("vi_100_collapsed.png", &snap_vi, &ui_col, dw, dh, 1.0);

            let mut ui_150_vi = gh_hud::world_map::WorldMapUiState::default();
            ui_150_vi.sync_to_player(&snap_vi, true);
            write_shot("vi_150_map.png", &snap_vi, &ui_150_vi, dw, dh, 1.5);

            let snap_zh = gh_hud::world_map::sample_snapshot("zh-hans", false);
            let mut ui_150_zh = gh_hud::world_map::WorldMapUiState::default();
            ui_150_zh.sync_to_player(&snap_zh, true);
            write_shot("zh-hans_150_map.png", &snap_zh, &ui_150_zh, dw, dh, 1.5);

            let snap_en = gh_hud::world_map::sample_snapshot("en", false);
            let mut ui_min = gh_hud::world_map::WorldMapUiState::default();
            ui_min.sync_to_player(&snap_en, true);
            write_shot(
                "en_100_map_min.png",
                &snap_en,
                &ui_min,
                gh_hud::world_map::MIN_WM_W,
                gh_hud::world_map::MIN_WM_H,
                1.0,
            );
            println!("[gh-sim render-world-map] wrote {count} PNGs to {}", out.display());
        }
        Cmd::Frames {
            dir,
            repo_root,
            data_dir,
            sessions,
            ffmpeg,
            jobs,
            no_cache,
            json_out,
        } => match run_frames(&FramesOptions {
            dir,
            repo_root,
            data_dir,
            sessions_dir: sessions,
            ffmpeg_path: ffmpeg,
            jobs,
            no_cache,
            crop_cache_dir: None,
            relocator_cache_dir: None,
            result_cache_dir: None,
            json_out,
        }) {
            Ok(report) => {
                if report.fail > 0 {
                    std::process::exit(1);
                }
            }
            Err(err) => {
                eprintln!("[gh-sim frames] ERROR: {err}");
                std::process::exit(2);
            }
        },
    }
}
