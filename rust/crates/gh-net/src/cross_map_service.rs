//! Cross-map progress importer service (`gh-net::cross_map_service`).
//!
//! Orchestrates all 6 sync directions across HoYoLAB <-> Appsample <-> Kongying Tavern:
//! 1. Cached HoYoLAB public static `point/list` + `label/tree` fetching across all 7 permanent maps.
//! 2. Dynamic Kongying Tavern guest OAuth bootstrap + cached areas/items/anchors + `list_byid` /
//!    per-map `list_byinfo` catalog resolution (zero hardcoded credentials).
//! 3. `POST /cross_map_import_preview` producing confidence-tiered per-map import plans.
//! 4. `GET/POST /cross_map_import_history` managing atomic 1-click Undo Rollback snapshots.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufReader, Read};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::guide_video::{is_kongying_video_extra_item, kongying_video_extra_file_name};
use crate::hoyo_pts_stream::StreamedHoyoPoints;
use crate::pin_guide::OfficialMapSite;
use gh_core::atomic_io::{
    create_dir_all_no_reparse, ensure_no_reparse_in_path, is_reparse_or_symlink,
    open_file_no_follow_read, read_to_string_no_follow_bounded, write_bytes_atomic,
};
use gh_core::cross_map_import::{
    AppsampleMarkerLite, HoyolabPointLite, KongyingMarkerLite, MapImportPlan, PERMANENT_MAP_IDS,
    classify_kongying_item_name, hoyolab_labels_for_kongying_group,
    kongying_area_code_to_hoyolab_map_id, match_appsample_map_to_hoyolab,
    match_appsample_map_to_kongying, match_hoyolab_map_to_appsample, match_hoyolab_map_to_kongying,
    match_official_map_by_id,
    match_kongying_map_to_appsample, match_kongying_map_to_hoyolab, parse_appsample_markers_v5,
    parse_hoyolab_points_lite, puzzle_chest_label_ids_from_tree,
};
use gh_core::map_bridge::{
    CategoryRegistry, KongyingAdapter, TransferSummary, format_kongying_time, parse_hoyolab_export,
};
use gh_core::{CoreError, CoreResult};
use reqwest::{Client, Url, redirect};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONNECTION, HeaderMap, HeaderName, HeaderValue,
    USER_AGENT,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const HEADER_RPC_MAP_VERSION: HeaderName = HeaderName::from_static("x-rpc-map_version");
const HOYOLAB_STATIC_BASE: &str =
    "https://sg-public-api-static.hoyolab.com/common/map_user/ys_obc";
const MIYOUSHE_STATIC_BASE: &str =
    "https://api-takumi-static.mihoyo.com/common/map_user/ys_obc";
const KONGYING_WEB_ROOT: &str = "https://v3.yuanshen.site";
const KONGYING_API_BASE: &str = "https://cloud.yuanshen.site";
const ALLOWED_CROSSMAP_HOSTS: &[&str] = &[
    "sg-public-api-static.hoyolab.com",
    "api-takumi-static.mihoyo.com",
    "v3.yuanshen.site",
    "cloud.yuanshen.site",
];

const HOYOLAB_CACHE_TTL_SECS: u64 = 12 * 3600;
const HOYOLAB_POINT_LIST_MAX_ATTEMPTS: usize = 3;
const HOYOLAB_POINT_LIST_TIMEOUT: Duration = Duration::from_secs(60);
const HOYOLAB_POINT_LIST_RETRY_BUDGET: Duration = Duration::from_secs(90);
const HOYOLAB_POINT_LIST_RETRY_BASE_DELAY: Duration = Duration::from_millis(800);
const KONGYING_REF_CACHE_TTL_SECS: u64 = 24 * 3600;
const MAX_UNDO_SNAPSHOTS: usize = 10;
const MAX_UNDO_SNAPSHOT_MAPS: usize = 32;
const MAX_UNDO_SNAPSHOT_PINS: usize = 200_000;
const MAX_INLINE_IMPORT_MAPS: usize = 32;
const MAX_INLINE_IMPORT_ITEMS: usize = 200_000;
const MAX_INLINE_KONGYING_ANCHORS: usize = 50_000;
const MAX_CROSSMAP_CACHE_JSON_BYTES: usize = 64 * 1024 * 1024;
const MAX_HOYOLAB_POINTS_BYTES: usize = 64 * 1024 * 1024;
const MAX_KONGYING_API_BYTES: usize = 16 * 1024 * 1024;
const MAX_KONGYING_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_KONGYING_JS_BYTES: usize = 16 * 1024 * 1024;
const MAX_KONGYING_SCRIPTS: usize = 24;

static HISTORY_FILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn read_cached_json_bounded(path: &Path) -> Option<Value> {
    let file = open_file_no_follow_read(path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_CROSSMAP_CACHE_JSON_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_CROSSMAP_CACHE_JSON_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_allowed_crossmap_redirect_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url
            .host_str()
            .is_some_and(|h| ALLOWED_CROSSMAP_HOSTS.iter().any(|a| h.eq_ignore_ascii_case(a)))
}

fn build_http_client_with_redirect(policy: redirect::Policy) -> CoreResult<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0.0.0",
        ),
    );
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    Client::builder()
        .default_headers(headers)
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(25))
        .timeout(Duration::from_secs(30))
        .redirect(policy)
        .build()
        .map_err(|e| CoreError::Sync(format!("HTTP client init failed: {e}")))
}

fn build_http_client() -> CoreResult<Client> {
    let policy = redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("too many redirects");
        }
        if is_allowed_crossmap_redirect_url(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirect target blocked by cross-map host allowlist")
        }
    });
    build_http_client_with_redirect(policy)
}

fn build_no_redirect_http_client() -> CoreResult<Client> {
    build_http_client_with_redirect(redirect::Policy::none())
}

async fn read_limited_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> CoreResult<Vec<u8>> {
    let status = resp.status();
    if !status.is_success() {
        return Err(CoreError::Sync(format!(
            "{label}: HTTP {}",
            status.as_u16()
        )));
    }
    let content_encoding = crate::http_encoding::extract_content_encoding(resp.headers());
    let expected_wire_len = resp.content_length();
    if let Some(cl) = expected_wire_len
        && cl > max_bytes as u64
    {
        return Err(CoreError::Sync(format!(
            "{label}: content length {cl} exceeds cap {max_bytes}"
        )));
    }
    let init_cap = expected_wire_len
        .and_then(|cl| usize::try_from(cl).ok())
        .unwrap_or(8192)
        .min(max_bytes)
        .min(256 * 1024);
    let mut out = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        CoreError::Sync(format!(
            "{label}: read failed after {} bytes: {}",
            out.len(),
            crate::http_encoding::format_reqwest_error_chain(&e)
        ))
    })? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CoreError::Sync(format!(
                "{label}: response exceeded size cap {max_bytes}"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    if let Some(cl) = expected_wire_len
        && (out.len() as u64) != cl
    {
        return Err(CoreError::Sync(format!(
            "{label}: truncated response body ({} of {cl} bytes)",
            out.len()
        )));
    }
    if crate::http_encoding::is_gzip_encoding(content_encoding.as_deref()) && out.len() >= 64 * 1024
    {
        let lbl = label.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::http_encoding::decode_response_body_bounded(
                out,
                content_encoding.as_deref(),
                max_bytes,
                &lbl,
            )
        })
        .await
        .map_err(|e| CoreError::Sync(format!("{label}: gzip worker failed: {e}")))?
    } else {
        crate::http_encoding::decode_response_body_bounded(
            out,
            content_encoding.as_deref(),
            max_bytes,
            label,
        )
    }
}

fn file_is_fresh(path: &Path, ttl_secs: u64) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age.as_secs() < ttl_secs)
}

// ---------------------------------------------------------------------------
// HoYoLAB Public Static Point/Tree Cache
// ---------------------------------------------------------------------------

fn read_cached_hoyo_points_stream(path: &Path) -> Option<StreamedHoyoPoints> {
    ensure_no_reparse_in_path(path).ok()?;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_HOYOLAB_POINTS_BYTES as u64 {
        return None;
    }
    let file = open_file_no_follow_read(path).ok()?;
    serde_json::from_reader(BufReader::new(file.take(MAX_HOYOLAB_POINTS_BYTES as u64))).ok()
}

fn streamed_to_hoyolab_points_lite(
    parsed: StreamedHoyoPoints,
    label_tree_envelope: Option<&Value>,
) -> CoreResult<Vec<HoyolabPointLite>> {
    let mut label_names: HashMap<i64, String> = HashMap::with_capacity(parsed.label_list.len());
    for lbl in parsed.label_list {
        if let Some(id) = lbl.id {
            let name = lbl.name.unwrap_or_default().replace('\u{00a0}', " ");
            label_names.insert(id, name);
        }
    }
    let puzzle_lids = puzzle_chest_label_ids_from_tree(label_tree_envelope);
    let raw_points = parsed.point_list.ok_or_else(|| {
        CoreError::InvalidData("Missing point_list array in HoYoLAB payload".into())
    })?;
    let mut out = Vec::with_capacity(raw_points.len());
    for pt in raw_points {
        let Some(id) = pt.id else { continue };
        let Some(label_id) = pt.label_id else { continue };
        let Some(x_pos) = pt.x_pos else { continue };
        let Some(y_pos) = pt.y_pos else { continue };
        let (group_id, floor_id) = match pt.point_group {
            Some(pg) => (pg.group_id.or(pg.id), pg.floor_id),
            None => (None, pt.floor_id),
        };
        let label_name = label_names.get(&label_id).cloned().unwrap_or_default();
        let is_puzzle_chest = puzzle_lids.contains(&label_id);
        out.push(HoyolabPointLite {
            id,
            label_id,
            x_pos,
            y_pos,
            group_id,
            floor_id,
            label_name,
            is_puzzle_chest,
        });
    }
    Ok(out)
}

fn is_valid_hoyo_points(parsed: &StreamedHoyoPoints) -> bool {
    parsed.retcode.unwrap_or(0) == 0 && parsed.point_list.is_some()
}

fn is_retryable_hoyolab_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

async fn fetch_hoyolab_map_points_cached(
    client: &Client,
    cache_dir: &Path,
    map_id: i64,
    site: OfficialMapSite,
) -> CoreResult<Vec<HoyolabPointLite>> {
    // Each site keeps its own cache: a few pins and labels exist on one of them only.
    let (base, miyoushe_cache);
    let cache_dir = match site {
        OfficialMapSite::Hoyolab => {
            base = HOYOLAB_STATIC_BASE;
            cache_dir
        }
        OfficialMapSite::Miyoushe => {
            base = MIYOUSHE_STATIC_BASE;
            miyoushe_cache = cache_dir.join("crossmap_miyoushe");
            miyoushe_cache.as_path()
        }
    };
    fetch_hoyolab_map_points_from_base(
        client,
        cache_dir,
        map_id,
        base,
        HOYOLAB_POINT_LIST_RETRY_BASE_DELAY,
    )
    .await
}

#[derive(Deserialize)]
struct RawHoyoPointListCheck {
    #[serde(default)]
    retcode: Option<i64>,
    #[serde(default)]
    data: Option<RawHoyoDataCheck>,
}

#[derive(Deserialize)]
struct RawHoyoDataCheck {
    #[serde(default)]
    point_list: Option<Vec<serde::de::IgnoredAny>>,
}

/// Lightweight HoYoLAB public static point/list cache hydrator for pure-Rust No-Browser mode.
/// Validates `retcode == 0` and presence of a valid `data.point_list` array without allocating
/// `Vec<HoyolabPointLite>`, then persists the raw JSON atomically.
pub(crate) fn ensure_hoyolab_raw_cache_blocking(
    cache_dir: &Path,
    map_id: i64,
    force_refresh: bool,
) -> CoreResult<()> {
    let pt_cache = cache_dir.join(format!("crossmap_hoyo_pts_map{map_id}_v1.json"));
    if !force_refresh && file_is_fresh(&pt_cache, HOYOLAB_CACHE_TTL_SECS) {
        return Ok(());
    }
    let client = build_http_client()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CoreError::Sync(format!("local catalog runtime init failed: {e}")))?;
    rt.block_on(async {
        let url = format!(
            "{HOYOLAB_STATIC_BASE}/v2/map/point/list?map_id={map_id}&app_sn=ys_obc&lang=en-us"
        );
        let label = format!("HoYoLAB point/list map={map_id}");
        let started = Instant::now();
        let mut last_err: Option<CoreError> = None;

        for attempt in 0..HOYOLAB_POINT_LIST_MAX_ATTEMPTS {
            let mut req = client
                .get(&url)
                .header(HEADER_RPC_MAP_VERSION, HeaderValue::from_static("4.5"))
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .header(ACCEPT_ENCODING, HeaderValue::from_static("gzip"))
                .timeout(HOYOLAB_POINT_LIST_TIMEOUT);
            if attempt > 0 {
                req = req.header(CONNECTION, HeaderValue::from_static("close"));
            }

            let mut should_retry = true;
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if !status.is_success() {
                        should_retry = is_retryable_hoyolab_status(status);
                        last_err = Some(CoreError::Sync(format!(
                            "{label}: HTTP {}",
                            status.as_u16()
                        )));
                    } else {
                        match read_limited_response_bytes(resp, MAX_HOYOLAB_POINTS_BYTES, &label)
                            .await
                        {
                            Ok(bytes) => {
                                let valid = serde_json::from_slice::<RawHoyoPointListCheck>(&bytes);
                                match valid {
                                    Ok(check)
                                        if check.retcode.unwrap_or(0) == 0
                                            && check
                                                .data
                                                .as_ref()
                                                .and_then(|d| d.point_list.as_ref())
                                                .is_some() =>
                                    {
                                        create_dir_all_no_reparse(cache_dir)?;
                                        write_bytes_atomic(&pt_cache, &bytes)?;
                                        return Ok(());
                                    }
                                    Ok(check) => {
                                        let detail = match check.retcode {
                                            Some(rc) if rc != 0 => format!("retcode={rc}"),
                                            _ => "missing point_list array".to_owned(),
                                        };
                                        last_err = Some(CoreError::Sync(format!(
                                            "{label}: invalid payload ({detail})"
                                        )));
                                    }
                                    Err(e) => {
                                        last_err = Some(CoreError::Sync(format!(
                                            "{label}: JSON parse failed: {e}"
                                        )));
                                    }
                                }
                            }
                            Err(e) => {
                                last_err = Some(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = Some(CoreError::Sync(format!(
                        "{label}: {}",
                        crate::http_encoding::format_reqwest_error_chain(&e)
                    )));
                }
            }

            if !should_retry
                || attempt + 1 >= HOYOLAB_POINT_LIST_MAX_ATTEMPTS
                || started.elapsed() >= HOYOLAB_POINT_LIST_RETRY_BUDGET
            {
                break;
            }
            let delay = HOYOLAB_POINT_LIST_RETRY_BASE_DELAY.saturating_mul(1u32 << attempt);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }

        Err(last_err.unwrap_or_else(|| CoreError::Sync(format!("{label}: fetch failed"))))
    })
}

/// Fetches only the lightweight HoYoLAB `label/tree` cache first so sidebar categories appear
/// immediately while `point/list` downloads separately.
pub(crate) fn ensure_hoyolab_tree_cache_blocking(
    cache_dir: &Path,
    map_id: i64,
    force_refresh: bool,
) -> CoreResult<()> {
    let client = build_http_client()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CoreError::Sync(format!("local tree runtime init failed: {e}")))?;
    rt.block_on(async {
        let tree_cache = cache_dir.join(format!("crossmap_hoyo_tree_map{map_id}_v1.json"));
        if !force_refresh && file_is_fresh(&tree_cache, HOYOLAB_CACHE_TTL_SECS) {
            return Ok(());
        }
        let url = format!(
            "{HOYOLAB_STATIC_BASE}/v1/map/label/tree?map_id={map_id}&app_sn=ys_obc&lang=en-us"
        );
        let resp = client
            .get(&url)
            .header(HEADER_RPC_MAP_VERSION, HeaderValue::from_static("4.5"))
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(ACCEPT_ENCODING, HeaderValue::from_static("gzip"))
            .send()
            .await
            .map_err(|e| {
                CoreError::Sync(format!(
                    "HoYoLAB label/tree map={map_id}: {}",
                    crate::http_encoding::format_reqwest_error_chain(&e)
                ))
            })?;
        let bytes = read_limited_response_bytes(
            resp,
            MAX_KONGYING_API_BYTES,
            &format!("HoYoLAB label/tree map={map_id}"),
        )
        .await?;
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::Sync(format!("HoYoLAB label/tree map={map_id}: {e}")))?;
        if parsed.get("retcode").and_then(Value::as_i64).unwrap_or(0) != 0 {
            return Err(CoreError::Sync(format!(
                "HoYoLAB label/tree map={map_id}: non-zero retcode"
            )));
        }
        let _ = create_dir_all_no_reparse(cache_dir);
        let _ = write_bytes_atomic(&tree_cache, &bytes);
        Ok(())
    })
}

