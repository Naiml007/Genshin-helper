//! Live end-to-end verifier for `gh_net::marker_links::MarkerLinkStore`.
//!
//! Writes strictly to `scratch/marker_links_live_verify` (or an explicit CLI arg directory),
//! never touching `%LOCALAPPDATA%\GenshinHelper\cache`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gh_net::marker_links::{
    MARKER_LINKS_CACHE_FILE, MAX_LINK_LENGTH_W, MAX_MARKER_LINKS_CACHE_BYTES, MAX_TARGET_LINKS,
    MarkerLinkStore, TARGET_LINK_MATCH_RADIUS_W,
};
use serde_json::Value;

type PointGrid = HashMap<(i32, i32), Vec<(f64, f64)>>;

fn load_hoyolab_map2_grid(path: &Path) -> Option<PointGrid> {
    let raw = std::fs::read(path).ok()?;
    let val: Value = serde_json::from_slice(&raw).ok()?;
    let arr = val
        .get("data")
        .and_then(|d| d.get("point_list"))
        .or_else(|| val.get("point_list"))
        .and_then(Value::as_array)?;
    let cell = 16.0;
    let mut grid: PointGrid = HashMap::new();
    for pt in arr {
        let x = pt
            .get("x_pos")
            .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok()));
        let y = pt
            .get("y_pos")
            .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok()));
        if let (Some(x), Some(y)) = (x, y)
            && x.is_finite()
            && y.is_finite()
        {
            let key = ((x / cell).floor() as i32, (y / cell).floor() as i32);
            grid.entry(key).or_default().push((y, x));
        }
    }
    Some(grid)
}

fn nearest_dist(grid: &PointGrid, lat: f64, lng: f64) -> Option<f64> {
    let cell = 16.0;
    let gx = (lng / cell).floor() as i32;
    let gy = (lat / cell).floor() as i32;
    let mut best: Option<f64> = None;
    for dy in -1..=1 {
        for dx in -1..=1 {
            if let Some(bucket) = grid.get(&(gx + dx, gy + dy)) {
                for &(plat, plng) in bucket {
                    let d = (plat - lat).hypot(plng - lng);
                    best = Some(best.map_or(d, |b| b.min(d)));
                }
            }
        }
    }
    best
}

#[tokio::main]
async fn main() {
    let cache_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("scratch").join("marker_links_live_verify"));
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_file = cache_dir.join(MARKER_LINKS_CACHE_FILE);
    let _ = std::fs::remove_file(&cache_file);

    let t0 = Instant::now();
    let store = Arc::new(MarkerLinkStore::new_offline());
    store.refresh_in_background(cache_dir.clone()).await;
    let fetch_ms = t0.elapsed().as_millis();

    assert_eq!(
        store.generation(),
        1,
        "live refresh did not populate marker links (check stderr above)"
    );
    let meta = std::fs::symlink_metadata(&cache_file).expect("cache file missing after refresh");
    let file_bytes = meta.len() as usize;
    assert!(
        (10_000..=MAX_MARKER_LINKS_CACHE_BYTES).contains(&file_bytes),
        "unexpected cache size: {file_bytes} bytes"
    );

    let (md5, total_segs, per_map) = store.stats();
    assert!(total_segs > 0, "expected >0 projected marker-link segments");
    assert!(
        per_map.get(&2).copied().unwrap_or(0) > 0,
        "expected map 2 (Teyvat) segments, got {per_map:?}"
    );

    let reloaded = Arc::new(MarkerLinkStore::load_from_cache(&cache_dir));
    assert_eq!(reloaded.generation(), 1, "cache reload generation mismatch");
    let (md5_r, total_r, per_map_r) = reloaded.stats();
    assert_eq!(md5_r, md5);
    assert_eq!(total_r, total_segs);
    assert_eq!(per_map_r, per_map);

    let samples = reloaded.sample_segments(2, 50);
    assert!(!samples.is_empty(), "expected sample map 2 segments");
    let mut max_hits = 0usize;
    for seg in &samples {
        assert!(seg.from_lat.is_finite() && seg.from_lng.is_finite());
        assert!(seg.to_lat.is_finite() && seg.to_lng.is_finite());
        assert_ne!(seg.action, "EQUIVALENT");
        let len = (seg.to_lat - seg.from_lat).hypot(seg.to_lng - seg.from_lng);
        assert!(
            (1.0..=MAX_LINK_LENGTH_W).contains(&len),
            "segment length out of bounds: {len}"
        );
        let hits = reloaded.query_for_target(2, seg.from_lat, seg.from_lng);
        assert!(
            (1..=MAX_TARGET_LINKS).contains(&hits.len()),
            "query_for_target returned {} hits",
            hits.len()
        );
        max_hits = max_hits.max(hits.len());
    }

    let hoyo_path = cache_dir.join("crossmap_hoyo_pts_map2_v1.json");
    let alignment_report = if let Some(grid) = load_hoyolab_map2_grid(&hoyo_path) {
        let mut dists = Vec::new();
        let mut within = 0usize;
        for seg in &samples {
            for (lat, lng) in [(seg.from_lat, seg.from_lng), (seg.to_lat, seg.to_lng)] {
                if let Some(d) = nearest_dist(&grid, lat, lng) {
                    if d <= TARGET_LINK_MATCH_RADIUS_W {
                        within += 1;
                    }
                    dists.push(d);
                }
            }
        }
        dists.sort_by(f64::total_cmp);
        let med = dists.get(dists.len() / 2).copied().unwrap_or(f64::NAN);
        let total_pts = samples.len() * 2;
        format!("{within}/{total_pts} within {TARGET_LINK_MATCH_RADIUS_W}w (median={med:.2}w)")
    } else {
        "crossmap_hoyo_pts_map2_v1.json not present".to_owned()
    };

    let t1 = Instant::now();
    reloaded.refresh_in_background(cache_dir.clone()).await;
    let second_call_ms = t1.elapsed().as_millis();
    assert_eq!(
        reloaded.generation(),
        1,
        "second refresh should short-circuit on TTL/MD5"
    );

    println!("marker_links live verify: OK");
    println!("  md5={md5} | file_bytes={file_bytes} | fetch_ms={fetch_ms} | second_call_ms={second_call_ms}");
    println!("  total_segments={total_segs} | per_map={per_map:?}");
    println!("  sample_query_max_hits={max_hits} | hoyolab_endpoint_match={alignment_report}");
}
