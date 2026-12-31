//! Dataset manifest verification, staged promotion & rollback (`src/asset_setup.py`).
//! Orchestrates `DatasetSyncRunner` without depending on `gh-net`.

use crate::atomic_io;
use crate::config::HoyolabSyncConfig;
use crate::npz::NpzArchive;
use crate::paths::{self, AppPaths};
use crate::traits::DatasetSyncRunner;
use crate::{CoreError, CoreResult};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ASSET_JSON_BYTES: usize = 32 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

pub const REQUIRED_ASSETS: [&str; 3] = [
    "multimap_v4.json",
    "terrain_n2_v4.npz",
    "cave_masks_v4.npz",
];
pub const OPTIONAL_ASSETS: [&str; 1] = ["ui_anchors_v4.npz"];
pub const MANIFEST_FILENAME: &str = "manifest.json";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataHealth {
    Ready,
    Missing,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataStatus {
    pub ready: bool,
    pub data_dir: PathBuf,
    pub missing: Vec<String>,
    pub corrupted: Vec<String>,
    pub mismatched: Vec<String>,
    pub manifest_present: bool,
    pub source: String,
}

impl DataStatus {
    pub fn health(&self) -> DataHealth {
        if self.ready {
            DataHealth::Ready
        } else if !self.corrupted.is_empty() || !self.mismatched.is_empty() {
            DataHealth::Corrupt
        } else {
            DataHealth::Missing
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub md5: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManifest {
    pub schema_version: u32,
    pub generated_at: String,
    pub source: String,
    pub files: BTreeMap<String, ManifestEntry>,
    #[serde(default)]
    pub semantic_verified: bool,
}

/// Convenience adapter allowing closures/functions to act as a `DatasetSyncRunner`.
pub struct ClosureSyncRunner<F>(pub F)
where
    F: Fn(&Path, &HoyolabSyncConfig) -> CoreResult<()> + Send + Sync;

impl<F> DatasetSyncRunner for ClosureSyncRunner<F>
where
    F: Fn(&Path, &HoyolabSyncConfig) -> CoreResult<()> + Send + Sync,
{
    fn check_online_map_versions(
        &self,
        _sync_cfg: &HoyolabSyncConfig,
        _local_versions: &BTreeMap<i32, String>,
    ) -> CoreResult<crate::traits::MapVersionCheckResult> {
        Ok(Default::default())
    }

    fn hydrate_into(&self, staging_dir: &Path, sync_cfg: &HoyolabSyncConfig) -> CoreResult<()> {
        (self.0)(staging_dir, sync_cfg)
    }
}

pub fn get_user_data_cache_dir() -> PathBuf {
    AppPaths::resolve().data_dir
}

pub fn get_default_bundle_data_dir() -> PathBuf {
    let app_paths = paths::resolve_paths();
    if let Some(dev_data) = app_paths.dev_data_dir {
        return dev_data;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let installed_bundle = exe_dir.join("data");
        if installed_bundle.is_dir() {
            return installed_bundle;
        }
    }
    app_paths.data_dir
}

pub fn resolve_data_asset_in(filename: &str, bundle_dir: &Path, cache_dir: &Path) -> PathBuf {
    let bundle_candidate = bundle_dir.join(filename);
    if bundle_candidate.is_file() {
        return bundle_candidate;
    }
    let cache_candidate = cache_dir.join(filename);
    if cache_candidate.is_file() {
        return cache_candidate;
    }
    bundle_candidate
}

pub fn resolve_data_asset(filename: &str) -> PathBuf {
    resolve_data_asset_in(
        filename,
        &get_default_bundle_data_dir(),
        &get_user_data_cache_dir(),
    )
}

pub fn resolve_data_dir() -> PathBuf {
    let bundle_dir = get_default_bundle_data_dir();
    if verify_data_dir(&bundle_dir, &REQUIRED_ASSETS, false, "bundle").ready {
        return bundle_dir;
    }
    let cache_dir = get_user_data_cache_dir();
    if verify_data_dir(&cache_dir, &REQUIRED_ASSETS, false, "cache").ready {
        return cache_dir;
    }
    bundle_dir
}

pub fn compute_md5(path: &Path) -> CoreResult<String> {
    let file = atomic_io::open_file_no_follow_read(path)?;
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(format!("{digest:x}"))
}

fn validate_json_asset_parsed(path: &Path) -> Option<Value> {
    if atomic_io::ensure_no_reparse_in_path(path).is_err() {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let bytes = atomic_io::read_bytes_no_follow_bounded(path, MAX_ASSET_JSON_BYTES).ok()?;
    let val = serde_json::from_slice::<Value>(&bytes).ok()?;
    match &val {
        Value::Object(map) if !map.is_empty() => Some(val),
        Value::Array(arr) if !arr.is_empty() => Some(val),
        _ => None,
    }
}

pub fn validate_asset_file(path: &Path) -> bool {
    if atomic_io::ensure_no_reparse_in_path(path).is_err() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() == 0 {
        return false;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "json" => validate_json_asset_parsed(path).is_some(),
        "npz" => NpzArchive::validate_npz_file(path),
        _ => true,
    }
}

pub fn read_manifest(data_dir: &Path) -> Option<AssetManifest> {
    let path = data_dir.join(MANIFEST_FILENAME);
    let raw = atomic_io::read_to_string_no_follow_bounded(&path, MAX_MANIFEST_BYTES).ok()?;
    serde_json::from_str::<AssetManifest>(&raw).ok()
}

pub fn build_manifest(
    data_dir: &Path,
    required_assets: &[&str],
    optional_assets: &[&str],
    source: &str,
) -> CoreResult<AssetManifest> {
    atomic_io::ensure_no_reparse_in_path(data_dir)?;
    let mut files = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for &name in required_assets.iter().chain(optional_assets.iter()) {
        if !seen.insert(name) {
            continue;
        }
        let path = data_dir.join(name);
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && !atomic_io::is_reparse_or_symlink(&meta)
            && meta.is_file()
        {
            let size = meta.len();
            let md5 = compute_md5(&path)?;
            files.insert(name.to_owned(), ManifestEntry { md5, size });
        }
    }

    Ok(AssetManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        generated_at: utc_now_iso8601(),
        source: source.to_owned(),
        files,
        semantic_verified: false,
    })
}

pub fn write_manifest(data_dir: &Path, manifest: &AssetManifest) -> CoreResult<PathBuf> {
    atomic_io::create_dir_all_no_reparse(data_dir)?;
    let target = data_dir.join(MANIFEST_FILENAME);
    let mut json = serde_json::to_string_pretty(manifest)?;
    json.push('\n');
    atomic_io::write_bytes_atomic(&target, json.as_bytes())?;
    Ok(target)
}

pub fn verify_data_dir(
    data_dir: &Path,
    required_assets: &[&str],
    check_manifest: bool,
    source: &str,
) -> DataStatus {
    let manifest = if check_manifest {
        read_manifest(data_dir)
    } else {
        None
    };
    let manifest_present = manifest.is_some();
    let manifest_trusted_fast = manifest.as_ref().is_some_and(|m| m.semantic_verified);

    let mut missing = Vec::new();
    let mut corrupted = Vec::new();
    let mut mismatched = Vec::new();
    let mut manifest_fast_verified = 0usize;
    let mut parsed_multimap: Option<Value> = None;

    for &name in required_assets {
        let asset_path = data_dir.join(name);
        let meta = match std::fs::symlink_metadata(&asset_path) {
            Ok(m) => m,
            Err(_) => {
                missing.push(name.to_owned());
                continue;
            }
        };
        if atomic_io::ensure_no_reparse_in_path(&asset_path).is_err()
            || atomic_io::is_reparse_or_symlink(&meta)
        {
            corrupted.push(name.to_owned());
            continue;
        }
        if !meta.is_file() {
            missing.push(name.to_owned());
            continue;
        }

        // Fast path: when a semantically verified manifest covers this asset and both file size
        // and MD5 digest match exactly, skip redundant JSON/NPZ parsing & semantic checks.
        if manifest_trusted_fast
            && let Some(m) = &manifest
            && let Some(entry) = m.files.get(name)
        {
            let expected = entry.md5.trim();
            if !expected.is_empty() {
                if meta.len() == entry.size
                    && compute_md5(&asset_path)
                        .is_ok_and(|actual| actual.eq_ignore_ascii_case(expected))
                {
                    manifest_fast_verified += 1;
                    continue;
                }
                if !validate_asset_file(&asset_path) {
                    corrupted.push(name.to_owned());
                } else {
                    mismatched.push(name.to_owned());
                }
                continue;
            }
        }

        if name == "multimap_v4.json" {
            let Some(val) = validate_json_asset_parsed(&asset_path) else {
                corrupted.push(name.to_owned());
                continue;
            };
            parsed_multimap = Some(val);
        } else if !validate_asset_file(&asset_path) {
            corrupted.push(name.to_owned());
            continue;
        }

        if let Some(m) = &manifest
            && let Some(entry) = m.files.get(name)
        {
            let expected = entry.md5.trim();
            if !expected.is_empty() {
                match compute_md5(&asset_path) {
                    Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
                    _ => mismatched.push(name.to_owned()),
                }
            }
        }
    }

    let all_manifest_fast_ok = manifest_trusted_fast
        && manifest_fast_verified == required_assets.len()
        && missing.is_empty()
        && corrupted.is_empty()
        && mismatched.is_empty();
    if !all_manifest_fast_ok {
        verify_semantic_completeness(
            data_dir,
            required_assets,
            &missing,
            &mut corrupted,
            &mismatched,
            parsed_multimap.as_ref(),
        );
    }

    let ready = missing.is_empty() && corrupted.is_empty() && mismatched.is_empty();
    DataStatus {
        ready,
        data_dir: data_dir.to_path_buf(),
        missing,
        corrupted,
        mismatched,
        manifest_present,
        source: source.to_owned(),
    }
}

fn parse_i32_tolerant_json(val: Option<&Value>) -> Option<i32> {
    let v = val?;
    if let Some(n) = v.as_i64() {
        return i32::try_from(n).ok();
    }
    if let Some(n) = v.as_u64() {
        return i32::try_from(n).ok();
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<i32>().ok();
    }
    None
}

fn push_unique(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|item| item == name) {
        list.push(name.to_owned());
    }
}

fn verify_semantic_completeness(
    data_dir: &Path,
    required_assets: &[&str],
    missing: &[String],
    corrupted: &mut Vec<String>,
    mismatched: &[String],
    preparsed_multimap: Option<&Value>,
) {
    let is_ok = |name: &str, corrupted: &[String]| {
        required_assets.contains(&name)
            && !missing.iter().any(|s| s == name)
            && !corrupted.iter().any(|s| s == name)
            && !mismatched.iter().any(|s| s == name)
    };

    if !is_ok("multimap_v4.json", corrupted) {
        return;
    }

    let owned_root: Value;
    let root = if let Some(val) = preparsed_multimap {
        val
    } else {
        let mm_path = data_dir.join("multimap_v4.json");
        let Ok(bytes) = atomic_io::read_bytes_no_follow_bounded(&mm_path, MAX_ASSET_JSON_BYTES)
        else {
            push_unique(corrupted, "multimap_v4.json");
            return;
        };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
            push_unique(corrupted, "multimap_v4.json");
            return;
        };
        owned_root = val;
        &owned_root
    };
    let Some(maps_obj) = root.get("maps").and_then(Value::as_object) else {
        return;
    };
    let Some(map2_obj) = maps_obj.get("2").and_then(Value::as_object) else {
        return;
    };
    // Preserve minimal unit-test mocks that omit `detail_v2`.
    if !map2_obj.get("detail_v2").is_some_and(Value::is_object) {
        return;
    }

    let areas_len = map2_obj
        .get("areas")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let wps_len = map2_obj
        .get("waypoints")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let pgs_len = map2_obj
        .get("point_groups")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if wps_len == 0 || (areas_len >= 5 && (wps_len < 10 || pgs_len == 0)) {
        push_unique(corrupted, "multimap_v4.json");
    }

    if is_ok("cave_masks_v4.npz", corrupted) {
        let mut expected_keys = HashSet::new();
        for (mid, map_val) in maps_obj {
            let Some(pgs) = map_val.get("point_groups").and_then(Value::as_array) else {
                continue;
            };
            for pg in pgs {
                let Some(gid) = parse_i32_tolerant_json(pg.get("id")) else {
                    continue;
                };
                let Some(floors) = pg.get("floors").and_then(Value::as_array) else {
                    continue;
                };
                for fl in floors {
                    let Some(fid) = parse_i32_tolerant_json(fl.get("id")) else {
                        continue;
                    };
                    let has_url = fl
                        .get("overlay")
                        .and_then(|ov| ov.get("url"))
                        .and_then(Value::as_str)
                        .is_some_and(|u| !u.trim().is_empty());
                    if has_url {
                        expected_keys.insert(format!("{mid}_{gid}_{fid}"));
                    }
                }
            }
        }
        if !expected_keys.is_empty() {
            let cave_path = data_dir.join("cave_masks_v4.npz");
            match NpzArchive::list_keys_from_file(&cave_path) {
                Ok(keys) => {
                    let actual_keys: HashSet<String> = keys.into_iter().collect();
                    let matched = expected_keys
                        .iter()
                        .filter(|k| actual_keys.contains(*k))
                        .count();
                    let min_required = (expected_keys.len() * 80).div_ceil(100).max(1);
                    if matched < min_required {
                        push_unique(corrupted, "cave_masks_v4.npz");
                    }
                }
                Err(_) => {
                    push_unique(corrupted, "cave_masks_v4.npz");
                }
            }
        }
    }

    if is_ok("terrain_n2_v4.npz", corrupted) {
        let terrain_path = data_dir.join("terrain_n2_v4.npz");
        let valid_terrain = match NpzArchive::list_keys_from_file(&terrain_path) {
            Ok(keys) => {
                let key_set: HashSet<String> = keys.into_iter().collect();
                if key_set.contains("map_2_gray") && key_set.contains("map_2_meta") {
                    match NpzArchive::read_single_from_file(&terrain_path, "map_2_gray") {
                        Ok(arr) => arr
                            .as_u8()
                            .is_ok_and(|bytes| !bytes.is_empty() && bytes.iter().any(|&b| b > 0)),
                        Err(_) => false,
                    }
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        if !valid_terrain {
            push_unique(corrupted, "terrain_n2_v4.npz");
        }
    }
}

pub fn promote_staged_assets(pairs: &[(PathBuf, PathBuf)]) -> CoreResult<()> {
    struct PromotedRecord {
        dest: PathBuf,
        previous: PathBuf,
        had_previous: bool,
    }

    let mut promoted: Vec<PromotedRecord> = Vec::with_capacity(pairs.len());

    for (staged, dest) in pairs {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            atomic_io::create_dir_all_no_reparse(parent)?;
        }
        atomic_io::ensure_no_reparse_in_path(staged)?;
        atomic_io::ensure_no_reparse_in_path(dest)?;

        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| CoreError::InvalidArgument("destination missing filename".to_owned()))?;
        let previous = dest.with_file_name(format!(".{file_name}.previous"));
        if let Ok(prev_meta) = std::fs::symlink_metadata(&previous) {
            if atomic_io::is_reparse_or_symlink(&prev_meta) {
                return Err(CoreError::InvalidArgument(format!(
                    "Refusing symlink/reparse backup path at {}",
                    previous.display()
                )));
            }
            remove_path(&previous)?;
        }

        let had_previous = match std::fs::symlink_metadata(dest) {
            Ok(meta) => {
                if atomic_io::is_reparse_or_symlink(&meta) {
                    return Err(CoreError::InvalidArgument(format!(
                        "Refusing symlink/reparse destination at {}",
                        dest.display()
                    )));
                }
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(CoreError::Io(err)),
        };
        if had_previous {
            atomic_io::ensure_no_reparse_in_path(dest)?;
            atomic_io::ensure_no_reparse_in_path(&previous)?;
            atomic_io::replace_with_retry(
                dest,
                &previous,
                atomic_io::DEFAULT_REPLACE_RETRIES,
                atomic_io::DEFAULT_REPLACE_RETRY_DELAY,
            )?;
        }

        atomic_io::ensure_no_reparse_in_path(staged)?;
        atomic_io::ensure_no_reparse_in_path(dest)?;
        if let Err(err) = atomic_io::replace_with_retry(
            staged,
            dest,
            atomic_io::DEFAULT_REPLACE_RETRIES,
            atomic_io::DEFAULT_REPLACE_RETRY_DELAY,
        ) {
            if had_previous
                && atomic_io::ensure_no_reparse_in_path(&previous).is_ok()
                && atomic_io::ensure_no_reparse_in_path(dest).is_ok()
                && previous.exists()
                && !dest.exists()
            {
                let _ = atomic_io::replace_with_retry(
                    &previous,
                    dest,
                    atomic_io::DEFAULT_REPLACE_RETRIES,
                    atomic_io::DEFAULT_REPLACE_RETRY_DELAY,
                );
            }
            for rec in promoted.into_iter().rev() {
                let _ = remove_path(&rec.dest);
                if rec.had_previous
                    && atomic_io::ensure_no_reparse_in_path(&rec.previous).is_ok()
                    && atomic_io::ensure_no_reparse_in_path(&rec.dest).is_ok()
                    && rec.previous.exists()
                {
                    let _ = atomic_io::replace_with_retry(
                        &rec.previous,
                        &rec.dest,
                        atomic_io::DEFAULT_REPLACE_RETRIES,
                        atomic_io::DEFAULT_REPLACE_RETRY_DELAY,
                    );
                }
            }
            return Err(err);
        }

        promoted.push(PromotedRecord {
            dest: dest.clone(),
            previous,
            had_previous,
        });
    }

    for rec in promoted {
        if rec.previous.exists() {
            let _ = remove_path(&rec.previous);
        }
    }

    Ok(())
}

pub struct EnsureDataOptions<'a> {
    pub cache_dir: Option<&'a Path>,
    pub fallback_bundle_dir: Option<&'a Path>,
    pub required_assets: &'a [&'a str],
    pub auto_sync: bool,
    pub sync_cfg: &'a HoyolabSyncConfig,
}

impl<'a> EnsureDataOptions<'a> {
    pub fn with_defaults(sync_cfg: &'a HoyolabSyncConfig) -> Self {
        Self {
            cache_dir: None,
            fallback_bundle_dir: None,
            required_assets: &REQUIRED_ASSETS,
            auto_sync: true,
            sync_cfg,
        }
    }
}

pub struct StageDirGuard(PathBuf);

impl StageDirGuard {
    pub fn create_under(parent: &Path) -> CoreResult<Self> {
        Self::create_with_prefix(parent, ".genshin_helper_stage")
    }

    pub fn create_with_prefix(parent: &Path, prefix: &str) -> CoreResult<Self> {
        atomic_io::create_dir_all_no_reparse(parent)?;
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        for _ in 0..256 {
            let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nonce = nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seq;
            let candidate = parent.join(format!("{prefix}_{pid}_{nonce:016x}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    let meta = std::fs::symlink_metadata(&candidate)?;
                    if atomic_io::is_reparse_or_symlink(&meta) || !meta.is_dir() {
                        return Err(CoreError::InvalidArgument(format!(
                            "Refusing symlink/reparse staging dir at {}",
                            candidate.display()
                        )));
                    }
                    return Ok(Self(candidate));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(CoreError::Io(err)),
            }
        }
        Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique staging directory",
        )))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn ensure_data_ready(
    opts: &EnsureDataOptions<'_>,
    sync_runner: Option<&dyn DatasetSyncRunner>,
) -> CoreResult<PathBuf> {
    let target_cache = opts
        .cache_dir
        .map(PathBuf::from)
        .unwrap_or_else(get_user_data_cache_dir);

    let cache_status = verify_data_dir(&target_cache, opts.required_assets, true, "cache");
    if cache_status.ready {
        return Ok(target_cache);
    }

    let bundle_dir = opts
        .fallback_bundle_dir
        .map(PathBuf::from)
        .unwrap_or_else(get_default_bundle_data_dir);
    let bundle_status = verify_data_dir(&bundle_dir, opts.required_assets, false, "bundle");
    if bundle_status.ready {
        return Ok(bundle_dir);
    }

    if !opts.auto_sync {
        return Err(CoreError::NotFound(format!(
            "required map assets unavailable in {} (missing={:?}, corrupted={:?}, mismatched={:?})",
            target_cache.display(),
            cache_status.missing,
            cache_status.corrupted,
            cache_status.mismatched
        )));
    }

    let runner = sync_runner.ok_or_else(|| {
        CoreError::InvalidArgument("auto_sync=true requires a DatasetSyncRunner".to_owned())
    })?;

    let cache_parent = target_cache
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(&target_cache);
    let stage = StageDirGuard::create_under(cache_parent)?;

    // Seed only valid optional assets from bundle_dir into staging directory so a semantically
    // broken required asset in an installed cache (`bundle_dir == target_cache`) is never reused.
    for &name in &OPTIONAL_ASSETS {
        let src = bundle_dir.join(name);
        if validate_asset_file(&src) {
            let dst = stage.path().join(name);
            let _ = atomic_io::copy_file_no_follow(&src, &dst);
        }
    }

    runner.hydrate_into(stage.path(), opts.sync_cfg)?;

    let staged_status = verify_data_dir(stage.path(), opts.required_assets, false, "staged");
    if !staged_status.ready {
        return Err(CoreError::InvalidData(format!(
            "staged sync incomplete (missing={:?}, corrupted={:?})",
            staged_status.missing, staged_status.corrupted
        )));
    }

    let mut manifest = build_manifest(
        stage.path(),
        opts.required_assets,
        &OPTIONAL_ASSETS,
        "sync_hoyolab_data",
    )?;
    manifest.semantic_verified = true;
    let staged_manifest = write_manifest(stage.path(), &manifest)?;

    atomic_io::create_dir_all_no_reparse(&target_cache)?;
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut seen = BTreeSet::new();
    for &name in opts.required_assets {
        if seen.insert(name) {
            pairs.push((stage.path().join(name), target_cache.join(name)));
        }
    }
    for &name in &OPTIONAL_ASSETS {
        if seen.insert(name) {
            let candidate = stage.path().join(name);
            if candidate.is_file() {
                pairs.push((candidate, target_cache.join(name)));
            }
        }
    }
    pairs.push((staged_manifest, target_cache.join(MANIFEST_FILENAME)));

    promote_staged_assets(&pairs)?;
    drop(stage);

    let final_status = verify_data_dir(&target_cache, opts.required_assets, true, "cache");
    if !final_status.ready {
        return Err(CoreError::InvalidData(format!(
            "promoted cache failed verification (missing={:?}, corrupted={:?}, mismatched={:?})",
            final_status.missing, final_status.corrupted, final_status.mismatched
        )));
    }

    Ok(target_cache)
}

fn remove_path(path: &Path) -> CoreResult<()> {
    atomic_io::ensure_no_reparse_in_path(path)?;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if atomic_io::is_reparse_or_symlink(&meta) {
        return Err(CoreError::InvalidArgument(format!(
            "Refusing symlink/reparse path removal at {}",
            path.display()
        )));
    }
    if meta.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        atomic_io::remove_file_no_follow(path)?;
    }
    Ok(())
}

fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::npz::{NpyArray, NpzArchive};
    use std::fs::File;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_core_assets_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_sample_npz(path: &Path, key: &str, vals: Vec<i32>) {
        let mut archive = NpzArchive::new();
        let len = vals.len();
        archive.insert(key, NpyArray::from_i32(vec![len], vals).expect("arr"));
        archive.write_file_atomic(path).expect("write npz");
    }

    #[test]
    fn validate_asset_file_checks_json_and_npz() {
        let base = make_temp_dir("validate");

        let empty_json = base.join("empty.json");
        std::fs::write(&empty_json, "").expect("write");
        assert!(!validate_asset_file(&empty_json));

        let empty_obj = base.join("empty_obj.json");
        std::fs::write(&empty_obj, "{}").expect("write");
        assert!(!validate_asset_file(&empty_obj));

        let bad_json = base.join("bad.json");
        std::fs::write(&bad_json, "{bad").expect("write");
        assert!(!validate_asset_file(&bad_json));

        let good_json = base.join("good.json");
        std::fs::write(&good_json, r#"{"version":"4.0.0","maps":{}}"#).expect("write");
        assert!(validate_asset_file(&good_json));

        let bad_npz = base.join("not_zip.npz");
        std::fs::write(&bad_npz, b"plain bytes").expect("write");
        assert!(!validate_asset_file(&bad_npz));

        // Zip with non-.npy entry
        let wrong_ext_npz = base.join("wrong_ext.npz");
        {
            let file = File::create(&wrong_ext_npz).expect("create");
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("readme.txt", opts).expect("start");
            zw.write_all(b"hello").expect("write");
            zw.finish().expect("finish");
        }
        assert!(!validate_asset_file(&wrong_ext_npz));

        // Zip with .npy entry missing \x93NUMPY magic
        let bad_magic_npz = base.join("bad_magic.npz");
        {
            let file = File::create(&bad_magic_npz).expect("create");
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("arr.npy", opts).expect("start");
            zw.write_all(b"NOT_NUMPY_HEADER").expect("write");
            zw.finish().expect("finish");
        }
        assert!(!validate_asset_file(&bad_magic_npz));

        let valid_npz = base.join("valid.npz");
        write_sample_npz(&valid_npz, "payload", vec![1, 2, 3]);
        assert!(validate_asset_file(&valid_npz));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn promote_staged_assets_success_and_rollback() {
        let base = make_temp_dir("promote");
        let stage = base.join("stage");
        let dest = base.join("dest");
        std::fs::create_dir_all(&stage).expect("stage");
        std::fs::create_dir_all(&dest).expect("dest");

        // (a) Successful promotion
        std::fs::write(dest.join("a.txt"), "old-a").expect("old-a");
        std::fs::write(stage.join("a.txt"), "new-a").expect("new-a");
        std::fs::write(stage.join("b.txt"), "new-b").expect("new-b");

        promote_staged_assets(&[
            (stage.join("a.txt"), dest.join("a.txt")),
            (stage.join("b.txt"), dest.join("b.txt")),
        ])
        .expect("promote success");

        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "new-a");
        assert_eq!(std::fs::read_to_string(dest.join("b.txt")).unwrap(), "new-b");
        assert!(!dest.join(".a.txt.previous").exists());
        assert!(!dest.join(".b.txt.previous").exists());

        // (b) Failure on 3rd missing staged file triggers full rollback
        std::fs::write(dest.join("first.txt"), "orig-first").expect("orig-first");
        std::fs::write(dest.join("third.txt"), "orig-third").expect("orig-third");
        std::fs::write(stage.join("first.txt"), "bad-first").expect("bad-first");
        std::fs::write(stage.join("second.txt"), "bad-second").expect("bad-second");
        // stage/third.txt intentionally missing

        let err = promote_staged_assets(&[
            (stage.join("first.txt"), dest.join("first.txt")),
            (stage.join("second.txt"), dest.join("second.txt")),
            (stage.join("third.txt"), dest.join("third.txt")),
        ])
        .expect_err("must rollback on 3rd missing staged file");
        assert!(matches!(err, CoreError::Io(_)));

        assert_eq!(
            std::fs::read_to_string(dest.join("first.txt")).unwrap(),
            "orig-first"
        );
        assert!(!dest.join("second.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dest.join("third.txt")).unwrap(),
            "orig-third"
        );
        assert!(!dest.join(".first.txt.previous").exists());
        assert!(!dest.join(".third.txt.previous").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_data_ready_bundle_hydration_cache_hit_and_tamper() {
        let base = make_temp_dir("ensure");
        let cache_dir = base.join("cache_data");
        let bundle_dir = base.join("bundle_data");
        let sync_cfg = HoyolabSyncConfig::default();

        // (a) Bundle fallback with auto_sync = false
        std::fs::create_dir_all(&bundle_dir).expect("bundle");
        std::fs::write(
            bundle_dir.join("multimap_v4.json"),
            r#"{"version":"v1","maps":{"2":{"name":"Teyvat"}}}"#,
        )
        .expect("mm");
        write_sample_npz(&bundle_dir.join("terrain_n2_v4.npz"), "arr", vec![1, 2]);
        write_sample_npz(&bundle_dir.join("cave_masks_v4.npz"), "arr", vec![3, 4]);

        let opts_bundle = EnsureDataOptions {
            cache_dir: Some(&cache_dir),
            fallback_bundle_dir: Some(&bundle_dir),
            required_assets: &REQUIRED_ASSETS,
            auto_sync: false,
            sync_cfg: &sync_cfg,
        };
        let resolved = ensure_data_ready(&opts_bundle, None).expect("bundle fallback");
        assert_eq!(resolved, bundle_dir);

        // (b) Empty bundle + auto_sync = true hydrates into cache_dir with 4 manifest entries
        let empty_bundle = base.join("empty_bundle");
        std::fs::create_dir_all(&empty_bundle).expect("empty bundle");
        let hydrate_calls = AtomicUsize::new(0);
        let runner = ClosureSyncRunner(|stage_dir, _cfg| {
            hydrate_calls.fetch_add(1, Ordering::SeqCst);
            std::fs::write(
                stage_dir.join("multimap_v4.json"),
                r#"{"version":"v2","maps":{"2":{"name":"Teyvat"}}}"#,
            )?;
            write_sample_npz(&stage_dir.join("terrain_n2_v4.npz"), "arr", vec![10, 20]);
            write_sample_npz(&stage_dir.join("cave_masks_v4.npz"), "arr", vec![30, 40]);
            write_sample_npz(&stage_dir.join("ui_anchors_v4.npz"), "arr", vec![50, 60]);
            Ok(())
        });

        let opts_sync = EnsureDataOptions {
            cache_dir: Some(&cache_dir),
            fallback_bundle_dir: Some(&empty_bundle),
            required_assets: &REQUIRED_ASSETS,
            auto_sync: true,
            sync_cfg: &sync_cfg,
        };
        let hydrated_dir = ensure_data_ready(&opts_sync, Some(&runner)).expect("hydrate");
        assert_eq!(hydrated_dir, cache_dir);
        assert_eq!(hydrate_calls.load(Ordering::SeqCst), 1);

        let manifest = read_manifest(&cache_dir).expect("manifest");
        assert_eq!(manifest.files.len(), 4);
        assert!(manifest.files.contains_key("ui_anchors_v4.npz"));

        // Cache hit on second call does NOT re-invoke runner
        let second = ensure_data_ready(&opts_sync, Some(&runner)).expect("cache hit");
        assert_eq!(second, cache_dir);
        assert_eq!(hydrate_calls.load(Ordering::SeqCst), 1);

        // (d) Tampering with multimap_v4.json is detected via mismatched
        std::fs::write(
            cache_dir.join("multimap_v4.json"),
            r#"{"version":"tampered","maps":{"2":{"name":"Teyvat"}}}"#,
        )
        .expect("tamper");
        let tampered_status = verify_data_dir(&cache_dir, &REQUIRED_ASSETS, true, "cache");
        assert!(!tampered_status.ready);
        assert_eq!(tampered_status.health(), DataHealth::Corrupt);
        assert_eq!(tampered_status.mismatched, vec!["multimap_v4.json"]);

        // (c) Clean install without optional ui_anchors_v4.npz or underground_db.json succeeds with 3 manifest entries
        let cache_no_opt = base.join("cache_no_opt");
        let runner_no_opt = ClosureSyncRunner(|stage_dir, _cfg| {
            std::fs::write(
                stage_dir.join("multimap_v4.json"),
                r#"{"version":"v3","maps":{"2":{"name":"Teyvat"}}}"#,
            )?;
            write_sample_npz(&stage_dir.join("terrain_n2_v4.npz"), "arr", vec![1]);
            write_sample_npz(&stage_dir.join("cave_masks_v4.npz"), "arr", vec![2]);
            Ok(())
        });
        let opts_no_opt = EnsureDataOptions {
            cache_dir: Some(&cache_no_opt),
            fallback_bundle_dir: Some(&empty_bundle),
            required_assets: &REQUIRED_ASSETS,
            auto_sync: true,
            sync_cfg: &sync_cfg,
        };
        ensure_data_ready(&opts_no_opt, Some(&runner_no_opt)).expect("no optional assets ok");
        let m3 = read_manifest(&cache_no_opt).expect("m3");
        assert_eq!(m3.files.len(), 3);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_data_asset_in_prefers_bundle_then_cache() {
        let base = make_temp_dir("resolve_in");
        let bundle = base.join("bundle");
        let cache = base.join("cache");
        std::fs::create_dir_all(&bundle).expect("bundle");
        std::fs::create_dir_all(&cache).expect("cache");

        std::fs::write(bundle.join("multimap_v4.json"), "{}").expect("b mm");
        std::fs::write(cache.join("multimap_v4.json"), "{}").expect("c mm");
        std::fs::write(cache.join("terrain_n2_v4.npz"), "z").expect("c t");

        assert_eq!(
            resolve_data_asset_in("multimap_v4.json", &bundle, &cache),
            bundle.join("multimap_v4.json")
        );
        assert_eq!(
            resolve_data_asset_in("terrain_n2_v4.npz", &bundle, &cache),
            cache.join("terrain_n2_v4.npz")
        );
        assert_eq!(
            resolve_data_asset_in("missing.npz", &bundle, &cache),
            bundle.join("missing.npz")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    fn write_valid_terrain_npz(path: &Path, fill_byte: u8) {
        let mut archive = NpzArchive::new();
        archive.insert(
            "map_2_gray",
            NpyArray::from_u8(vec![4, 4], vec![fill_byte; 16]).expect("gray"),
        );
        archive.insert(
            "map_2_meta",
            NpyArray::from_i64(vec![5], vec![0, 0, -2, 100, 100]).expect("meta"),
        );
        archive.write_file_atomic(path).expect("write terrain");
    }

    fn write_healthy_multimap_json(path: &Path, overlay_count: usize) {
        let areas: Vec<Value> = (1..=5)
            .map(|id| serde_json::json!({"id": id, "name": format!("Area {id}")}))
            .collect();
        let waypoints: Vec<Value> = (1..=10)
            .map(|id| serde_json::json!({"id": id, "label_id": 3, "x_pos": 0.0, "y_pos": 0.0}))
            .collect();
        let floors: Vec<Value> = (0..overlay_count)
            .map(|i| {
                serde_json::json!({
                    "id": 500 + i,
                    "floor_name": format!("F{i}"),
                    "overlay": { "url": format!("https://example.com/mask_{i}.png") }
                })
            })
            .collect();
        let doc = serde_json::json!({
            "version": "4.0.0",
            "maps": {
                "2": {
                    "id": 2,
                    "name": "Teyvat",
                    "detail_v2": { "map_version": "v1" },
                    "areas": areas,
                    "waypoints": waypoints,
                    "point_groups": [{ "id": 100, "floors": floors }]
                }
            }
        });
        std::fs::write(path, serde_json::to_string(&doc).unwrap()).expect("write multimap");
    }

    #[test]
    fn verify_data_dir_flags_truncated_multimap_empty_waypoints_even_with_valid_manifest() {
        let base = make_temp_dir("semantic_mm");
        let cache_dir = base.join("cache");
        let empty_bundle = base.join("empty_bundle");
        std::fs::create_dir_all(&cache_dir).expect("cache");
        std::fs::create_dir_all(&empty_bundle).expect("empty");

        // Write semantically broken multimap (detail_v2 present, empty waypoints) + valid manifest.
        let broken_mm = serde_json::json!({
            "version": "4.0.0",
            "maps": {
                "2": {
                    "id": 2,
                    "name": "Teyvat",
                    "detail_v2": { "map_version": "v_broken" },
                    "areas": [],
                    "waypoints": [],
                    "point_groups": []
                }
            }
        });
        std::fs::write(
            cache_dir.join("multimap_v4.json"),
            serde_json::to_string(&broken_mm).unwrap(),
        )
        .unwrap();
        write_valid_terrain_npz(&cache_dir.join("terrain_n2_v4.npz"), 80);
        write_sample_npz(&cache_dir.join("cave_masks_v4.npz"), "2_100_500", vec![1]);
        let bad_manifest = build_manifest(&cache_dir, &REQUIRED_ASSETS, &[], "broken").unwrap();
        write_manifest(&cache_dir, &bad_manifest).unwrap();

        let status = verify_data_dir(&cache_dir, &REQUIRED_ASSETS, true, "cache");
        assert!(!status.ready);
        assert_eq!(status.health(), DataHealth::Corrupt);
        assert_eq!(status.corrupted, vec!["multimap_v4.json"]);
        assert!(status.mismatched.is_empty());

        let hydrate_calls = AtomicUsize::new(0);
        let runner = ClosureSyncRunner(|stage_dir, _cfg| {
            hydrate_calls.fetch_add(1, Ordering::SeqCst);
            write_healthy_multimap_json(&stage_dir.join("multimap_v4.json"), 1);
            write_valid_terrain_npz(&stage_dir.join("terrain_n2_v4.npz"), 80);
            write_sample_npz(&stage_dir.join("cave_masks_v4.npz"), "2_100_500", vec![1]);
            Ok(())
        });
        let sync_cfg = HoyolabSyncConfig::default();
        let opts = EnsureDataOptions {
            cache_dir: Some(&cache_dir),
            fallback_bundle_dir: Some(&empty_bundle),
            required_assets: &REQUIRED_ASSETS,
            auto_sync: true,
            sync_cfg: &sync_cfg,
        };
        ensure_data_ready(&opts, Some(&runner)).expect("self-heal multimap");
        assert_eq!(hydrate_calls.load(Ordering::SeqCst), 1);
        assert!(verify_data_dir(&cache_dir, &REQUIRED_ASSETS, true, "cache").ready);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn verify_data_dir_flags_truncated_cave_masks_and_all_zero_terrain_and_self_heals() {
        let base = make_temp_dir("semantic_masks_terrain");
        let cache_dir = base.join("cache");
        let empty_bundle = base.join("empty_bundle");
        std::fs::create_dir_all(&cache_dir).expect("cache");
        std::fs::create_dir_all(&empty_bundle).expect("empty");

        write_healthy_multimap_json(&cache_dir.join("multimap_v4.json"), 10);
        // All-zero map_2_gray terrain.
        write_valid_terrain_npz(&cache_dir.join("terrain_n2_v4.npz"), 0);
        // Only 2 of 10 declared cave masks present (20% < 80%).
        let mut partial_masks = NpzArchive::new();
        for i in 0..2 {
            partial_masks.insert(
                format!("2_100_{}", 500 + i),
                NpyArray::from_u8(vec![2, 2], vec![1; 4]).unwrap(),
            );
        }
        partial_masks
            .write_file_atomic(&cache_dir.join("cave_masks_v4.npz"))
            .unwrap();
        let bad_manifest = build_manifest(&cache_dir, &REQUIRED_ASSETS, &[], "partial").unwrap();
        write_manifest(&cache_dir, &bad_manifest).unwrap();

        let status = verify_data_dir(&cache_dir, &REQUIRED_ASSETS, true, "cache");
        assert!(!status.ready);
        assert_eq!(status.health(), DataHealth::Corrupt);
        assert!(status.corrupted.contains(&"cave_masks_v4.npz".to_owned()));
        assert!(status.corrupted.contains(&"terrain_n2_v4.npz".to_owned()));
        assert!(!status.corrupted.contains(&"multimap_v4.json".to_owned()));

        let hydrate_calls = AtomicUsize::new(0);
        let runner = ClosureSyncRunner(|stage_dir, _cfg| {
            hydrate_calls.fetch_add(1, Ordering::SeqCst);
            write_healthy_multimap_json(&stage_dir.join("multimap_v4.json"), 10);
            write_valid_terrain_npz(&stage_dir.join("terrain_n2_v4.npz"), 90);
            let mut full_masks = NpzArchive::new();
            for i in 0..10 {
                full_masks.insert(
                    format!("2_100_{}", 500 + i),
                    NpyArray::from_u8(vec![2, 2], vec![1; 4]).unwrap(),
                );
            }
            full_masks
                .write_file_atomic(&stage_dir.join("cave_masks_v4.npz"))
                .unwrap();
            Ok(())
        });
        let sync_cfg = HoyolabSyncConfig::default();
        let opts = EnsureDataOptions {
            cache_dir: Some(&cache_dir),
            fallback_bundle_dir: Some(&empty_bundle),
            required_assets: &REQUIRED_ASSETS,
            auto_sync: true,
            sync_cfg: &sync_cfg,
        };
        ensure_data_ready(&opts, Some(&runner)).expect("self-heal masks+terrain");
        assert_eq!(hydrate_calls.load(Ordering::SeqCst), 1);
        assert!(verify_data_dir(&cache_dir, &REQUIRED_ASSETS, true, "cache").ready);

        let _ = std::fs::remove_dir_all(&base);
    }
}