async fn fetch_hoyolab_map_points_from_base(
    client: &Client,
    cache_dir: &Path,
    map_id: i64,
    static_base: &str,
    retry_base_delay: Duration,
) -> CoreResult<Vec<HoyolabPointLite>> {
    let static_base = static_base.trim_end_matches('/');
    let api_lang = if static_base == MIYOUSHE_STATIC_BASE {
        "zh-cn"
    } else {
        "en-us"
    };
    let pt_cache = cache_dir.join(format!("crossmap_hoyo_pts_map{map_id}_v1.json"));
    let tree_cache = cache_dir.join(format!("crossmap_hoyo_tree_map{map_id}_v1.json"));

    let cached_pt: Option<StreamedHoyoPoints> = if file_is_fresh(&pt_cache, HOYOLAB_CACHE_TTL_SECS) {
        let p = pt_cache.clone();
        tokio::task::spawn_blocking(move || read_cached_hoyo_points_stream(&p))
            .await
            .ok()
            .flatten()
            .filter(is_valid_hoyo_points)
    } else {
        None
    };

    let streamed_pts: StreamedHoyoPoints = if let Some(parsed) = cached_pt {
        parsed
    } else {
        let url = format!(
            "{static_base}/v2/map/point/list?map_id={map_id}&app_sn=ys_obc&lang={api_lang}"
        );
        let label = format!("HoYoLAB point/list map={map_id}");
        let started = Instant::now();
        let mut live_pts: Option<StreamedHoyoPoints> = None;
        let mut last_err: Option<CoreError> = None;

        for attempt in 0..HOYOLAB_POINT_LIST_MAX_ATTEMPTS {
            let mut req = client
                .get(&url)
                .header(HEADER_RPC_MAP_VERSION, HeaderValue::from_static("4.5"))
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .header(ACCEPT_ENCODING, HeaderValue::from_static("gzip"))
                .timeout(HOYOLAB_POINT_LIST_TIMEOUT);
            if attempt > 0 {
                req = req.header(CONNECTION, HeaderValue::from_static("close"));
            }

            let mut should_retry = true;
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if !status.is_success() {
                        should_retry = is_retryable_hoyolab_status(status);
                        last_err = Some(CoreError::Sync(format!(
                            "{label}: HTTP {}",
                            status.as_u16()
                        )));
                    } else {
                        match read_limited_response_bytes(resp, MAX_HOYOLAB_POINTS_BYTES, &label)
                            .await
                        {
                            Ok(bytes) => {
                                let cache_dir_owned = cache_dir.to_path_buf();
                                let pt_cache_owned = pt_cache.clone();
                                let parsed_res = tokio::task::spawn_blocking(move || {
                                    let parsed =
                                        serde_json::from_slice::<StreamedHoyoPoints>(&bytes)?;
                                    if is_valid_hoyo_points(&parsed) {
                                        let _ = create_dir_all_no_reparse(&cache_dir_owned);
                                        let _ = write_bytes_atomic(&pt_cache_owned, &bytes);
                                    }
                                    Ok::<StreamedHoyoPoints, serde_json::Error>(parsed)
                                })
                                .await
                                .map_err(|e| {
                                    CoreError::Sync(format!(
                                        "{label}: blocking parse task aborted: {e}"
                                    ))
                                });
                                match parsed_res {
                                    Ok(Ok(parsed)) if is_valid_hoyo_points(&parsed) => {
                                        live_pts = Some(parsed);
                                        break;
                                    }
                                    Ok(Ok(parsed)) => {
                                        let detail = match parsed.retcode {
                                            Some(rc) if rc != 0 => format!("retcode={rc}"),
                                            _ => "missing point_list array".to_owned(),
                                        };
                                        last_err = Some(CoreError::Sync(format!(
                                            "{label}: invalid payload ({detail})"
                                        )));
                                    }
                                    Ok(Err(e)) => {
                                        last_err = Some(CoreError::Sync(format!(
                                            "{label}: JSON parse failed: {e}"
                                        )));
                                    }
                                    Err(e) => {
                                        last_err = Some(e);
                                    }
                                }
                            }
                            Err(e) => {
                                last_err = Some(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = Some(CoreError::Sync(format!(
                        "{label}: {}",
                        crate::http_encoding::format_reqwest_error_chain(&e)
                    )));
                }
            }

            if !should_retry
                || attempt + 1 >= HOYOLAB_POINT_LIST_MAX_ATTEMPTS
                || started.elapsed() >= HOYOLAB_POINT_LIST_RETRY_BUDGET
            {
                break;
            }
            let delay = retry_base_delay.saturating_mul(1u32 << attempt);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }

        match live_pts {
            Some(parsed) => parsed,
            None => {
                let p = pt_cache.clone();
                let stale = tokio::task::spawn_blocking(move || read_cached_hoyo_points_stream(&p))
                    .await
                    .ok()
                    .flatten()
                    .filter(is_valid_hoyo_points);
                if let Some(parsed) = stale {
                    eprintln!(
                        "[gh-net::cross_map_service] using stale HoYoLAB point/list cache for map={map_id} after live fetch failed: {}",
                        last_err
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| "unknown error".to_owned())
                    );
                    parsed
                } else {
                    return Err(last_err.unwrap_or_else(|| {
                        CoreError::Sync(format!("{label}: fetch failed"))
                    }));
                }
            }
        }
    };

    let cached_tree: Option<Value> = if file_is_fresh(&tree_cache, HOYOLAB_CACHE_TTL_SECS) {
        let p = tree_cache.clone();
        tokio::task::spawn_blocking(move || read_cached_json_bounded(&p))
            .await
            .ok()
            .flatten()
            .filter(|v| v.get("retcode").and_then(Value::as_i64).unwrap_or(0) == 0)
    } else {
        None
    };

    let tree_val: Option<Value> = if let Some(v) = cached_tree {
        Some(v)
    } else {
        let url = format!(
            "{static_base}/v1/map/label/tree?map_id={map_id}&app_sn=ys_obc&lang={api_lang}"
        );
        let fetched = match client
            .get(&url)
            .header(HEADER_RPC_MAP_VERSION, HeaderValue::from_static("4.5"))
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(ACCEPT_ENCODING, HeaderValue::from_static("gzip"))
            .send()
            .await
        {
            Ok(resp) => match read_limited_response_bytes(
                resp,
                MAX_KONGYING_API_BYTES,
                &format!("HoYoLAB label/tree map={map_id}"),
            )
            .await
            {
                Ok(bytes) => {
                    let cache_dir_owned = cache_dir.to_path_buf();
                    let tree_cache_owned = tree_cache.clone();
                    tokio::task::spawn_blocking(move || {
                        match serde_json::from_slice::<Value>(&bytes) {
                            Ok(v) if v.get("retcode").and_then(Value::as_i64).unwrap_or(0) == 0 => {
                                let _ = create_dir_all_no_reparse(&cache_dir_owned);
                                let _ = write_bytes_atomic(&tree_cache_owned, &bytes);
                                Some(v)
                            }
                            _ => None,
                        }
                    })
                    .await
                    .ok()
                    .flatten()
                }
                Err(_) => None,
            },
            Err(_) => None,
        };
        if fetched.is_some() {
            fetched
        } else {
            let p = tree_cache.clone();
            tokio::task::spawn_blocking(move || read_cached_json_bounded(&p))
                .await
                .ok()
                .flatten()
                .filter(|v| v.get("retcode").and_then(Value::as_i64).unwrap_or(0) == 0)
        }
    };

    tokio::task::spawn_blocking(move || {
        streamed_to_hoyolab_points_lite(streamed_pts, tree_val.as_ref())
    })
    .await
    .map_err(|e| CoreError::Sync(format!("HoYoLAB point/list transform aborted: {e}")))?
}

// ---------------------------------------------------------------------------
// Kongying Tavern Dynamic Guest Bootstrap & Cached Reference Catalog
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KongyingItemMeta {
    area_code: String,
    map_id: i64,
    item_name: String,
    group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KongyingRefCache {
    fetched_at: u64,
    item_meta: HashMap<i64, KongyingItemMeta>,
    anchor_markers: Vec<KongyingMarkerLite>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KongyingMapCatalogCache {
    fetched_at: u64,
    map_id: i64,
    markers: Vec<KongyingMarkerLite>,
}

fn extract_script_srcs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find("<script") {
        let start = pos + idx;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        let tag_lower = &lower[start..start + end_rel + 1];
        let mut attr_pos = 0;
        while let Some(rel) = tag_lower[attr_pos..].find("src=") {
            let src_idx = attr_pos + rel;
            attr_pos = src_idx + 4;
            if src_idx == 0 || !tag_lower.as_bytes()[src_idx - 1].is_ascii_whitespace() {
                continue;
            }
            let after = &tag[src_idx + 4..];
            let trimmed = after.trim_start();
            if let Some(q) = trimmed.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
                let rest = &trimmed[1..];
                if let Some(close) = rest.find(q as char) {
                    out.push(rest[..close].to_owned());
                    if out.len() >= 256 {
                        return out;
                    }
                    break;
                }
            }
        }
        pos = start + end_rel + 1;
    }
    out
}

fn validate_kongying_script_url(web_root_url: &Url, raw_src: &str) -> Option<Url> {
    let trimmed = raw_src.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = web_root_url.join(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.scheme() != web_root_url.scheme()
        || parsed.host_str() != web_root_url.host_str()
        || parsed.port_or_known_default() != web_root_url.port_or_known_default()
    {
        return None;
    }
    #[cfg(not(test))]
    if parsed.scheme() != "https"
        || !parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("v3.yuanshen.site"))
        || parsed.port().is_some()
    {
        return None;
    }
    if !parsed.path().to_ascii_lowercase().ends_with(".js") {
        return None;
    }
    Some(parsed)
}

fn extract_guest_basic_token(js: &str) -> Option<String> {
    let bytes = js.as_bytes();
    let needle = b"Basic ";
    let mut pos = 0;
    while pos + needle.len() < bytes.len() {
        let Some(rel) = js[pos..].find("Basic ") else {
            break;
        };
        let start = pos + rel;
        let mut end = start + needle.len();
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=' {
                end += 1;
            } else {
                break;
            }
        }
        let b64_len = end - (start + needle.len());
        if (8..=80).contains(&b64_len) {
            return Some(js[start..end].to_owned());
        }
        pos = end;
    }
    None
}

async fn post_kongying_json_retry(
    client: &Client,
    url: &str,
    auth_header: &str,
    body: Option<&Value>,
) -> CoreResult<Value> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        let mut req = client.post(url).header(AUTHORIZATION, auth_header);
        if let Some(b) = body {
            req = req.json(b);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                match read_limited_response_bytes(resp, MAX_KONGYING_API_BYTES, "Kongying API")
                    .await
                {
                    Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                        Ok(v) => return Ok(v),
                        Err(e) => last_err = format!("JSON decode failed: {e}"),
                    },
                    Err(e) => last_err = e.to_string(),
                }
            }
            Ok(resp) => {
                let st = resp.status();
                last_err = format!("HTTP {}", st.as_u16());
                if st.is_redirection()
                    || (st.is_client_error() && st != reqwest::StatusCode::TOO_MANY_REQUESTS)
                {
                    break;
                }
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
        tokio::time::sleep(Duration::from_millis(600 * (attempt + 1) as u64)).await;
    }
    Err(CoreError::Sync(format!(
        "Kongying API request failed ({url}): {last_err}"
    )))
}

async fn obtain_kongying_guest_bearer(
    client: &Client,
    auth_client: &Client,
) -> CoreResult<String> {
    let token_url = format!("{KONGYING_API_BASE}/oauth/token?scope=all&grant_type=client_credentials");
    obtain_kongying_guest_bearer_from(client, auth_client, KONGYING_WEB_ROOT, &token_url).await
}

async fn obtain_kongying_guest_bearer_from(
    client: &Client,
    auth_client: &Client,
    web_root: &str,
    token_url: &str,
) -> CoreResult<String> {
    let root_url = Url::parse(web_root)
        .map_err(|e| CoreError::Sync(format!("Invalid Kongying web root URL: {e}")))?;
    let resp = client
        .get(root_url.as_str())
        .send()
        .await
        .map_err(|e| CoreError::Sync(format!("Kongying web root fetch failed: {e}")))?;
    let html_bytes =
        read_limited_response_bytes(resp, MAX_KONGYING_HTML_BYTES, "Kongying HTML").await?;
    let html = String::from_utf8(html_bytes)
        .map_err(|e| CoreError::Sync(format!("Kongying web root UTF-8 decode failed: {e}")))?;

    let mut guest_basic: Option<String> = None;
    let mut fetched_scripts = 0usize;
    for src in extract_script_srcs(&html) {
        let Some(script_url) = validate_kongying_script_url(&root_url, &src) else {
            continue;
        };
        if fetched_scripts >= MAX_KONGYING_SCRIPTS {
            break;
        }
        fetched_scripts += 1;
        if let Ok(resp) = client.get(script_url.as_str()).send().await
            && let Ok(js_bytes) =
                read_limited_response_bytes(resp, MAX_KONGYING_JS_BYTES, "Kongying JS bundle").await
        {
            let js = String::from_utf8_lossy(&js_bytes);
            if let Some(tok) = extract_guest_basic_token(&js) {
                guest_basic = Some(tok);
                break;
            }
        }
    }

    let basic = guest_basic.ok_or_else(|| {
        CoreError::Sync("Could not discover Kongying public guest OAuth bootstrap".into())
    })?;
    let tok_json = post_kongying_json_retry(auth_client, token_url, &basic, None).await?;
    let access = tok_json
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Sync("Kongying OAuth response missing access_token".into()))?;
    Ok(format!("Bearer {access}"))
}

fn raw_kongying_marker_to_lite(
    m: &Value,
    item_meta: &HashMap<i64, KongyingItemMeta>,
) -> Option<KongyingMarkerLite> {
    const PRIORITY: &[&str] = &[
        "Statue",
        "Teleport",
        "Domain",
        "Anemoculus",
        "Geoculus",
        "CrimsonAgate",
        "Electroculus",
        "Lumenspar",
        "Dendroculus",
        "Hydroculus",
        "SpiritCarp",
        "Pyroculus",
        "Lunoculus",
        "Cryoculus",
        "Shrine",
        "Viewpoint",
        "RadiantSpincrystal",
        "RemarkableChest",
        "LuxuriousChest",
        "PreciousChest",
        "ExquisiteChest",
        "CommonChest",
        "Seelie",
        "Monetoo",
        "TimeTrial",
        "MoraChest",
    ];

    let obj = m.as_object()?;
    let id = obj.get("id")?.as_i64()?;
    let pos_str = obj.get("position")?.as_str()?;
    let mut coords = pos_str.split(',');
    let x = coords.next()?.trim().parse::<f64>().ok()?;
    let y = coords.next()?.trim().parse::<f64>().ok()?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }

    let item_list = obj.get("itemList").and_then(Value::as_array)?;
    let mut metas: Vec<&KongyingItemMeta> = Vec::new();
    for entry in item_list {
        if let Some(iid) = entry.get("itemId").and_then(Value::as_i64)
            && let Some(meta) = item_meta.get(&iid)
        {
            metas.push(meta);
        }
    }
    let first = *metas.first()?;

    let mut group_set: BTreeSet<&str> = BTreeSet::new();
    let mut names = Vec::new();
    for meta in &metas {
        if !meta.item_name.is_empty() {
            names.push(meta.item_name.as_str());
        }
        if let Some(g) = meta.group.as_deref() {
            group_set.insert(g);
        }
    }
    let primary_group = PRIORITY
        .iter()
        .copied()
        .find(|g| group_set.contains(g))
        .or_else(|| group_set.iter().next().copied())
        .unwrap_or("Other")
        .to_owned();

    let is_underground = obj
        .get("extra")
        .and_then(|e| e.get("underground"))
        .and_then(|u| u.get("is_underground"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let video_path = obj
        .get("videoPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(512).collect())
        .unwrap_or_default();

    Some(KongyingMarkerLite {
        id,
        title: obj
            .get("markerTitle")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        x,
        y,
        map_id: first.map_id,
        area_code: first.area_code.clone(),
        primary_group,
        all_groups: group_set.into_iter().map(str::to_owned).collect(),
        item_names: names.join(" "),
        is_underground,
        video_path,
    })
}

async fn load_or_fetch_kongying_ref(
    client: &Client,
    cache_dir: &Path,
    bearer: &str,
) -> CoreResult<KongyingRefCache> {
    let ref_path = cache_dir.join("crossmap_kongying_ref_v1.json");
    let ref_path_read = ref_path.clone();
    let cached_opt = tokio::task::spawn_blocking(move || {
        if file_is_fresh(&ref_path_read, KONGYING_REF_CACHE_TTL_SECS)
            && let Ok(raw) =
                read_to_string_no_follow_bounded(&ref_path_read, MAX_CROSSMAP_CACHE_JSON_BYTES)
            && let Ok(cached) = serde_json::from_str::<KongyingRefCache>(&raw)
            && !cached.anchor_markers.is_empty()
        {
            Some(cached)
        } else {
            None
        }
    })
    .await
    .ok()
    .flatten();
    if let Some(cached) = cached_opt {
        return Ok(cached);
    }

    // 1. Areas
    let areas_url = format!("{KONGYING_API_BASE}/api/area/get/list");
    let areas_val = post_kongying_json_retry(
        client,
        &areas_url,
        bearer,
        Some(&json!({"parentId": -1, "isTraverse": true})),
    )
    .await?;
    let mut area_map: HashMap<i64, (String, i64)> = HashMap::new();
    if let Some(arr) = areas_val.get("data").and_then(Value::as_array) {
        for a in arr {
            if let (Some(id), Some(code)) = (
                a.get("id").and_then(Value::as_i64),
                a.get("code").and_then(Value::as_str),
            ) && let Some(mid) = kongying_area_code_to_hoyolab_map_id(code)
            {
                area_map.insert(id, (code.to_owned(), mid));
            }
        }
    }

    // 2. Items (paginated, size 500)
    let items_url = format!("{KONGYING_API_BASE}/api/item/get/list");
    let items_page = |page: usize| json!({"current": page, "size": 500});
    let mut item_meta: HashMap<i64, KongyingItemMeta> = HashMap::new();
    let mut anchor_item_ids: Vec<i64> = Vec::new();
    let mut add_items = |r: &Value| {
        let rec = r.get("data").and_then(|d| d.get("record")).and_then(Value::as_array);
        for it in rec.into_iter().flatten() {
            let Some(iid) = it.get("id").and_then(Value::as_i64) else {
                continue;
            };
            let Some(aid) = it.get("areaId").and_then(Value::as_i64) else {
                continue;
            };
            let Some((code, mid)) = area_map.get(&aid) else {
                continue;
            };
            let name = it
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let grp = classify_kongying_item_name(&name).map(str::to_owned);
            if let Some(g) = grp.as_deref()
                && matches!(
                    g,
                    "Statue"
                        | "Teleport"
                        | "Domain"
                        | "Anemoculus"
                        | "Geoculus"
                        | "Electroculus"
                        | "Dendroculus"
                        | "Hydroculus"
                        | "Pyroculus"
                        | "Lunoculus"
                        | "Cryoculus"
                )
            {
                anchor_item_ids.push(iid);
            }
            item_meta.insert(
                iid,
                KongyingItemMeta {
                    area_code: code.clone(),
                    map_id: *mid,
                    item_name: name,
                    group: grp,
                },
            );
        }
    };
    let first = post_kongying_json_retry(client, &items_url, bearer, Some(&items_page(1))).await?;
    let total = first
        .get("data")
        .and_then(|d| d.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    add_items(&first);
    let more_pages = (2..=total.div_ceil(500).min(15)).map(items_page).collect();
    post_kongying_each(client, bearer, &items_url, more_pages, add_items).await?;

    // 3. Calibration anchors (Statues + Teleports + Domains + Oculi across all 7 permanent maps)
    let anchor_markers = fetch_kongying_markers(client, bearer, &item_meta, &anchor_item_ids).await?;

    let cache = KongyingRefCache {
        fetched_at: now_unix_secs(),
        item_meta,
        anchor_markers,
    };
    let cache_dir_owned = cache_dir.to_path_buf();
    let cache = tokio::task::spawn_blocking(move || {
        let _ = create_dir_all_no_reparse(&cache_dir_owned);
        if let Ok(bytes) = serde_json::to_vec(&cache) {
            let _ = write_bytes_atomic(&ref_path, &bytes);
        }
        cache
    })
    .await
    .map_err(|e| CoreError::Sync(format!("Kongying ref cache write aborted: {e}")))?;
    Ok(cache)
}

async fn resolve_kongying_user_markers(
    client: &Client,
    auth_client: &Client,
    cache_dir: &Path,
    user_ids: &[i64],
) -> CoreResult<(Vec<KongyingMarkerLite>, Vec<KongyingMarkerLite>)> {
    let bearer = obtain_kongying_guest_bearer(client, auth_client).await?;
    let ref_cache = load_or_fetch_kongying_ref(auth_client, cache_dir, &bearer).await?;

    let byid_url = format!("{KONGYING_API_BASE}/api/marker/get/list_byid");
    let mut resolved: HashMap<i64, KongyingMarkerLite> = HashMap::with_capacity(user_ids.len());
    for chunk in user_ids.chunks(400) {
        let r = post_kongying_json_retry(
            auth_client,
            &byid_url,
            &bearer,
            Some(&json!({"markerIdList": chunk})),
        )
        .await?;
        if let Some(list) = r.get("data").and_then(Value::as_array) {
            for m in list {
                if let Some(lite) = raw_kongying_marker_to_lite(m, &ref_cache.item_meta) {
                    resolved.insert(lite.id, lite);
                }
            }
        }
    }
    Ok((ref_cache.anchor_markers, resolved.into_values().collect()))
}

/// Posts every body to `url`, up to eight requests at a time, and hands over each answer as it arrives.
async fn post_kongying_each(
    client: &Client,
    bearer: &str,
    url: &str,
    bodies: Vec<Value>,
    mut on_answer: impl FnMut(&Value),
) -> CoreResult<()> {
    let mut bodies = bodies.into_iter();
    let mut requests = tokio::task::JoinSet::new();
    loop {
        while requests.len() < 8
            && let Some(body) = bodies.next()
        {
            let (client, bearer, url) = (client.clone(), bearer.to_owned(), url.to_owned());
            requests.spawn(async move {
                post_kongying_json_retry(&client, &url, &bearer, Some(&body)).await
            });
        }
        let Some(done) = requests.join_next().await else {
            return Ok(());
        };
        on_answer(&done.map_err(|e| CoreError::Sync(format!("Kongying API request aborted: {e}")))??);
    }
}

async fn fetch_kongying_markers(
    client: &Client,
    bearer: &str,
    item_meta: &HashMap<i64, KongyingItemMeta>,
    item_ids: &[i64],
) -> CoreResult<Vec<KongyingMarkerLite>> {
    if item_ids.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("{KONGYING_API_BASE}/api/marker/get/list_byinfo");
    let chunk_size = if item_ids.len() <= 50 { 13 } else { 25 };
    let bodies = item_ids
        .chunks(chunk_size)
        .map(|chunk| json!({"itemIdList": chunk}))
        .collect();
    let mut markers_by_id: HashMap<i64, KongyingMarkerLite> = HashMap::new();
    post_kongying_each(client, bearer, &url, bodies, |r| {
        for m in r.get("data").and_then(Value::as_array).into_iter().flatten() {
            if let Some(lite) = raw_kongying_marker_to_lite(m, item_meta) {
                markers_by_id.insert(lite.id, lite);
            }
        }
    })
    .await?;
    Ok(markers_by_id.into_values().collect())
}

fn write_kongying_map_catalog(path: &Path, map_id: i64, markers: &[KongyingMarkerLite]) {
    #[derive(Serialize)]
    struct KongyingMapCatalogCacheRef<'a> {
        fetched_at: u64,
        map_id: i64,
        markers: &'a [KongyingMarkerLite],
    }

    let cache = KongyingMapCatalogCacheRef {
        fetched_at: now_unix_secs(),
        map_id,
        markers,
    };
    if let Some(dir) = path.parent() {
        let _ = create_dir_all_no_reparse(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = write_bytes_atomic(path, &bytes);
    }
}

async fn load_or_fetch_kongying_map_catalog(
    client: &Client,
    cache_dir: &Path,
    bearer: &str,
    ref_cache: &KongyingRefCache,
    map_id: i64,
) -> CoreResult<Vec<KongyingMarkerLite>> {
    let cat_path = cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json"));
    let cat_path_read = cat_path.clone();
    let cached_opt = tokio::task::spawn_blocking(move || {
        if file_is_fresh(&cat_path_read, KONGYING_REF_CACHE_TTL_SECS)
            && let Ok(raw) =
                read_to_string_no_follow_bounded(&cat_path_read, MAX_CROSSMAP_CACHE_JSON_BYTES)
            && let Ok(cached) = serde_json::from_str::<KongyingMapCatalogCache>(&raw)
            && !cached.markers.is_empty()
        {
            Some(cached.markers)
        } else {
            None
        }
    })
    .await
    .ok()
    .flatten();
    if let Some(markers) = cached_opt {
        return Ok(markers);
    }

    let mut item_ids: Vec<i64> = ref_cache
        .item_meta
        .iter()
        .filter(|(_, meta)| meta.map_id == map_id && meta.group.is_some())
        .map(|(&iid, _)| iid)
        .collect();
    item_ids.sort_unstable();

    let mut markers = fetch_kongying_markers(client, bearer, &ref_cache.item_meta, &item_ids).await?;
    markers.retain(|m| m.map_id == map_id);
    let markers = tokio::task::spawn_blocking(move || {
        write_kongying_map_catalog(&cat_path, map_id, &markers);
        markers
    })
    .await
    .map_err(|e| CoreError::Sync(format!("Kongying catalog write aborted: {e}")))?;
    Ok(markers)
}

/// Ensures `crossmap_kongying_ref_v1.json` and `crossmap_kongying_catalog_map{map_id}_v1.json`
/// are hydrated locally with `video_path` metadata for opt-in cross-map Pin Video Guide lookup,
/// plus the item types only the videos need (`crossmap_kongying_video_extra_map{map_id}_v1.json`).
/// Refreshes an older v1 cache file once when every cached marker lacks `video_path`.
pub async fn ensure_kongying_video_catalog_cached(
    cache_dir: &Path,
    map_id: i64,
) -> CoreResult<usize> {
    let ref_path = cache_dir.join("crossmap_kongying_ref_v1.json");
    let cat_path = cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json"));
    let extra_path = cache_dir.join(kongying_video_extra_file_name(map_id));
    let ref_path_chk = ref_path.clone();
    let cat_path_chk = cat_path.clone();
    let extra_path_chk = extra_path.clone();
    let cached_video_count = tokio::task::spawn_blocking(move || {
        if file_is_fresh(&ref_path_chk, KONGYING_REF_CACHE_TTL_SECS)
            && file_is_fresh(&cat_path_chk, KONGYING_REF_CACHE_TTL_SECS)
            && file_is_fresh(&extra_path_chk, KONGYING_REF_CACHE_TTL_SECS)
            && let Ok(raw) =
                read_to_string_no_follow_bounded(&cat_path_chk, MAX_CROSSMAP_CACHE_JSON_BYTES)
            && let Ok(cached) = serde_json::from_str::<KongyingMapCatalogCache>(&raw)
            && cached.markers.iter().any(|m| !m.video_path.is_empty())
        {
            return Some(cached.markers.iter().filter(|m| !m.video_path.is_empty()).count());
        }
        // Remove legacy pre-video catalog so `load_or_fetch_kongying_map_catalog` hydrates `video_path`.
        if cat_path_chk.is_file()
            && let Ok(raw) =
                read_to_string_no_follow_bounded(&cat_path_chk, MAX_CROSSMAP_CACHE_JSON_BYTES)
            && let Ok(cached) = serde_json::from_str::<KongyingMapCatalogCache>(&raw)
            && cached.markers.iter().all(|m| m.video_path.is_empty())
        {
            let _ = gh_core::atomic_io::remove_file_no_follow(&cat_path_chk);
        }
        None
    })
    .await
    .ok()
    .flatten();
    if let Some(count) = cached_video_count {
        return Ok(count);
    }

    let client = build_http_client()?;
    let auth_client = build_no_redirect_http_client()?;
    let bearer = obtain_kongying_guest_bearer(&client, &auth_client).await?;
    let ref_cache = load_or_fetch_kongying_ref(&auth_client, cache_dir, &bearer).await?;
    let markers =
        load_or_fetch_kongying_map_catalog(&auth_client, cache_dir, &bearer, &ref_cache, map_id)
            .await?;
    let mut extra_ids: Vec<i64> = ref_cache
        .item_meta
        .iter()
        .filter(|(_, meta)| meta.map_id == map_id && is_kongying_video_extra_item(&meta.item_name))
        .map(|(&iid, _)| iid)
        .collect();
    extra_ids.sort_unstable();
    let mut extra =
        fetch_kongying_markers(&auth_client, &bearer, &ref_cache.item_meta, &extra_ids).await?;
    extra.retain(|m| m.map_id == map_id);
    let extra = tokio::task::spawn_blocking(move || {
        write_kongying_map_catalog(&extra_path, map_id, &extra);
        extra
    })
    .await
    .map_err(|e| CoreError::Sync(format!("Kongying extra video catalog write aborted: {e}")))?;
    Ok(markers.iter().chain(&extra).filter(|m| !m.video_path.is_empty()).count())
}

fn read_cached_kongying_ref(path: &Path, require_fresh: bool) -> Option<KongyingRefCache> {
    if require_fresh && !file_is_fresh(path, KONGYING_REF_CACHE_TTL_SECS) {
        return None;
    }
    let raw = read_to_string_no_follow_bounded(path, MAX_CROSSMAP_CACHE_JSON_BYTES).ok()?;
    let cached: KongyingRefCache = serde_json::from_str(&raw).ok()?;
    if cached.anchor_markers.is_empty() {
        return None;
    }
    Some(cached)
}

fn read_cached_kongying_map_catalog(
    path: &Path,
    map_id: i64,
    require_fresh: bool,
) -> Option<Vec<KongyingMarkerLite>> {
    if require_fresh && !file_is_fresh(path, KONGYING_REF_CACHE_TTL_SECS) {
        return None;
    }
    let raw = read_to_string_no_follow_bounded(path, MAX_CROSSMAP_CACHE_JSON_BYTES).ok()?;
    let cached: KongyingMapCatalogCache = serde_json::from_str(&raw).ok()?;
    if cached.map_id != map_id || cached.markers.is_empty() {
        return None;
    }
    Some(cached.markers)
}

const KONGYING_ALL_GROUPS: &[&str] = &[
    "Statue",
    "Teleport",
    "Domain",
    "Anemoculus",
    "Geoculus",
    "CrimsonAgate",
    "Electroculus",
    "Lumenspar",
    "Dendroculus",
    "Hydroculus",
    "SpiritCarp",
    "Pyroculus",
    "Lunoculus",
    "Cryoculus",
    "Shrine",
    "Viewpoint",
    "RadiantSpincrystal",
    "RemarkableChest",
    "LuxuriousChest",
    "PreciousChest",
    "ExquisiteChest",
    "CommonChest",
    "Seelie",
    "Monetoo",
    "TimeTrial",
    "MoraChest",
];

fn kongying_primary_groups_for_labels(label_ids: &HashSet<i64>) -> Option<HashSet<&'static str>> {
    if label_ids.is_empty() {
        return None;
    }
    let mut groups = HashSet::new();
    for &lid in label_ids {
        let mut matched_any = false;
        for &g in KONGYING_ALL_GROUPS {
            if hoyolab_labels_for_kongying_group(g).contains(&lid) {
                groups.insert(g);
                matched_any = true;
            }
        }
        if !matched_any {
            return None;
        }
    }
    Some(groups)
}

enum ExportCatalogHandle {
    Full {
        anchors: Vec<KongyingMarkerLite>,
        targets: Vec<KongyingMarkerLite>,
    },
    ColdScoped {
        client: Client,
        bearer: String,
        cache_dir: PathBuf,
        ref_cache: KongyingRefCache,
        map_id: i64,
        fetched_item_ids: HashSet<i64>,
        initial_targets: Vec<KongyingMarkerLite>,
    },
}

impl ExportCatalogHandle {
    fn anchors(&self) -> &[KongyingMarkerLite] {
        match self {
            Self::Full { anchors, .. } => anchors,
            Self::ColdScoped { ref_cache, .. } => &ref_cache.anchor_markers,
        }
    }

    fn initial_targets(&self) -> &[KongyingMarkerLite] {
        match self {
            Self::Full { targets, .. } => targets,
            Self::ColdScoped {
                initial_targets, ..
            } => initial_targets,
        }
    }

    async fn expand_remaining_if_scoped(self) -> CoreResult<Option<(Vec<KongyingMarkerLite>, Vec<KongyingMarkerLite>)>> {
        let Self::ColdScoped {
            client,
            bearer,
            cache_dir,
            ref_cache,
            map_id,
            fetched_item_ids,
            initial_targets,
        } = self
        else {
            return Ok(None);
        };
        let mut remaining_ids: Vec<i64> = ref_cache
            .item_meta
            .iter()
            .filter(|(iid, meta)| {
                meta.map_id == map_id && meta.group.is_some() && !fetched_item_ids.contains(*iid)
            })
            .map(|(&iid, _)| iid)
            .collect();
        remaining_ids.sort_unstable();
        if remaining_ids.is_empty() {
            return Ok(None);
        }
        let mut rest =
            fetch_kongying_markers(&client, &bearer, &ref_cache.item_meta, &remaining_ids).await?;
        rest.retain(|m| m.map_id == map_id);
        let mut by_id: HashMap<i64, KongyingMarkerLite> =
            HashMap::with_capacity(initial_targets.len() + rest.len());
        for m in initial_targets.into_iter().chain(rest) {
            by_id.insert(m.id, m);
        }
        let full: Vec<KongyingMarkerLite> = by_id.into_values().collect();
        let cat_path = cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json"));
        let full = tokio::task::spawn_blocking(move || {
            write_kongying_map_catalog(&cat_path, map_id, &full);
            full
        })
        .await
        .map_err(|e| CoreError::Sync(format!("Kongying catalog write aborted: {e}")))?;
        Ok(Some((ref_cache.anchor_markers, full)))
    }
}

async fn resolve_kongying_catalog_for_export(
    cache_dir: &Path,
    map_id: i64,
    needed_labels: &HashSet<i64>,
) -> CoreResult<ExportCatalogHandle> {
    let ref_path = cache_dir.join("crossmap_kongying_ref_v1.json");
    let cat_path = cache_dir.join(format!("crossmap_kongying_catalog_map{map_id}_v1.json"));

    if let (Some(ref_cache), Some(markers)) = (
        read_cached_kongying_ref(&ref_path, true),
        read_cached_kongying_map_catalog(&cat_path, map_id, true),
    ) {
        return Ok(ExportCatalogHandle::Full {
            anchors: ref_cache.anchor_markers,
            targets: markers,
        });
    }

    let fetch_res: CoreResult<ExportCatalogHandle> = async {
        let client = build_http_client()?;
        let auth_client = build_no_redirect_http_client()?;
        let bearer = obtain_kongying_guest_bearer(&client, &auth_client).await?;
        let ref_cache = load_or_fetch_kongying_ref(&auth_client, cache_dir, &bearer).await?;

        // On a cold cache, fetch only the Stage 1 groups matching the player's marked labels first
        // so quick export finishes quickly; if any pin stays unmatched, we expand to the full map
        // catalog and persist it for subsequent exports and Importer runs.
        if let Some(groups) = kongying_primary_groups_for_labels(needed_labels) {
            let mut scoped_ids: Vec<i64> = ref_cache
                .item_meta
                .iter()
                .filter(|(_, meta)| {
                    meta.map_id == map_id
                        && meta.group.as_deref().is_some_and(|g| groups.contains(g))
                })
                .map(|(&iid, _)| iid)
                .collect();
            scoped_ids.sort_unstable();
            let all_count = ref_cache
                .item_meta
                .values()
                .filter(|meta| meta.map_id == map_id && meta.group.is_some())
                .count();
            if !scoped_ids.is_empty() && scoped_ids.len() < all_count {
                let mut scoped_markers =
                    fetch_kongying_markers(&auth_client, &bearer, &ref_cache.item_meta, &scoped_ids)
                        .await?;
                scoped_markers.retain(|m| m.map_id == map_id);
                let fetched_set: HashSet<i64> = scoped_ids.into_iter().collect();
                return Ok(ExportCatalogHandle::ColdScoped {
                    client: auth_client,
                    bearer,
                    cache_dir: cache_dir.to_path_buf(),
                    ref_cache,
                    map_id,
                    fetched_item_ids: fetched_set,
                    initial_targets: scoped_markers,
                });
            }
        }

        let markers =
            load_or_fetch_kongying_map_catalog(&auth_client, cache_dir, &bearer, &ref_cache, map_id)
                .await?;
        Ok(ExportCatalogHandle::Full {
            anchors: ref_cache.anchor_markers,
            targets: markers,
        })
    }
    .await;

    match fetch_res {
        Ok(handle) if !handle.anchors().is_empty() && !handle.initial_targets().is_empty() => {
            Ok(handle)
        }
        err_or_empty => {
            if let (Some(ref_cache), Some(markers)) = (
                read_cached_kongying_ref(&ref_path, false),
                read_cached_kongying_map_catalog(&cat_path, map_id, false),
            ) {
                return Ok(ExportCatalogHandle::Full {
                    anchors: ref_cache.anchor_markers,
                    targets: markers,
                });
            }
            match err_or_empty {
                Err(e) => Err(e),
                Ok(_) => Err(CoreError::NotFound(format!(
                    "Kongying catalog has no markers for map_id={map_id}"
                ))),
            }
        }
    }
}

/// True when a `/cross_map_export` request asks for `kongying` output directly from HoYoLAB
/// `point_list` + `marked_list` without supplying caller-provided `target_pins` or a custom affine.
pub fn request_uses_cached_kongying_export(req: &Value) -> bool {
    let Some(obj) = req.as_object() else {
        return false;
    };
    let fmt = obj
        .get("target_format")
        .or_else(|| obj.get("format"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !fmt.eq_ignore_ascii_case("kongying") {
        return false;
    }
    if obj.get("point_list").is_none_or(Value::is_null)
        || obj.get("marked_list").is_none_or(Value::is_null)
    {
        return false;
    }
    let has_explicit_targets = obj
        .get("target_pins")
        .or_else(|| obj.get("target_markers"))
        .is_some_and(|v| match v {
            Value::Array(a) => !a.is_empty(),
            Value::Object(m) => !m.is_empty(),
            _ => false,
        });
    if has_explicit_targets {
        return false;
    }
    if obj.get("affine").is_some_and(Value::is_object)
        || obj.get("src_anchors").is_some_and(Value::is_array)
        || obj
            .get("use_identity_affine")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return false;
    }
    true
}

async fn export_hoyolab_to_kongying_with_loader<F, Fut>(
    req: &Value,
    load_catalog: F,
) -> CoreResult<Value>
where
    F: FnOnce(i64, HashSet<i64>) -> Fut,
    Fut: std::future::Future<Output = CoreResult<ExportCatalogHandle>>,
{
    let obj = req
        .as_object()
        .ok_or_else(|| CoreError::InvalidArgument("Request body must be a JSON object".into()))?;
    let map_id = obj
        .get("map_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .unwrap_or(2);
    let point_list = obj
        .get("point_list")
        .filter(|v| !v.is_null())
        .ok_or_else(|| CoreError::InvalidArgument("Missing point_list".into()))?;
    let marked_list = obj
        .get("marked_list")
        .filter(|v| !v.is_null())
        .ok_or_else(|| CoreError::InvalidArgument("Missing marked_list".into()))?;
    let include_ambiguous = obj
        .get("include_ambiguous")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let existing_payload = obj.get("existing_payload").filter(|v| !v.is_null());

    let reg = CategoryRegistry::embedded();
    let parsed = parse_hoyolab_export(point_list, marked_list, map_id, Some(reg))?;
    let source_pins = parsed.pins;
    let missing_ids = parsed.missing_from_point_list;
    let now_sec = now_unix_secs() as i64;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_i64, |d| d.as_millis() as i64);

    if source_pins.is_empty() {
        let base_payload = json!({
            "Data_KYJG": [],
            "Time_KYJG": {},
            "updated_at": now_ms,
        });
        let payload = if let Some(existing) = existing_payload
            && existing.as_object().is_some_and(|m| !m.is_empty())
        {
            KongyingAdapter::merge_existing(existing, &base_payload, Some(now_ms))?
        } else {
            base_payload
        };
        let report = TransferSummary {
            total_source_pins: 0,
            matched_count: 0,
            confident_count: 0,
            ambiguous_count: 0,
            unmatched_count: 0,
            unmapped_categories: Vec::new(),
            missing_from_point_list_count: missing_ids.len(),
            match_rate_pct: 0.0,
        };
        return Ok(json!({
            "ok": true,
            "format": "kongying",
            "payload": payload,
            "report": report,
        }));
    }

    let needed_labels: HashSet<i64> = source_pins.iter().map(|p| p.label_id).collect();
    let handle = match load_catalog(map_id, needed_labels).await {
        Ok(h) => h,
        Err(err) => {
            return Ok(json!({
                "ok": false,
                "format": "kongying",
                "payload": Value::Null,
                "report": Value::Null,
                "error_code": "kongying_catalog_unavailable",
                "error": format!("Kongying catalog unavailable for map_id={map_id}: {err}"),
            }));
        }
    };

    let hoyo_pts = parse_hoyolab_points_lite(point_list, None)?;
    let marked_ids: HashSet<i64> = source_pins.iter().map(|p| p.hoyolab_id).collect();
    let empty_marked = HashSet::new();
    let mut plan = match_hoyolab_map_to_kongying(
        map_id,
        &marked_ids,
        &hoyo_pts,
        handle.anchors(),
        handle.initial_targets(),
        &empty_marked,
    );

    if plan.calibrated_anchors > 0
        && plan.unmatched_count > 0
        && let Ok(Some((full_anchors, full_targets))) = handle.expand_remaining_if_scoped().await
    {
        plan = match_hoyolab_map_to_kongying(
            map_id,
            &marked_ids,
            &hoyo_pts,
            &full_anchors,
            &full_targets,
            &empty_marked,
        );
    }

    if plan.calibrated_anchors == 0 {
        return Ok(json!({
            "ok": false,
            "format": "kongying",
            "payload": Value::Null,
            "report": Value::Null,
            "error_code": "kongying_catalog_unavailable",
            "error": format!("Kongying catalog could not calibrate anchors for map_id={map_id}"),
        }));
    }

    let mut matched_ids_set: BTreeSet<i64> = BTreeSet::new();
    for id in plan
        .exact_ids
        .iter()
        .chain(plan.high_ids.iter())
        .chain(plan.medium_ids.iter())
    {
        matched_ids_set.insert(*id);
    }
    let confident_count = matched_ids_set.len();
    let mut ambiguous_count = 0usize;
    if include_ambiguous {
        for &id in &plan.ambiguous_ids {
            if matched_ids_set.insert(id) {
                ambiguous_count += 1;
            }
        }
    }

    let data_kyjg: Vec<i64> = matched_ids_set.into_iter().collect();
    let ts_str = format_kongying_time(now_sec);
    let mut time_kyjg = Map::with_capacity(data_kyjg.len());
    for &kid in &data_kyjg {
        time_kyjg.insert(kid.to_string(), Value::String(ts_str.clone()));
    }
    let base_payload = json!({
        "Data_KYJG": data_kyjg,
        "Time_KYJG": Value::Object(time_kyjg),
        "updated_at": now_ms,
    });
    let payload = if let Some(existing) = existing_payload
        && existing.as_object().is_some_and(|m| !m.is_empty())
    {
        KongyingAdapter::merge_existing(existing, &base_payload, Some(now_ms))?
    } else {
        base_payload
    };

    let matched_count = confident_count + ambiguous_count;
    let total_source = source_pins.len();
    let unmatched_count = total_source.saturating_sub(matched_count);
    let total_considered = total_source + missing_ids.len();
    let match_rate_pct = if total_considered > 0 {
        ((100.0 * (matched_count as f64) / (total_considered as f64)) * 100.0).round() / 100.0
    } else {
        0.0
    };
    let unmapped_categories: Vec<String> = source_pins
        .iter()
        .filter(|p| p.canonical_category.starts_with("unmapped_"))
        .map(|p| p.canonical_category.clone())
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let report = TransferSummary {
        total_source_pins: total_source,
        matched_count,
        confident_count,
        ambiguous_count,
        unmatched_count,
        unmapped_categories,
        missing_from_point_list_count: missing_ids.len(),
        match_rate_pct,
    };

    Ok(json!({
        "ok": true,
        "format": "kongying",
        "payload": payload,
        "report": report,
    }))
}

/// Quick-export HoYoLAB marked pins to Kongying Tavern `Data_KYJG` JSON using the Importer's
/// cached/live Kongying catalog rather than an empty target list.
pub async fn export_hoyolab_to_kongying_cached(
    req: &Value,
    cache_dir: &Path,
) -> CoreResult<Value> {
    let dir = cache_dir.to_path_buf();
    export_hoyolab_to_kongying_with_loader(req, move |map_id, needed_labels| async move {
        resolve_kongying_catalog_for_export(&dir, map_id, &needed_labels).await
    })
    .await
}

// ---------------------------------------------------------------------------
// Request Helpers & Unified Preview Orchestrator
// ---------------------------------------------------------------------------

fn parse_i64_array_loose(v: &Value) -> Vec<i64> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    for item in arr.iter().take(MAX_INLINE_IMPORT_ITEMS) {
        if let Some(i) = item.as_i64() {
            seen.insert(i);
        } else if let Some(s) = item.as_str()
            && let Ok(i) = s.trim().parse::<i64>()
        {
            seen.insert(i);
        }
    }
    seen.into_iter().collect()
}

fn check_inline_list_cap(v: &Value, field: &str, max_items: usize) -> CoreResult<()> {
    let count_opt = v
        .as_array()
        .map(Vec::len)
        .or_else(|| {
            v.get("data")
                .and_then(|d| d.get("point_list").or(Some(d)))
                .and_then(Value::as_array)
                .map(Vec::len)
        })
        .or_else(|| {
            v.get("data")
                .and_then(|d| d.get("positions").or_else(|| d.get("pins")))
                .and_then(Value::as_array)
                .map(Vec::len)
        });
    if let Some(n) = count_opt
        && n > max_items
    {
        return Err(CoreError::InvalidArgument(format!(
            "{field} exceeds maximum ({n} > {max_items})"
        )));
    }
    Ok(())
}

fn parse_already_marked_by_map(req: &Map<String, Value>) -> CoreResult<HashMap<i64, HashSet<i64>>> {
    let mut out: HashMap<i64, HashSet<i64>> = HashMap::new();
    let Some(obj) = req
        .get("already_marked_by_map")
        .or_else(|| req.get("hoyolab_marked_by_map"))
        .and_then(Value::as_object)
    else {
        return Ok(out);
    };
    if obj.len() > MAX_INLINE_IMPORT_MAPS {
        return Err(CoreError::InvalidArgument(format!(
            "already_marked_by_map has too many maps ({} > {MAX_INLINE_IMPORT_MAPS})",
            obj.len()
        )));
    }
    let mut total_ids = 0usize;
    for (k, v) in obj {
        let Ok(mid) = k.trim().parse::<i64>() else {
            continue;
        };
        check_inline_list_cap(v, "already_marked_by_map", MAX_INLINE_IMPORT_ITEMS)?;
        let ids: HashSet<i64> = parse_i64_array_loose(v).into_iter().collect();
        total_ids = total_ids.saturating_add(ids.len());
        if total_ids > MAX_INLINE_IMPORT_ITEMS {
            return Err(CoreError::InvalidArgument(format!(
                "already_marked_by_map total IDs exceed {MAX_INLINE_IMPORT_ITEMS}"
            )));
        }
        out.insert(mid, ids);
    }
    Ok(out)
}

fn parse_inline_hoyolab_points_by_map(
    req: &Map<String, Value>,
) -> CoreResult<HashMap<i64, Vec<HoyolabPointLite>>> {
    let mut out = HashMap::new();
    let Some(obj) = req.get("hoyolab_points_by_map").and_then(Value::as_object) else {
        return Ok(out);
    };
    if obj.len() > MAX_INLINE_IMPORT_MAPS {
        return Err(CoreError::InvalidArgument(format!(
            "hoyolab_points_by_map has too many maps ({} > {MAX_INLINE_IMPORT_MAPS})",
            obj.len()
        )));
    }
    let trees = req.get("hoyolab_trees_by_map").and_then(Value::as_object);
    let mut total_pts = 0usize;
    for (k, v) in obj {
        let Ok(mid) = k.trim().parse::<i64>() else {
            continue;
        };
        check_inline_list_cap(v, "hoyolab_points_by_map", MAX_INLINE_IMPORT_ITEMS)?;
        let tree = trees.and_then(|t| t.get(k));
        if let Ok(pts) = parse_hoyolab_points_lite(v, tree) {
            total_pts = total_pts.saturating_add(pts.len());
            if total_pts > MAX_INLINE_IMPORT_ITEMS {
                return Err(CoreError::InvalidArgument(format!(
                    "hoyolab_points_by_map total points exceed {MAX_INLINE_IMPORT_ITEMS}"
                )));
            }
            out.insert(mid, pts);
        }
    }
    Ok(out)
}

fn extract_kongying_ids(req: &Map<String, Value>) -> Vec<i64> {
    if let Some(v) = req.get("kongying_ids") {
        let ids = parse_i64_array_loose(v);
        if !ids.is_empty() {
            return ids;
        }
    }
    if let Some(payload) = req.get("kongying_payload").or_else(|| req.get("payload")) {
        if payload.is_array() {
            return parse_i64_array_loose(payload);
        }
        if let Some(obj) = payload.as_object() {
            if let Some(v) = obj.get("Data_KYJG") {
                return parse_i64_array_loose(v);
            }
            if let Some(v) = obj.get("marked_layers") {
                return parse_i64_array_loose(v);
            }
            // Also support Kongying web gist export: { files: { Data_KYJG: { content: "[...]" } } }
            if let Some(content) = obj
                .get("files")
                .and_then(|f| f.get("Data_KYJG"))
                .and_then(|d| d.get("content"))
                .and_then(Value::as_str)
                && let Ok(parsed) = serde_json::from_str::<Value>(content)
            {
                return parse_i64_array_loose(&parsed);
            }
        }
    }
    Vec::new()
}

fn parse_hoyolab_source_marked_by_map(
    req: &Map<String, Value>,
    filter_map_id: Option<i64>,
) -> HashMap<i64, HashSet<i64>> {
    let mut out: HashMap<i64, HashSet<i64>> = HashMap::new();
    if let Some(obj) = req
        .get("source_marked_by_map")
        .or_else(|| req.get("hoyolab_marked_by_map"))
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            let Ok(mid) = k.trim().parse::<i64>() else {
                continue;
            };
            let ids: HashSet<i64> = parse_i64_array_loose(v).into_iter().collect();
            if !ids.is_empty() {
                out.insert(mid, ids);
            }
        }
        return out;
    }
    if let Some(v) = req.get("source_ids") {
        let ids: HashSet<i64> = parse_i64_array_loose(v).into_iter().collect();
        if !ids.is_empty() {
            out.insert(filter_map_id.unwrap_or(2), ids);
        }
    }
    out
}

fn parse_target_marked_ids(req: &Map<String, Value>) -> HashSet<i64> {
    req.get("target_marked_ids")
        .or_else(|| req.get("already_marked_ids"))
        .map(|v| parse_i64_array_loose(v).into_iter().collect())
        .unwrap_or_default()
}

fn is_import_provider(provider: &str) -> bool {
    is_official_map(provider) || matches!(provider, "appsample" | "kongying")
}

/// HoYoLAB and Miyoushe: separate accounts on the same pin ids and coordinates.
fn is_official_map(provider: &str) -> bool {
    matches!(provider, "hoyolab" | "miyoushe")
}

pub async fn execute_cross_map_import_preview(
    req: &Map<String, Value>,
    cache_dir: &Path,
) -> CoreResult<Value> {
    let source = req
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !is_import_provider(&source) {
        return Err(CoreError::InvalidArgument(format!(
            "Unsupported import source: {source:?} (expected \"hoyolab\", \"miyoushe\", \"appsample\", or \"kongying\")"
        )));
    }
    let target = req
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("hoyolab")
        .trim()
        .to_ascii_lowercase();
    if !is_import_provider(&target) {
        return Err(CoreError::InvalidArgument(format!(
            "Unsupported import target: {target:?} (expected \"hoyolab\", \"miyoushe\", \"appsample\", or \"kongying\")"
        )));
    }
    if source == target {
        return Err(CoreError::InvalidArgument(format!(
            "Source and target provider must differ (got {source:?})"
        )));
    }

    let to_official = is_official_map(&target);
    // Pins are matched against the official map being written to, else the one being read.
    let site = OfficialMapSite::from_provider(if to_official { &target } else { &source });

    let filter_map_id = req.get("map_id").and_then(Value::as_i64);
    let already_by_map = parse_already_marked_by_map(req)?;
    let target_marked_set = Arc::new(parse_target_marked_ids(req));
    let inline_hoyo = parse_inline_hoyolab_points_by_map(req)?;
    let client = build_http_client()?;
    let auth_client = build_no_redirect_http_client()?;

    let appsample_target_catalog: Option<Arc<Vec<AppsampleMarkerLite>>> = if target == "appsample" {
        let raw_target_cat = req
            .get("appsample_target_catalog")
            .or_else(|| req.get("target_catalog"))
            .or_else(|| req.get("target_markers"))
            .ok_or_else(|| {
                CoreError::InvalidArgument(
                    "Appsample target requires 'appsample_target_catalog' or 'target_catalog'".into(),
                )
            })?;
        check_inline_list_cap(raw_target_cat, "appsample_target_catalog", MAX_INLINE_IMPORT_ITEMS)?;
        let parsed = parse_appsample_markers_v5(raw_target_cat)?;
        if parsed.len() > MAX_INLINE_IMPORT_ITEMS {
            return Err(CoreError::InvalidArgument(format!(
                "appsample_target_catalog exceeds {MAX_INLINE_IMPORT_ITEMS}"
            )));
        }
        Some(Arc::new(parsed))
    } else {
        None
    };

    type SharedKongyingPair = (Arc<Vec<KongyingMarkerLite>>, Arc<Vec<KongyingMarkerLite>>);
    let inline_ky_targets: Option<SharedKongyingPair> =
        if target == "kongying"
            && let (Some(a_val), Some(t_val)) = (
                req.get("kongying_anchors"),
                req.get("kongying_target_markers"),
            )
        {
            check_inline_list_cap(a_val, "kongying_anchors", MAX_INLINE_KONGYING_ANCHORS)?;
            check_inline_list_cap(t_val, "kongying_target_markers", MAX_INLINE_IMPORT_ITEMS)?;
            let a_vec: Vec<KongyingMarkerLite> = serde_json::from_value(a_val.clone())?;
            let t_vec: Vec<KongyingMarkerLite> = serde_json::from_value(t_val.clone())?;
            if a_vec.len() > MAX_INLINE_KONGYING_ANCHORS || t_vec.len() > MAX_INLINE_IMPORT_ITEMS {
                return Err(CoreError::InvalidArgument(
                    "Inline Kongying markers exceed limit".into(),
                ));
            }
            Some((Arc::new(a_vec), Arc::new(t_vec)))
        } else {
            None
        };

    let mut ky_auth: Option<(String, KongyingRefCache)> = None;
    let mut map_plans: Vec<MapImportPlan> = Vec::new();
    let empty_already = HashSet::new();

    match source.as_str() {
        "appsample" => {
            let raw_catalog = req
                .get("catalog")
                .or_else(|| req.get("markers"))
                .or_else(|| req.get("appsample_payload"))
                .ok_or_else(|| {
                    CoreError::InvalidArgument(
                        "Appsample import requires 'markers' or 'catalog' payload".into(),
                    )
                })?;
            check_inline_list_cap(raw_catalog, "catalog", MAX_INLINE_IMPORT_ITEMS)?;
            let catalog_vec: Vec<AppsampleMarkerLite> = parse_appsample_markers_v5(raw_catalog)?;
            if catalog_vec.len() > MAX_INLINE_IMPORT_ITEMS {
                return Err(CoreError::InvalidArgument(format!(
                    "Appsample catalog exceeds {MAX_INLINE_IMPORT_ITEMS}"
                )));
            }
            let found_set: Option<Arc<HashSet<i64>>> = req
                .get("found_ids")
                .or_else(|| req.get("ids"))
                .map(|v| Arc::new(parse_i64_array_loose(v).into_iter().collect()));

            let mut touched_maps: BTreeSet<i64> = BTreeSet::new();
            for m in &catalog_vec {
                if !PERMANENT_MAP_IDS.contains(&m.map_id) {
                    continue;
                }
                if let Some(target_mid) = filter_map_id
                    && m.map_id != target_mid
                {
                    continue;
                }
                if found_set.as_ref().is_none_or(|s| s.contains(&m.id)) {
                    touched_maps.insert(m.map_id);
                }
            }
            let catalog = Arc::new(catalog_vec);

            if target == "kongying" && inline_ky_targets.is_none() && !touched_maps.is_empty() {
                let bearer = obtain_kongying_guest_bearer(&client, &auth_client).await?;
                let ref_cache = load_or_fetch_kongying_ref(&auth_client, cache_dir, &bearer).await?;
                ky_auth = Some((bearer, ref_cache));
            }
            let ky_anchors_arc = ky_auth
                .as_ref()
                .map(|(_, rc)| Arc::new(rc.anchor_markers.clone()));

            for mid in touched_maps {
                let hoyo_pts = if let Some(pts) = inline_hoyo.get(&mid) {
                    pts.clone()
                } else {
                    fetch_hoyolab_map_points_cached(&client, cache_dir, mid, site).await?
                };
                let plan = if to_official {
                    let already = already_by_map.get(&mid).unwrap_or(&empty_already).clone();
                    let cat_c = Arc::clone(&catalog);
                    let fs_c = found_set.clone();
                    tokio::task::spawn_blocking(move || {
                        match_appsample_map_to_hoyolab(mid, &cat_c, fs_c.as_deref(), &hoyo_pts, &already)
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                } else {
                    let (anchors_arc, ky_targets_arc) = if let Some((a, t)) = &inline_ky_targets {
                        (Arc::clone(a), Arc::clone(t))
                    } else {
                        let (bearer, ref_cache) = ky_auth.as_ref().expect("ky_auth initialized");
                        let targets = load_or_fetch_kongying_map_catalog(
                            &auth_client,
                            cache_dir,
                            bearer,
                            ref_cache,
                            mid,
                        )
                        .await?;
                        (
                            Arc::clone(ky_anchors_arc.as_ref().expect("ky_anchors initialized")),
                            Arc::new(targets),
                        )
                    };
                    let cat_c = Arc::clone(&catalog);
                    let fs_c = found_set.clone();
                    let tm_c = Arc::clone(&target_marked_set);
                    tokio::task::spawn_blocking(move || {
                        match_appsample_map_to_kongying(
                            mid,
                            &cat_c,
                            fs_c.as_deref(),
                            &hoyo_pts,
                            &anchors_arc,
                            &ky_targets_arc,
                            &tm_c,
                        )
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                };
                map_plans.push(plan);
            }
        }
        "kongying" => {
            let (anchors_vec, user_markers_vec): (Vec<KongyingMarkerLite>, Vec<KongyingMarkerLite>) =
                if let (Some(a_val), Some(u_val)) = (
                    req.get("kongying_anchors"),
                    req.get("kongying_user_markers"),
                ) {
                    check_inline_list_cap(a_val, "kongying_anchors", MAX_INLINE_KONGYING_ANCHORS)?;
                    check_inline_list_cap(u_val, "kongying_user_markers", MAX_INLINE_IMPORT_ITEMS)?;
                    let a_v: Vec<KongyingMarkerLite> = serde_json::from_value(a_val.clone())?;
                    let u_v: Vec<KongyingMarkerLite> = serde_json::from_value(u_val.clone())?;
                    if a_v.len() > MAX_INLINE_KONGYING_ANCHORS
                        || u_v.len() > MAX_INLINE_IMPORT_ITEMS
                    {
                        return Err(CoreError::InvalidArgument(
                            "Inline Kongying payload exceeds limit".into(),
                        ));
                    }
                    (a_v, u_v)
                } else {
                    let ids = extract_kongying_ids(req);
                    if ids.is_empty() {
                        return Err(CoreError::InvalidArgument(
                            "Kongying import requires non-empty Data_KYJG / kongying_ids".into(),
                        ));
                    }
                    resolve_kongying_user_markers(&client, &auth_client, cache_dir, &ids).await?
                };

            let mut touched_maps: BTreeSet<i64> = BTreeSet::new();
            for m in &user_markers_vec {
                if !PERMANENT_MAP_IDS.contains(&m.map_id) {
                    continue;
                }
                if let Some(target_mid) = filter_map_id
                    && m.map_id != target_mid
                {
                    continue;
                }
                touched_maps.insert(m.map_id);
            }
            let anchors = Arc::new(anchors_vec);
            let user_markers = Arc::new(user_markers_vec);

            for mid in touched_maps {
                let hoyo_pts = if let Some(pts) = inline_hoyo.get(&mid) {
                    pts.clone()
                } else {
                    fetch_hoyolab_map_points_cached(&client, cache_dir, mid, site).await?
                };
                let plan = if to_official {
                    let already = already_by_map.get(&mid).unwrap_or(&empty_already).clone();
                    let a_c = Arc::clone(&anchors);
                    let u_c = Arc::clone(&user_markers);
                    tokio::task::spawn_blocking(move || {
                        match_kongying_map_to_hoyolab(mid, &a_c, &u_c, &hoyo_pts, &already)
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                } else {
                    let app_cat = Arc::clone(
                        appsample_target_catalog
                            .as_ref()
                            .expect("appsample_target_catalog initialized"),
                    );
                    let a_c = Arc::clone(&anchors);
                    let u_c = Arc::clone(&user_markers);
                    let tm_c = Arc::clone(&target_marked_set);
                    tokio::task::spawn_blocking(move || {
                        match_kongying_map_to_appsample(mid, &a_c, &u_c, &hoyo_pts, &app_cat, &tm_c)
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                };
                map_plans.push(plan);
            }
        }
        _ => {
            // Source is an official map
            let source_by_map = parse_hoyolab_source_marked_by_map(req, filter_map_id);
            if source_by_map.len() > MAX_INLINE_IMPORT_MAPS {
                return Err(CoreError::InvalidArgument(format!(
                    "source_marked_by_map has too many maps ({} > {MAX_INLINE_IMPORT_MAPS})",
                    source_by_map.len()
                )));
            }
            let mut touched_maps: BTreeSet<i64> = BTreeSet::new();
            for (&mid, ids) in &source_by_map {
                if !PERMANENT_MAP_IDS.contains(&mid) || ids.is_empty() {
                    continue;
                }
                if let Some(target_mid) = filter_map_id
                    && mid != target_mid
                {
                    continue;
                }
                touched_maps.insert(mid);
            }

            if target == "kongying" && inline_ky_targets.is_none() && !touched_maps.is_empty() {
                let bearer = obtain_kongying_guest_bearer(&client, &auth_client).await?;
                let ref_cache = load_or_fetch_kongying_ref(&auth_client, cache_dir, &bearer).await?;
                ky_auth = Some((bearer, ref_cache));
            }
            let ky_anchors_arc = ky_auth
                .as_ref()
                .map(|(_, rc)| Arc::new(rc.anchor_markers.clone()));

            for mid in touched_maps {
                let src_ids = source_by_map[&mid].clone();
                let hoyo_pts = if let Some(pts) = inline_hoyo.get(&mid) {
                    pts.clone()
                } else {
                    fetch_hoyolab_map_points_cached(&client, cache_dir, mid, site).await?
                };
                let plan = if to_official {
                    match_official_map_by_id(
                        mid,
                        &src_ids,
                        &hoyo_pts,
                        already_by_map.get(&mid).unwrap_or(&empty_already),
                    )
                } else if target == "appsample" {
                    let app_cat = Arc::clone(
                        appsample_target_catalog
                            .as_ref()
                            .expect("appsample_target_catalog initialized"),
                    );
                    let tm_c = Arc::clone(&target_marked_set);
                    tokio::task::spawn_blocking(move || {
                        match_hoyolab_map_to_appsample(mid, &src_ids, &hoyo_pts, &app_cat, &tm_c)
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                } else {
                    let (anchors_arc, ky_targets_arc) = if let Some((a, t)) = &inline_ky_targets {
                        (Arc::clone(a), Arc::clone(t))
                    } else {
                        let (bearer, ref_cache) = ky_auth.as_ref().expect("ky_auth initialized");
                        let targets = load_or_fetch_kongying_map_catalog(
                            &auth_client,
                            cache_dir,
                            bearer,
                            ref_cache,
                            mid,
                        )
                        .await?;
                        (
                            Arc::clone(ky_anchors_arc.as_ref().expect("ky_anchors initialized")),
                            Arc::new(targets),
                        )
                    };
                    let tm_c = Arc::clone(&target_marked_set);
                    tokio::task::spawn_blocking(move || {
                        match_hoyolab_map_to_kongying(
                            mid,
                            &src_ids,
                            &hoyo_pts,
                            &anchors_arc,
                            &ky_targets_arc,
                            &tm_c,
                        )
                    })
                    .await
                    .map_err(|e| CoreError::Sync(e.to_string()))?
                };
                map_plans.push(plan);
            }
        }
    }

    let mut tot_src = 0_usize;
    let mut tot_already = 0_usize;
    let mut tot_exact = 0_usize;
    let mut tot_high = 0_usize;
    let mut tot_med = 0_usize;
    let mut tot_amb = 0_usize;
    let mut tot_unm = 0_usize;
    let mut tot_cats: BTreeMap<String, usize> = BTreeMap::new();
    for p in &map_plans {
        tot_src += p.source_count;
        tot_already += p.already_marked_count;
        tot_exact += p.exact_ids.len();
        tot_high += p.high_ids.len();
        tot_med += p.medium_ids.len();
        tot_amb += p.ambiguous_ids.len();
        tot_unm += p.unmatched_count;
        for (k, v) in &p.category_counts {
            *tot_cats.entry(k.clone()).or_insert(0) += v;
        }
    }

    Ok(json!({
        "ok": true,
        "source": source,
        "target": target,
        "maps": map_plans,
        "totals": {
            "source_pins": tot_src,
            "already_marked": tot_already,
            "exact": tot_exact,
            "high": tot_high,
            "medium": tot_med,
            "ambiguous": tot_amb,
            "unmatched": tot_unm,
            "ready_new_default": tot_exact + tot_high + tot_med,
            "category_counts": tot_cats,
        }
    }))
}

// ---------------------------------------------------------------------------
// 1-Click Undo Rollback Snapshot Store
// ---------------------------------------------------------------------------

fn default_undo_target() -> String {
    "hoyolab".to_owned()
}

type OptId = Option<String>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportUndoSnapshot {
    pub id: String,
    pub created_at: u64,
    pub source: String,
    #[serde(default = "default_undo_target")]
    pub target: String,
    #[serde(default)]
    pub target_account_id: OptId,
    #[serde(default)]
    pub browser_instance_id: Option<String>,
    pub total_applied: usize,
    pub maps: BTreeMap<String, Vec<i64>>,
    #[serde(default)]
    pub reverted: bool,
    #[serde(default)]
    pub reverted_at: Option<u64>,
}

fn history_file_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("crossmap_import_history.json")
}

fn load_import_history_unlocked(cache_dir: &Path) -> Vec<ImportUndoSnapshot> {
    let p = history_file_path(cache_dir);
    let Ok(raw) = read_to_string_no_follow_bounded(&p, MAX_CROSSMAP_CACHE_JSON_BYTES) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<ImportUndoSnapshot>>(&raw).unwrap_or_default()
}

pub fn load_import_history(cache_dir: &Path) -> Vec<ImportUndoSnapshot> {
    let _guard = HISTORY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load_import_history_unlocked(cache_dir)
}

fn save_import_history_unlocked(cache_dir: &Path, items: &[ImportUndoSnapshot]) -> CoreResult<()> {
    create_dir_all_no_reparse(cache_dir)?;
    let bytes = serde_json::to_vec_pretty(items)?;
    write_bytes_atomic(&history_file_path(cache_dir), &bytes)?;
    Ok(())
}

pub fn handle_import_history_command(
    req: Option<&Map<String, Value>>,
    cache_dir: &Path,
) -> CoreResult<Value> {
    let _guard = HISTORY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(obj) = req else {
        let snapshots = load_import_history_unlocked(cache_dir);
        return Ok(json!({ "ok": true, "snapshots": snapshots }));
    };
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "list" | "" => {
            let snapshots = load_import_history_unlocked(cache_dir);
            Ok(json!({ "ok": true, "snapshots": snapshots }))
        }
        "save" => {
            let snap_val = obj
                .get("snapshot")
                .ok_or_else(|| CoreError::InvalidArgument("Missing snapshot object".into()))?;
            let mut snap: ImportUndoSnapshot = serde_json::from_value(snap_val.clone())?;
            if snap.maps.len() > MAX_UNDO_SNAPSHOT_MAPS {
                return Err(CoreError::InvalidArgument(format!(
                    "Snapshot maps exceed max ({MAX_UNDO_SNAPSHOT_MAPS})"
                )));
            }
            let total_pins: usize = snap.maps.values().map(Vec::len).sum();
            if total_pins > MAX_UNDO_SNAPSHOT_PINS {
                return Err(CoreError::InvalidArgument(format!(
                    "Snapshot total pin IDs exceed max ({MAX_UNDO_SNAPSHOT_PINS})"
                )));
            }
            if snap.id.chars().count() > 128 {
                snap.id = snap.id.chars().take(128).collect();
            }
            if snap.source.chars().count() > 64 {
                snap.source = snap.source.chars().take(64).collect();
            }
            if snap.target.chars().count() > 64 {
                snap.target = snap.target.chars().take(64).collect();
            }
            if snap.id.trim().is_empty() {
                snap.id = format!("imp_{}", now_unix_secs());
            }
            if snap.created_at == 0 {
                snap.created_at = now_unix_secs();
            }
            let mut list = load_import_history_unlocked(cache_dir);
            list.retain(|s| s.id != snap.id);
            list.insert(0, snap.clone());
            list.truncate(MAX_UNDO_SNAPSHOTS);
            save_import_history_unlocked(cache_dir, &list)?;
            Ok(json!({ "ok": true, "snapshot": snap, "snapshots": list }))
        }
        "mark_reverted" => {
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let mut list = load_import_history_unlocked(cache_dir);
            let mut found = false;
            for s in &mut list {
                if s.id == id {
                    s.reverted = true;
                    s.reverted_at = Some(now_unix_secs());
                    found = true;
                }
            }
            save_import_history_unlocked(cache_dir, &list)?;
            Ok(json!({ "ok": true, "updated": found, "snapshots": list }))
        }
        "delete" => {
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let mut list = load_import_history_unlocked(cache_dir);
            let before = list.len();
            list.retain(|s| s.id != id);
            save_import_history_unlocked(cache_dir, &list)?;
            Ok(json!({ "ok": true, "deleted": list.len() < before, "snapshots": list }))
        }
        other => Err(CoreError::InvalidArgument(format!(
            "Unsupported import history action: {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_core::cross_map_import::appsample_seed_affines;

    #[test]
    fn script_src_and_guest_token_extractors_work() {
        let html = r#"<!doctype html><script type="module" src="/assets/index.abc12345.js"></script>"#;
        assert_eq!(extract_script_srcs(html), vec!["/assets/index.abc12345.js"]);

        let sample_js = "const h = 'Basic dGVzdF9ndWVzdF90b2tlbg==';";
        assert_eq!(
            extract_guest_basic_token(sample_js).as_deref(),
            Some("Basic dGVzdF9ndWVzdF90b2tlbg==")
        );
    }

    #[tokio::test]
    async fn offline_preview_and_undo_history_roundtrip() {
        let tmp = std::env::temp_dir().join(format!(
            "gh_crossmap_service_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let af = appsample_seed_affines(2)[0];
        let (lng, lat) = af.inverse_apply(-500.0, 200.0);
        let req_val = json!({
            "source": "appsample",
            "found_ids": [9001],
            "markers": [
                {"id": 9001, "type": "o17", "mid": 2, "level": 0, "lng": lng, "lat": lat, "meta": ""}
            ],
            "hoyolab_points_by_map": {
                "2": {
                    "data": {
                        "point_list": [
                            {"id": 77001, "label_id": 17, "x_pos": -500.0, "y_pos": 200.0}
                        ]
                    }
                }
            },
            "already_marked_by_map": { "2": [] }
        });
        let preview =
            execute_cross_map_import_preview(req_val.as_object().unwrap(), &tmp)
                .await
                .unwrap();
        assert_eq!(preview["ok"], true);
        assert_eq!(preview["totals"]["exact"], 1);
        assert_eq!(preview["maps"][0]["exact_ids"], json!([77001]));

        // Undo snapshot store roundtrip (legacy snapshot without "target" defaults to "hoyolab")
        let save_req = json!({
            "action": "save",
            "snapshot": {
                "id": "imp_test_1",
                "created_at": 1700000000,
                "source": "appsample",
                "total_applied": 1,
                "maps": { "2": [77001] }
            }
        });
        let saved = handle_import_history_command(save_req.as_object(), &tmp).unwrap();
        assert_eq!(saved["snapshots"].as_array().unwrap().len(), 1);
        assert_eq!(saved["snapshots"][0]["target"], "hoyolab");

        let rev_req = json!({ "action": "mark_reverted", "id": "imp_test_1" });
        let rev = handle_import_history_command(rev_req.as_object(), &tmp).unwrap();
        assert_eq!(rev["snapshots"][0]["reverted"], true);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn all_six_directions_and_target_undo_snapshot_roundtrip() {
        use gh_core::cross_map_import::Affine2D;

        let tmp = std::env::temp_dir().join(format!(
            "gh_crossmap_6dir_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let aff_app = appsample_seed_affines(7)[0];
        let ky_af = Affine2D {
            ax: 0.25,
            bx: -950.0,
            cy: 0.25,
            dy: -200.0,
        };
        let tp_coords = [
            (-1000.0, -800.0),
            (1200.0, -600.0),
            (-800.0, 900.0),
            (1400.0, 1100.0),
            (200.0, 100.0),
        ];
        let mut ky_anchors = Vec::new();
        let mut hoyo_pts = Vec::new();
        for (i, &(kx, ky)) in tp_coords.iter().enumerate() {
            let (hx, hy) = ky_af.apply(kx, ky);
            ky_anchors.push(json!({
                "id": 1000 + i as i64,
                "title": "传送锚点",
                "x": kx,
                "y": ky,
                "map_id": 7,
                "area_code": "A:DQ:YUANXIAGONG",
                "primary_group": "Teleport",
                "all_groups": ["Teleport"],
                "item_names": "传送锚点",
                "is_underground": false
            }));
            hoyo_pts.push(json!({
                "id": 5000 + i as i64,
                "label_id": 3,
                "x_pos": hx,
                "y_pos": hy
            }));
        }
        let (hx, hy) = ky_af.apply(400.0, 300.0);
        hoyo_pts.push(json!({
            "id": 77001,
            "label_id": 17,
            "x_pos": hx,
            "y_pos": hy
        }));
        let (app_lng, app_lat) = aff_app.inverse_apply(hx, hy);
        let app_catalog = json!([{
            "id": 9001,
            "type": "o17",
            "mid": 7,
            "level": 5,
            "lng": app_lng,
            "lat": app_lat,
            "meta": ""
        }]);
        let ky_targets = json!([{
            "id": 3001,
            "title": "普通宝箱",
            "x": 400.0,
            "y": 300.0,
            "map_id": 7,
            "area_code": "A:DQ:YUANXIAGONG",
            "primary_group": "CommonChest",
            "all_groups": ["CommonChest"],
            "item_names": "普通的宝箱",
            "is_underground": false
        }]);
        let hoyo_by_map = json!({
            "7": { "data": { "point_list": hoyo_pts } }
        });

        // 1. Same source == target rejected
        let same_err = execute_cross_map_import_preview(
            json!({ "source": "appsample", "target": "appsample" })
                .as_object()
                .unwrap(),
            &tmp,
        )
        .await;
        assert!(same_err.is_err());

        // 2. appsample -> hoyolab
        let a2h = execute_cross_map_import_preview(
            json!({
                "source": "appsample",
                "target": "hoyolab",
                "found_ids": [9001],
                "markers": app_catalog,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(a2h["target"], "hoyolab");
        assert_eq!(a2h["maps"][0]["exact_ids"], json!([77001]));

        // 3. hoyolab -> appsample
        let h2a = execute_cross_map_import_preview(
            json!({
                "source": "hoyolab",
                "target": "appsample",
                "source_marked_by_map": { "7": [77001] },
                "appsample_target_catalog": app_catalog,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(h2a["source"], "hoyolab");
        assert_eq!(h2a["target"], "appsample");
        assert_eq!(h2a["maps"][0]["exact_ids"], json!([9001]));

        // 4. hoyolab -> kongying
        let h2k = execute_cross_map_import_preview(
            json!({
                "source": "hoyolab",
                "target": "kongying",
                "source_marked_by_map": { "7": [77001] },
                "kongying_anchors": ky_anchors,
                "kongying_target_markers": ky_targets,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(h2k["target"], "kongying");
        assert_eq!(h2k["maps"][0]["high_ids"], json!([3001]));

        // 5. appsample -> kongying
        let a2k = execute_cross_map_import_preview(
            json!({
                "source": "appsample",
                "target": "kongying",
                "found_ids": [9001],
                "markers": app_catalog,
                "kongying_anchors": ky_anchors,
                "kongying_target_markers": ky_targets,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(a2k["maps"][0]["high_ids"], json!([3001]));

        // 6. kongying -> hoyolab & kongying -> appsample
        let k2h = execute_cross_map_import_preview(
            json!({
                "source": "kongying",
                "target": "hoyolab",
                "kongying_anchors": ky_anchors,
                "kongying_user_markers": ky_targets,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(k2h["maps"][0]["high_ids"], json!([77001]));

        let k2a = execute_cross_map_import_preview(
            json!({
                "source": "kongying",
                "target": "appsample",
                "kongying_anchors": ky_anchors,
                "kongying_user_markers": ky_targets,
                "appsample_target_catalog": app_catalog,
                "hoyolab_points_by_map": hoyo_by_map
            })
            .as_object()
            .unwrap(),
            &tmp,
        )
        .await
        .unwrap();
        assert_eq!(k2a["maps"][0]["high_ids"], json!([9001]));

        // 7. Miyoushe stands in for HoYoLAB in every direction: same ids, own account.
        let preview = |body: Value| {
            let tmp = tmp.clone();
            async move { execute_cross_map_import_preview(body.as_object().unwrap(), &tmp).await }
        };
        let a2m = preview(json!({
            "source": "appsample", "target": "miyoushe", "found_ids": [9001],
            "markers": app_catalog, "hoyolab_points_by_map": hoyo_by_map
        }))
        .await
        .unwrap();
        assert_eq!(a2m["target"], "miyoushe");
        assert_eq!(a2m["maps"][0]["exact_ids"], json!([77001]));
        let m2k = preview(json!({
            "source": "miyoushe", "target": "kongying",
            "source_marked_by_map": { "7": [77001] },
            "kongying_anchors": ky_anchors, "kongying_target_markers": ky_targets,
            "hoyolab_points_by_map": hoyo_by_map
        }))
        .await
        .unwrap();
        assert_eq!(m2k["source"], "miyoushe");
        assert_eq!(m2k["maps"][0]["high_ids"], json!([3001]));

        // 8. Between the two official maps ids are copied as they are; an id the target map does not
        // have is reported and never written, and pins already marked there are skipped.
        for (source, target) in [("hoyolab", "miyoushe"), ("miyoushe", "hoyolab")] {
            let body = |already: Value| {
                json!({
                    "source": source, "target": target,
                    "source_marked_by_map": { "7": [77001, 999_999] },
                    "already_marked_by_map": already,
                    "hoyolab_points_by_map": hoyo_by_map
                })
            };
            let fresh = preview(body(json!({}))).await.unwrap();
            assert_eq!(fresh["maps"][0]["exact_ids"], json!([77001]), "{source} -> {target}");
            assert_eq!(fresh["totals"]["unmatched"], 1);
            assert_eq!(fresh["totals"]["source_pins"], 2);
            let again = preview(body(json!({ "7": [77001] }))).await.unwrap();
            assert_eq!(again["maps"][0]["exact_ids"], json!([]));
            assert_eq!(again["totals"]["already_marked"], 1);
        }
        assert!(preview(json!({"source": "miyoushe", "target": "miyoushe"})).await.is_err());

        // Undo snapshot preserves explicit target ("kongying")
        let save_req = json!({
            "action": "save",
            "snapshot": {
                "id": "imp_test_ky",
                "created_at": 1700000100,
                "source": "hoyolab",
                "target": "kongying",
                "total_applied": 1,
                "maps": { "7": [3001] }
            }
        });
        let saved = handle_import_history_command(save_req.as_object(), &tmp).unwrap();
        assert_eq!(saved["snapshot"]["target"], "kongying");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wave4_script_src_redirect_and_streaming_body_caps() {
        use axum::Router;
        use axum::http::header::LOCATION;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::{get, post};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // 1. data-src= must NOT match src=, and strict URL validator rejects off-origin / non-HTTPS / userinfo / bad port
        let tricky_html = r#"<!doctype html><script data-src="/evil.js" src="/assets/ok.js"></script><script data-src="/only-data.js"></script>"#;
        assert_eq!(extract_script_srcs(tricky_html), vec!["/assets/ok.js"]);

        let prod_root = Url::parse(KONGYING_WEB_ROOT).unwrap();
        assert!(validate_kongying_script_url(&prod_root, "/assets/app.js?v=1").is_some());
        assert!(validate_kongying_script_url(&prod_root, "https://v3.yuanshen.site:8443/app.js").is_none());
        assert!(validate_kongying_script_url(&prod_root, "https://evil.example/app.js").is_none());
        assert!(validate_kongying_script_url(&prod_root, "http://v3.yuanshen.site/app.js").is_none());
        assert!(validate_kongying_script_url(&prod_root, "https://user:pw@v3.yuanshen.site/app.js").is_none());
        assert!(validate_kongying_script_url(&prod_root, "/assets/style.css").is_none());

        let evil_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let eh = Arc::clone(&evil_hits);
        let auth_redir_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ah = Arc::clone(&auth_redir_hits);

        let evil_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let evil_port = evil_listener.local_addr().unwrap().port();
        let evil_app = Router::new()
            .route(
                "/evil.js",
                get(move || {
                    eh.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    async { "const h = 'Basic dGVzdF9ndWVzdF90b2tlbg==';" }
                }),
            )
            .route(
                "/auth-leak",
                post(move || {
                    ah.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    async { axum::Json(json!({"access_token": "leaked"})) }
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(evil_listener, evil_app).await;
        });

        let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let main_port = main_listener.local_addr().unwrap().port();
        let main_app = Router::new()
            .route(
                "/",
                get(move || async move {
                    axum::response::Html(format!(
                        r#"<!doctype html>
                        <script data-src="/fake.js"></script>
                        <script src="http://127.0.0.1:{evil_port}/evil.js"></script>
                        <script src="https://evil.example/evil.js"></script>
                        <script src="/assets/guest.js?h=123"></script>"#
                    ))
                }),
            )
            .route(
                "/assets/guest.js",
                get(|| async { "const h = 'Basic dGVzdF9ndWVzdF90b2tlbg==';" }),
            )
            .route(
                "/oauth/token",
                post(|| async { axum::Json(json!({"access_token": "guest_ok_tok"})) }),
            )
            .route(
                "/redir-to-http",
                get(move || async move {
                    (
                        StatusCode::FOUND,
                        [(LOCATION, format!("http://127.0.0.1:{evil_port}/evil.js"))],
                        "",
                    )
                        .into_response()
                }),
            )
            .route(
                "/redir-to-evil-https",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(LOCATION, "https://evil.example/payload")],
                        "",
                    )
                        .into_response()
                }),
            )
            .route(
                "/auth-redir",
                post(move || async move {
                    (
                        StatusCode::FOUND,
                        [(LOCATION, format!("http://127.0.0.1:{evil_port}/auth-leak"))],
                        "",
                    )
                        .into_response()
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(main_listener, main_app).await;
        });

        // Raw chunked TCP server emitting >2 MiB without Content-Length
        let chunk_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let chunk_port = chunk_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            if let Ok((mut s, _)) = chunk_listener.accept().await {
                // Consume HTTP request headers before streaming response
                let mut req_buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 512];
                while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if req_buf.len() > 16 * 1024 {
                                break;
                            }
                        }
                    }
                }
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let mut frame = Vec::with_capacity(65536 + 16);
                frame.extend_from_slice(b"10000\r\n");
                frame.resize(frame.len() + 65536, b'A');
                frame.extend_from_slice(b"\r\n");
                for _ in 0..40 {
                    if s.write_all(&frame).await.is_err() {
                        return;
                    }
                }
                let _ = s.write_all(b"0\r\n\r\n").await;
            }
        });

        let client = build_http_client().unwrap();
        let auth_client = build_no_redirect_http_client().unwrap();
        let web_root = format!("http://127.0.0.1:{main_port}");
        let tok_url = format!("{web_root}/oauth/token");
        let bearer = obtain_kongying_guest_bearer_from(&client, &auth_client, &web_root, &tok_url)
            .await
            .expect("guest bearer");
        assert_eq!(bearer, "Bearer guest_ok_tok");
        assert_eq!(
            evil_hits.load(std::sync::atomic::Ordering::Acquire),
            0,
            "off-origin/data-src scripts must never be fetched"
        );

        // 2. Redirects to HTTP loopback or off-origin HTTPS must be blocked; auth redirect must not forward Authorization
        assert!(
            client
                .get(format!("{web_root}/redir-to-http"))
                .send()
                .await
                .is_err()
        );
        assert!(
            client
                .get(format!("{web_root}/redir-to-evil-https"))
                .send()
                .await
                .is_err()
        );
        assert!(
            post_kongying_json_retry(
                &auth_client,
                &format!("{web_root}/auth-redir"),
                "Bearer secret",
                None
            )
            .await
            .is_err()
        );
        assert_eq!(
            auth_redir_hits.load(std::sync::atomic::Ordering::Acquire),
            0,
            "no-redirect auth client must never follow 302"
        );

        // 3. Oversized streaming chunked response without Content-Length is rejected cleanly
        let over_resp = client
            .get(format!("http://127.0.0.1:{chunk_port}/oversized"))
            .send()
            .await
            .unwrap();
        assert!(
            read_limited_response_bytes(over_resp, MAX_KONGYING_HTML_BYTES, "stream cap test")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn export_hoyolab_to_kongying_offline_returns_unavailable_error_not_empty_payload() {
        let req = json!({
            "target_format": "kongying",
            "map_id": 2,
            "point_list": {
                "retcode": 0,
                "data": {
                    "point_list": [
                        { "id": 50001, "label_id": 17, "x_pos": 220.0, "y_pos": 340.0 }
                    ],
                    "label_list": [
                        { "id": 17, "name": "Common Chest" }
                    ]
                }
            },
            "marked_list": {
                "retcode": 0,
                "data": {
                    "list": [{ "id": 50001 }]
                }
            }
        });
        assert!(request_uses_cached_kongying_export(&req));
        let res = export_hoyolab_to_kongying_with_loader(&req, |_mid, _labels| async {
            Err(CoreError::Sync("offline test".into()))
        })
        .await
        .unwrap();
        assert_eq!(res["ok"], false, "offline Kongying export must fail cleanly, got {res}");
        assert_eq!(res["error_code"], "kongying_catalog_unavailable");
        assert!(res["payload"].is_null(), "must not return an empty Data_KYJG file on catalog failure");
    }

    fn gzip_test_bytes(data: &[u8]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn make_test_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "gh_crossmap_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn hoyolab_point_list_gzip_decode_and_caches_plain_json() {
        use axum::Router;
        use axum::http::HeaderMap as AxumHeaders;
        use axum::http::header::CONTENT_ENCODING;
        use axum::response::IntoResponse;
        use axum::routing::get;
        use tokio::net::TcpListener;

        crate::assert_test_listener("127.0.0.1", 0, 8765);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let saw_gzip_header = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_gz = Arc::clone(&saw_gzip_header);

        let pt_json = json!({
            "retcode": 0,
            "message": "OK",
            "data": {
                "point_list": [
                    { "id": 1001, "label_id": 17, "x_pos": 12.5, "y_pos": -34.0 }
                ],
                "label_list": [
                    { "id": 17, "name": "Common Chest" }
                ]
            }
        });
        let pt_gz = Arc::new(gzip_test_bytes(&serde_json::to_vec(&pt_json).unwrap()));
        let tree_gz = Arc::new(gzip_test_bytes(
            &serde_json::to_vec(&json!({ "retcode": 0, "data": { "tree": [] } })).unwrap(),
        ));

        let app = Router::new()
            .route(
                "/v2/map/point/list",
                get({
                    let pt_gz = Arc::clone(&pt_gz);
                    move |headers: AxumHeaders| {
                        let saw_gz = Arc::clone(&saw_gz);
                        let pt_gz = Arc::clone(&pt_gz);
                        async move {
                            if headers
                                .get(ACCEPT_ENCODING)
                                .and_then(|v| v.to_str().ok())
                                .is_some_and(|v| v.contains("gzip"))
                            {
                                saw_gz.store(true, std::sync::atomic::Ordering::Release);
                            }
                            ([(CONTENT_ENCODING, "gzip")], (*pt_gz).clone()).into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1/map/label/tree",
                get({
                    let tree_gz = Arc::clone(&tree_gz);
                    move || {
                        let tree_gz = Arc::clone(&tree_gz);
                        async move {
                            ([(CONTENT_ENCODING, "gzip")], (*tree_gz).clone()).into_response()
                        }
                    }
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = make_test_temp_dir("hoyo_gz");
        let client = build_http_client().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let pts = fetch_hoyolab_map_points_from_base(&client, &tmp, 2, &base, Duration::from_millis(5))
            .await
            .expect("gzip point/list should decode");
        assert!(saw_gzip_header.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].id, 1001);
        assert_eq!(pts[0].label_id, 17);

        let cached_raw = std::fs::read(tmp.join("crossmap_hoyo_pts_map2_v1.json")).unwrap();
        let cached_val: Value = serde_json::from_slice(&cached_raw).expect("cache must be plain JSON");
        assert_eq!(cached_val["retcode"], 0);
        assert_eq!(cached_val["data"]["point_list"][0]["id"], 1001);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn gzip_bomb_exceeding_cap_is_rejected() {
        let bomb = gzip_test_bytes(&vec![b'x'; 256 * 1024]);
        assert!(bomb.len() < 2048);
        let err = crate::http_encoding::decode_response_body_bounded(
            bomb,
            Some("gzip"),
            8192,
            "HoYoLAB point/list map=2",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("exceeded size cap"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn hoyolab_point_list_retries_after_mid_stream_drop_with_connection_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        crate::assert_test_listener("127.0.0.1", 0, 8765);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let attempt_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let retry_saw_close = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ac = Arc::clone(&attempt_count);
        let rsc = Arc::clone(&retry_saw_close);
        let ok_body = Arc::new(gzip_test_bytes(
            &serde_json::to_vec(&json!({
                "retcode": 0,
                "data": {
                    "point_list": [
                        { "id": 2002, "label_id": 17, "x_pos": 1.0, "y_pos": 2.0 }
                    ],
                    "label_list": [{ "id": 17, "name": "Common Chest" }]
                }
            }))
            .unwrap(),
        ));

        tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 512];
                while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if req_buf.len() > 16 * 1024 {
                                break;
                            }
                        }
                    }
                }
                let req_str = String::from_utf8_lossy(&req_buf);
                let is_tree = req_str.contains("/v1/map/label/tree");
                if is_tree {
                    let body = b"{\"retcode\":0,\"data\":{\"tree\":[]}}";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(body).await;
                    break;
                }
                let n = ac.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                if n == 0 {
                    // Send incomplete chunked body and abruptly close
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n{\"retcode\":0")
                        .await;
                    drop(sock);
                } else {
                    if req_str.to_ascii_lowercase().contains("connection: close") {
                        rsc.store(true, std::sync::atomic::Ordering::Release);
                    }
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        ok_body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&ok_body).await;
                }
            }
        });

        let tmp = make_test_temp_dir("hoyo_retry");
        let client = build_http_client().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let pts = fetch_hoyolab_map_points_from_base(&client, &tmp, 2, &base, Duration::from_millis(5))
            .await
            .expect("retry after mid-stream drop should succeed");
        assert_eq!(attempt_count.load(std::sync::atomic::Ordering::Acquire), 2);
        assert!(retry_saw_close.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].id, 2002);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn hoyolab_point_list_falls_back_to_stale_cache_when_upstream_fails() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;
        use tokio::net::TcpListener;

        crate::assert_test_listener("127.0.0.1", 0, 8765);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new()
            .route(
                "/v2/map/point/list",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "upstream down") }),
            )
            .route(
                "/v1/map/label/tree",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "upstream down") }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = make_test_temp_dir("hoyo_stale");
        let pt_path = tmp.join("crossmap_hoyo_pts_map2_v1.json");
        let stale_json = serde_json::to_vec(&json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 3003, "label_id": 17, "x_pos": 5.0, "y_pos": 6.0 }
                ],
                "label_list": [{ "id": 17, "name": "Common Chest" }]
            }
        }))
        .unwrap();
        std::fs::write(&pt_path, stale_json).unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&pt_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        assert!(!file_is_fresh(&pt_path, HOYOLAB_CACHE_TTL_SECS));

        let client = build_http_client().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let pts = fetch_hoyolab_map_points_from_base(&client, &tmp, 2, &base, Duration::from_millis(5))
            .await
            .expect("stale cache fallback should succeed");
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].id, 3003);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn hoyolab_point_list_nonzero_retcode_does_not_poison_cache_and_reports_source_chain() {
        use axum::Router;
        use axum::routing::get;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1. Non-zero retcode must fail and must never write cache
        crate::assert_test_listener("127.0.0.1", 0, 8765);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/v2/map/point/list",
            get(|| async { axum::Json(json!({ "retcode": -1, "message": "busy", "data": { "point_list": [] } })) }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = make_test_temp_dir("hoyo_poison");
        let client = build_http_client().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let err = fetch_hoyolab_map_points_from_base(&client, &tmp, 2, &base, Duration::from_millis(5))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("retcode=-1"), "unexpected error: {err}");
        assert!(!tmp.join("crossmap_hoyo_pts_map2_v1.json").exists());

        // 2. Mid-stream EOF must report byte count and underlying source cause
        let eof_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let eof_port = eof_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..HOYOLAB_POINT_LIST_MAX_ATTEMPTS {
                let Ok((mut sock, _)) = eof_listener.accept().await else {
                    break;
                };
                let mut req_buf = Vec::with_capacity(512);
                let mut buf = [0u8; 256];
                while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&buf[..n]);
                            if req_buf.len() > 8192 {
                                break;
                            }
                        }
                    }
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\n{\"retcode\":0")
                    .await;
                drop(sock);
            }
        });
        let eof_base = format!("http://127.0.0.1:{eof_port}");
        let eof_err =
            fetch_hoyolab_map_points_from_base(&client, &tmp, 2, &eof_base, Duration::from_millis(5))
                .await
                .unwrap_err()
                .to_string();
        assert!(
            eof_err.contains("read failed after "),
            "expected byte count in error: {eof_err}"
        );
        assert!(
            !eof_err.ends_with("error decoding response body"),
            "expected source cause beyond bare reqwest Kind::Decode message: {eof_err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
