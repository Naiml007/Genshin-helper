//! On-demand community route catalog & downloader (`HoYoLAB` recommended routes +
//! `babalae/bettergi-scripts-list` pathing packs).
//!
//! Zero static routes are bundled in the repository or release artifacts. Every catalog query
//! and pack download runs strictly when requested by the user from a trusted extension page,
//! enforces an explicit HTTPS host/path allowlist across redirects, reads bounded payloads,
//! and caches normalized `.ghroute.json` documents for 6 hours under `<cache_dir>/community_routes/`.

use crate::hoyo_pts_stream::{RawHoyoPoint, StreamedHoyoPoints};
use crate::pin_guide::{
    HoYoLABLabelCatalog, allowlisted_icon_url, hoyolab_lang_tag, short_lang, walk_label_icons,
    walk_label_tree,
};
use crate::route_search_aliases::{match_character_query, score_character_material_match};
use gh_core::atomic_io::{
    create_dir_all_no_reparse, ensure_no_reparse_in_path, is_reparse_or_symlink,
    open_file_no_follow_read, read_bytes_no_follow_bounded, write_bytes_atomic, write_json_atomic,
};
use gh_core::multimap::MultimapDb;
use gh_core::route_doc::{
    BetterGiRouteAdapter, BuildRouteFromPinsOptions, GhRouteJsonAdapter, HoYoLabRouteAdapter,
    MAX_ROUTE_NODES, RouteAdapter, RouteDocument, RoutePinInput, RouteStopKind,
    build_route_doc_from_pins, fold_latin_diacritics_to_ascii, merge_route_documents,
    parse_hoyolab_route_share_url,
};
use gh_core::{CoreError, CoreResult};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONNECTION, CONTENT_TYPE, HeaderMap, HeaderValue, ORIGIN, REFERER,
    USER_AGENT,
};
use reqwest::{Url, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_HOYOLAB_GUIDE_POINTS_BYTES: usize = 64 * 1024 * 1024;
const HOYOLAB_GUIDE_CACHE_TTL_SECS: u64 = 12 * 3600;
const GUIDE_GRID_CELL_M: f64 = 40.0;
const MAX_GUIDE_INDEX_CACHE_MAPS: usize = 2;
const MAX_DISK_CACHE_BYTES: usize = 32 * 1024 * 1024;
const HOYOLAB_LABEL_ARTIFACT: i32 = 114;
const HOYOLAB_PARENT_SPECIALTIES: i32 = 10;
const HOYOLAB_PARENT_ORES: i32 = 11;
const HOYOLAB_PARENT_ENEMIES: i32 = 50;
const HOYOLAB_PARENT_EXPERIENCE: i32 = 51;
const HOYOLAB_PARENT_MATERIALS: i32 = 60;

const CACHE_SUBDIR: &str = "community_routes";
const CACHE_TTL_SECS: u64 = 6 * 3600;
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_TREE_JSON_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_BGI_FILES: usize = 250;
const HARD_MAX_BGI_FILES: usize = 250;
const PARALLEL_DOWNLOAD_THREADS: usize = 6;
const DEFAULT_CATALOG_PAGE_LIMIT: usize = 60;
const MAX_CATALOG_PAGE_LIMIT: usize = 240;
const OCULI_SURFACE_BUCKET_SIZE: usize = 24;
const MAX_JOB_ID_BYTES: usize = 128;
const MAX_JOB_TITLE_BYTES: usize = 256;
const MAX_PROGRESS_REGISTRY_ENTRIES: usize = 64;

const ALLOWED_BGI_JS_PREFIXES: &[&str] = &[
    "repo/js/AutoArtifacts_A_B_Extra/assets/",
    "repo/js/AAA-Artifacts-Bulk-Supply/assets/ArtifactsPath/",
    "repo/js/AutoHoeingOneDragon/pathing/",
    "repo/js/AbundantOre/assets/矿物/",
    "repo/js/AutoWoodcutting-Pathing/assets/AutoPath/",
    "repo/js/AutoFishingTeyvat/assets/pathing/",
    "repo/js/LinneaMining/paths/",
];

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

struct ProgressFinishGuard<'a> {
    registry: Option<&'a DownloadProgressRegistry>,
    job_id: String,
    title: String,
    done: usize,
    total: usize,
    finished: bool,
    error: Option<String>,
}

impl Drop for ProgressFinishGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        update_download_progress(
            self.registry,
            CommunityDownloadProgress {
                job_id: self.job_id.clone(),
                title: self.title.clone(),
                done: self.done,
                total: self.total,
                phase: "error".to_owned(),
                finished: true,
                error: Some(
                    self.error
                        .take()
                        .unwrap_or_else(|| "Download aborted early".to_owned()),
                ),
            },
        );
    }
}
const COMMUNITY_UA: &str = "Genshin-Helper/5.9 (Community-Routes)";

const PROD_HOYOLAB_API_BASE: &str = "https://sg-public-api.hoyolab.com/common/map_user/ys_obc";
const PROD_HOYOLAB_STATIC_BASE: &str =
    "https://sg-public-api-static.hoyolab.com/common/map_user/ys_obc";
const PROD_GITHUB_API_BASE: &str = "https://api.github.com/repos/babalae/bettergi-scripts-list";
const PROD_GITHUB_RAW_BASE: &str = "https://raw.githubusercontent.com/babalae/bettergi-scripts-list/main";
const PROD_GITHUB_WEB_BASE: &str = "https://github.com/babalae/bettergi-scripts-list/tree/main";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityRoutePack {
    pub pack_id: String,
    pub source: String,
    pub category: String,
    pub title: String,
    pub subtitle: String,
    pub author: String,
    pub map_id: i32,
    pub section_hint: usize,
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_url: Option<String>,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub orig_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lang_badge: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web_url: String,
    #[serde(default)]
    pub has_branches: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityPackSegment {
    pub rel_path: String,
    pub label: String,
    pub spot_count_hint: usize,
    pub is_recovery: bool,
    pub default_selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityPackBranch {
    pub branch_id: String,
    pub label: String,
    pub default_selected: bool,
    pub segment_count: usize,
    pub segments: Vec<CommunityPackSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityPackPreview {
    pub pack_id: String,
    pub source: String,
    pub title: String,
    pub map_id: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web_url: String,
    pub total_segments: usize,
    pub default_selected_count: usize,
    pub branches: Vec<CommunityPackBranch>,
}

#[derive(Debug, Clone, Default)]
pub struct CommunityPreviewRequest {
    pub source: String,
    pub pack_id: String,
    pub map_id: Option<i32>,
    pub lang: String,
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CommunityDownloadProgress {
    pub job_id: String,
    pub title: String,
    pub done: usize,
    pub total: usize,
    pub phase: String,
    pub finished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub type DownloadProgressRegistry = Arc<Mutex<HashMap<String, CommunityDownloadProgress>>>;

#[derive(Debug, Clone, PartialEq)]
pub struct CommunityDownloadOutcome {
    pub doc: RouteDocument,
    pub downloaded_files: usize,
    pub total_selected_files: usize,
    pub truncated_files: usize,
    pub total_pins_before_exclude: usize,
    pub excluded_pin_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityCatalogResponse {
    pub packs: Vec<CommunityRoutePack>,
    #[serde(default)]
    pub total_count: usize,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hoyolab_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CommunityCatalogRequest {
    pub source: String,
    pub category: String,
    pub map_id: Option<i32>,
    pub lang: String,
    pub query: String,
    pub refresh: bool,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CommunityDownloadRequest {
    pub source: String,
    pub pack_id: String,
    pub map_id: Option<i32>,
    pub lang: String,
    pub title_override: Option<String>,
    pub share_url: Option<String>,
    pub max_files: usize,
    pub refresh: bool,
    pub selected_paths: Vec<String>,
    pub job_id: Option<String>,
    pub exclude_pin_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
struct CommunityEndpoints {
    hoyolab_api_base: String,
    hoyolab_static_base: String,
    github_api_base: String,
    github_raw_base: String,
    github_web_base: String,
    allow_loopback: bool,
}

impl Default for CommunityEndpoints {
    fn default() -> Self {
        Self {
            hoyolab_api_base: PROD_HOYOLAB_API_BASE.to_owned(),
            hoyolab_static_base: PROD_HOYOLAB_STATIC_BASE.to_owned(),
            github_api_base: PROD_GITHUB_API_BASE.to_owned(),
            github_raw_base: PROD_GITHUB_RAW_BASE.to_owned(),
            github_web_base: PROD_GITHUB_WEB_BASE.to_owned(),
            allow_loopback: false,
        }
    }
}

struct CuratedBgiPackSpec {
    pack_id: &'static str,
    category: &'static str,
    title: &'static str,
    subtitle: &'static str,
    author: &'static str,
    map_id: i32,
    repo_prefix: &'static str,
}

const CURATED_BGI_PACKS: &[CuratedBgiPackSpec] = &[
    CuratedBgiPackSpec {
        pack_id: "bgi_artifacts_a",
        category: "artifacts",
        title: "Artifact Investigation Line A (Yang-z)",
        subtitle: "Daily Artifact Fodder 12h/24h Route A (Teyvat)",
        author: "Yang-z",
        map_id: 2,
        repo_prefix: "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_artifacts_b",
        category: "artifacts",
        title: "Artifact Investigation Line B (Yang-z)",
        subtitle: "Daily Artifact Fodder Route B (Teyvat)",
        author: "Yang-z",
        map_id: 2,
        repo_prefix: "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮B线@Yang-z/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_artifacts_extra",
        category: "artifacts",
        title: "Artifact Investigation Extra Spots (Yang-z)",
        subtitle: "Bonus Artifact Investigation Segments (Teyvat)",
        author: "Yang-z",
        map_id: 2,
        repo_prefix: "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮额外@Yang-z/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_mora_elite400",
        category: "mora",
        title: "Mora / Elite 400 Farming Pack",
        subtitle: "High-density 600/200 Mora Elite Boss segments",
        author: "BetterGI Community",
        map_id: 2,
        repo_prefix: "repo/pathing/锄地专区/精英400@汐/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_mora_mob2000",
        category: "mora",
        title: "Mora / Overworld 2000 Mob Cap Pack",
        subtitle: "Dense overworld mob-cap Mora farming pathing",
        author: "BetterGI Community",
        map_id: 2,
        repo_prefix: "repo/pathing/锄地专区/小怪2000@mno/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_mora_nodkrai",
        category: "mora",
        title: "Nod-Krai Mora Mob Farming Pack",
        subtitle: "Nod-Krai (Map 40) Mora mob routes",
        author: "BetterGI Community",
        map_id: 40,
        repo_prefix: "repo/pathing/锄地专区/挪德卡莱锄地小怪/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_artifacts_aaa",
        category: "artifacts",
        title: "AAA Artifact Investigation Pack (98-Spot Lines)",
        subtitle: "Multi-line 12h/24h Artifact Fodder (Line 1/2, Express, Extra)",
        author: "AAA Bulk Supply",
        map_id: 2,
        repo_prefix: "repo/js/AAA-Artifacts-Bulk-Supply/assets/ArtifactsPath/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_mora_onedragon",
        category: "mora",
        title: "One-Dragon Mora / Elite Farming Pack",
        subtitle: "Complete daily Mora & Elite lines (Legend, Xi, Mo variants)",
        author: "AutoHoeingOneDragon",
        map_id: 2,
        repo_prefix: "repo/js/AutoHoeingOneDragon/pathing/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_minerals_abundant",
        category: "minerals",
        title: "Abundant Ore Mining Pack (All Regions)",
        subtitle: "Crystal, Amethyst, Condessence & Rainbowdrop ore routes",
        author: "AbundantOre",
        map_id: 2,
        repo_prefix: "repo/js/AbundantOre/assets/矿物/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_minerals_linnea",
        category: "minerals",
        title: "Linnea Ore Mining Pack (Natlan & Nod-Krai)",
        subtitle: "Fast Natlan & Nod-Krai ore routes",
        author: "LinneaMining",
        map_id: 40,
        repo_prefix: "repo/js/LinneaMining/paths/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_wood_teyvat",
        category: "other",
        title: "Teyvat Woodcutting Routes",
        subtitle: "Grouped wood farming routes for Serenitea Pot across all regions",
        author: "AutoWoodcutting",
        map_id: 2,
        repo_prefix: "repo/js/AutoWoodcutting-Pathing/assets/AutoPath/",
    },
    CuratedBgiPackSpec {
        pack_id: "bgi_fishing_teyvat",
        category: "other",
        title: "Teyvat Fishing Spots Pack",
        subtitle: "Approach pathing to fishing spots across Teyvat",
        author: "AutoFishingTeyvat",
        map_id: 2,
        repo_prefix: "repo/js/AutoFishingTeyvat/assets/pathing/",
    },
];

struct OculiPackSpec {
    pack_id: &'static str,
    map_id: i32,
    label_ids: &'static [i32],
    primary_label_id: i32,
    approx_count: usize,
    title_vi: &'static str,
    title_en: &'static str,
    title_ja: &'static str,
    title_ru: &'static str,
    title_zh: &'static str,
    sub_vi: &'static str,
    sub_en: &'static str,
    sub_ja: &'static str,
    sub_ru: &'static str,
    sub_zh: &'static str,
    search_aliases: &'static str,
}

impl OculiPackSpec {
    fn localized_title(&self, short: &str) -> &'static str {
        match short {
            "vi" => self.title_vi,
            "ja" => self.title_ja,
            "ru" => self.title_ru,
            "zh-hans" => self.title_zh,
            _ => self.title_en,
        }
    }

    fn localized_subtitle(&self, short: &str) -> &'static str {
        match short {
            "vi" => self.sub_vi,
            "ja" => self.sub_ja,
            "ru" => self.sub_ru,
            "zh-hans" => self.sub_zh,
            _ => self.sub_en,
        }
    }
}

const OCULI_PACKS: &[OculiPackSpec] = &[
    OculiPackSpec {
        pack_id: "oculi_anemoculus",
        map_id: 2,
        label_ids: &[5],
        primary_label_id: 5,
        approx_count: 66,
        title_vi: "Phong Thần Đồng (Mondstadt)",
        title_en: "Anemoculus (Mondstadt)",
        title_ja: "風神の瞳 (モンド)",
        title_ru: "Анемокул (Мондштадт)",
        title_zh: "风神瞳（蒙德）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 66 điểm (hỗ trợ bỏ qua điểm đã đánh dấu)",
        sub_en: "Auto TP-clustered TSP route · 66 pins (supports skipping marked HoYoLAB pins)",
        sub_ja: "ワープ別TSPルート · 66ヶ所 (HoYoLABチェック済み除外対応)",
        sub_ru: "TSP-маршрут от телепортов · 66 точек (пропуск отмеченных HoYoLAB)",
        sub_zh: "按传送点规划的 TSP 路线 · 66 个点位（可跳过 HoYoLAB 已标记）",
        search_aliases: "anemoculus phong than dong mondstadt 風神の瞳 ふうじんのひとみ анемокул",
    },
    OculiPackSpec {
        pack_id: "oculi_geoculus",
        map_id: 2,
        label_ids: &[6],
        primary_label_id: 6,
        approx_count: 131,
        title_vi: "Nham Thần Đồng (Liyue)",
        title_en: "Geoculus (Liyue)",
        title_ja: "岩神の瞳 (璃月)",
        title_ru: "Геокул (Ли Юэ)",
        title_zh: "岩神瞳（璃月）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 131 điểm (hỗ trợ bỏ qua điểm đã đánh dấu)",
        sub_en: "Auto TP-clustered TSP route · 131 pins (supports skipping marked HoYoLAB pins)",
        sub_ja: "ワープ別TSPルート · 131ヶ所 (HoYoLABチェック済み除外対応)",
        sub_ru: "TSP-маршрут от телепортов · 131 точка (пропуск отмеченных HoYoLAB)",
        sub_zh: "按传送点规划的 TSP 路线 · 131 个点位（可跳过 HoYoLAB 已标记）",
        search_aliases: "geoculus nham than dong liyue 岩神の瞳 いわしんのひとみ геокул",
    },
    OculiPackSpec {
        pack_id: "oculi_electroculus",
        map_id: 2,
        label_ids: &[194],
        primary_label_id: 194,
        approx_count: 181,
        title_vi: "Lôi Thần Đồng (Inazuma)",
        title_en: "Electroculus (Inazuma)",
        title_ja: "雷神の瞳 (稲妻)",
        title_ru: "Электрокул (Инадзума)",
        title_zh: "雷神瞳（稻妻）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 181 điểm (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Auto TP-clustered TSP route · 181 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 181ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 181 точка (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 181 个点位（地表与地下分开）",
        search_aliases: "electroculus loi than dong inazuma 雷神の瞳 らいじんのひとみ электрокул",
    },
    OculiPackSpec {
        pack_id: "oculi_dendroculus",
        map_id: 2,
        label_ids: &[403],
        primary_label_id: 403,
        approx_count: 271,
        title_vi: "Thảo Thần Đồng (Sumeru)",
        title_en: "Dendroculus (Sumeru)",
        title_ja: "草神の瞳 (スメール)",
        title_ru: "Дендрокул (Сумеру)",
        title_zh: "草神瞳（须弥）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 271 điểm (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Auto TP-clustered TSP route · 271 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 271ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 271 точка (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 271 个点位（地表与地下分开）",
        search_aliases: "dendroculus thao than dong sumeru 草神の瞳 そうしんのひとみ дендрокул",
    },
    OculiPackSpec {
        pack_id: "oculi_hydroculus_teyvat",
        map_id: 2,
        label_ids: &[508],
        primary_label_id: 508,
        approx_count: 225,
        title_vi: "Thủy Thần Đồng (Fontaine)",
        title_en: "Hydroculus (Fontaine)",
        title_ja: "水神の瞳 (フォンテーヌ)",
        title_ru: "Гидрокул (Фонтейн)",
        title_zh: "水神瞳（枫丹）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 225 điểm (tách riêng Mặt đất & Dưới nước/Hang)",
        sub_en: "Auto TP-clustered TSP route · 225 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 225ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 225 точек (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 225 个点位（地表与地下分开）",
        search_aliases: "hydroculus thuy than dong fontaine 水神の瞳 すいしんのひとみ гидрокул",
    },
    OculiPackSpec {
        pack_id: "oculi_hydroculus_bygone",
        map_id: 34,
        label_ids: &[508],
        primary_label_id: 508,
        approx_count: 46,
        title_vi: "Thủy Thần Đồng (Biển Kỷ Nguyên Cũ)",
        title_en: "Hydroculus (Sea of Bygone Eras)",
        title_ja: "水神の瞳 (往日の海)",
        title_ru: "Гидрокул (Море древности)",
        title_zh: "水神瞳（旧日之海）",
        sub_vi: "Bản đồ 34 · 46 điểm Thủy Thần Đồng (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Map 34 · 46 Hydroculus pins (Surface & Underground split)",
        sub_ja: "マップ34 · 水神の瞳 46ヶ所 (地上・地下分離対応)",
        sub_ru: "Карта 34 · 46 гидрокулов (поверхность и подземелье)",
        sub_zh: "地图 34 · 46 个水神瞳（地表与地下分开）",
        search_aliases: "hydroculus thuy than dong bygone sea of bygone eras bien ky nguyen cu 往日の海 旧日之海 море древности",
    },
    OculiPackSpec {
        pack_id: "oculi_pyroculus_teyvat",
        map_id: 2,
        label_ids: &[626],
        primary_label_id: 626,
        approx_count: 249,
        title_vi: "Hỏa Thần Đồng (Natlan)",
        title_en: "Pyroculus (Natlan)",
        title_ja: "炎神の瞳 (ナタ)",
        title_ru: "Пирокул (Натлан)",
        title_zh: "火神瞳（纳塔）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 249 điểm (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Auto TP-clustered TSP route · 249 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 249ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 249 точек (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 249 个点位（地表与地下分开）",
        search_aliases: "pyroculus hoa than dong natlan 炎神の瞳 えんしんのひとみ пирокул",
    },
    OculiPackSpec {
        pack_id: "oculi_pyroculus_mountain",
        map_id: 36,
        label_ids: &[626],
        primary_label_id: 626,
        approx_count: 22,
        title_vi: "Hỏa Thần Đồng (Núi Thánh Cổ)",
        title_en: "Pyroculus (Ancient Sacred Mountain)",
        title_ja: "炎神の瞳 (古の聖山)",
        title_ru: "Пирокул (Древняя Священная гора)",
        title_zh: "火神瞳（远古圣山）",
        sub_vi: "Bản đồ 36 · 22 điểm Hỏa Thần Đồng (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Map 36 · 22 Pyroculus pins (Surface & Underground split)",
        sub_ja: "マップ36 · 炎神の瞳 22ヶ所 (地上・地下分離対応)",
        sub_ru: "Карта 36 · 22 пирокула (поверхность и подземелье)",
        sub_zh: "地图 36 · 22 个火神瞳（地表与地下分开）",
        search_aliases: "pyroculus hoa than dong mountain ancient sacred nui thanh co 古の聖山 远古圣山 священная гора",
    },
    OculiPackSpec {
        pack_id: "oculi_lunoculus_teyvat",
        map_id: 2,
        label_ids: &[694],
        primary_label_id: 694,
        approx_count: 197,
        title_vi: "Nguyệt Thần Đồng (Teyvat)",
        title_en: "Lunoculus (Teyvat)",
        title_ja: "月神の瞳 (テイワット)",
        title_ru: "Лунокул (Тейват)",
        title_zh: "月神瞳（提瓦特）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 197 điểm (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Auto TP-clustered TSP route · 197 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 197ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 197 точек (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 197 个点位（地表与地下分开）",
        search_aliases: "lunoculus nguyet than dong nod krai 月神の瞳 げっしんのひとみ лунокул",
    },
    OculiPackSpec {
        pack_id: "oculi_lunoculus_nodkrai",
        map_id: 40,
        label_ids: &[694],
        primary_label_id: 694,
        approx_count: 74,
        title_vi: "Nguyệt Thần Đồng (Nod-Krai)",
        title_en: "Lunoculus (Nod-Krai)",
        title_ja: "月神の瞳 (ナド・クライ)",
        title_ru: "Лунокул (Нод-Край)",
        title_zh: "月神瞳（挪德卡莱）",
        sub_vi: "Bản đồ 40 · 74 điểm Nguyệt Thần Đồng (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Map 40 · 74 Lunoculus pins (Surface & Underground split)",
        sub_ja: "マップ40 · 月神の瞳 74ヶ所 (地上・地下分離対応)",
        sub_ru: "Карта 40 · 74 лунокула (поверхность и подземелье)",
        sub_zh: "地图 40 · 74 个月神瞳（地表与地下分开）",
        search_aliases: "lunoculus nguyet than dong nod krai nod-krai ナド クライ нод край лунокул",
    },
    OculiPackSpec {
        pack_id: "oculi_cryoculus",
        map_id: 2,
        label_ids: &[833],
        primary_label_id: 833,
        approx_count: 230,
        title_vi: "Băng Thần Đồng (Snezhnaya)",
        title_en: "Cryoculus (Snezhnaya)",
        title_ja: "氷神の瞳 (スネージナヤ)",
        title_ru: "Криокул (Снежная)",
        title_zh: "冰神瞳（至冬）",
        sub_vi: "Tuyến TSP tự gom theo Điểm Dịch Chuyển · 230 điểm (tách riêng Mặt đất & Hang ngầm)",
        sub_en: "Auto TP-clustered TSP route · 230 pins (Surface & Underground split)",
        sub_ja: "ワープ別TSPルート · 230ヶ所 (地上・地下分離対応)",
        sub_ru: "TSP-маршрут от телепортов · 230 точек (поверхность и подземелье)",
        sub_zh: "按传送点规划的 TSP 路线 · 230 个点位（地表与地下分开）",
        search_aliases: "cryoculus bang than dong snezhnaya 氷神の瞳 ひょうしんのひとみ криокул снежная",
    },
    OculiPackSpec {
        pack_id: "oculi_crimson_agate",
        map_id: 2,
        label_ids: &[141],
        primary_label_id: 141,
        approx_count: 80,
        title_vi: "Mã Não Đỏ Thẫm (Long Tích Tuyết Sơn)",
        title_en: "Crimson Agate (Dragonspine)",
        title_ja: "緋紅玉髄 (ドラゴンスパイン)",
        title_ru: "Багровый агат (Драконий хребет)",
        title_zh: "绯红玉髓（龙脊雪山）",
        sub_vi: "Vật phẩm hiến tế Cây Chịu Lạnh · 80 điểm tại Long Tích Tuyết Sơn",
        sub_en: "Frostbearing Tree offering · 80 Dragonspine pins",
        sub_ja: "冬忍びの樹奉納アイテム · 80ヶ所 (ドラゴンスパイン)",
        sub_ru: "Дерево вечной мерзлоты · 80 точек (Драконий хребет)",
        sub_zh: "忍冬之树供奉物 · 80 个点位（龙脊雪山）",
        search_aliases: "crimson agate ma nao do tham dragonspine tuyet son 緋紅玉髄 绯红玉髓 багровый агат",
    },
    OculiPackSpec {
        pack_id: "oculi_lumenspar",
        map_id: 9,
        label_ids: &[357],
        primary_label_id: 357,
        approx_count: 83,
        title_vi: "Lưu Minh Tinh Thạch (Vực Đá Sâu Ngầm)",
        title_en: "Lumenspar (Chasm Underground)",
        title_ja: "流明晶石 (層岩巨淵・地下)",
        title_ru: "Светоносный кристалл (Разлом)",
        title_zh: "流明晶石（层岩巨渊·地下）",
        sub_vi: "Bản đồ 9 · 83 điểm tại Khu Mỏ Ngầm Vực Đá Sâu",
        sub_en: "Map 9 · 83 pins in The Chasm: Underground Mines",
        sub_ja: "マップ9 · 層岩巨淵地下 83ヶ所",
        sub_ru: "Карта 9 · 83 точки в подземных шахтах Разлома",
        sub_zh: "地图 9 · 层岩巨渊·地下矿区 83 个点位",
        search_aliases: "lumenspar luu minh tinh thach chasm vuc da sau 流明晶石 светоносный кристалл",
    },
    OculiPackSpec {
        pack_id: "oculi_spirit_carp",
        map_id: 2,
        label_ids: &[554],
        primary_label_id: 554,
        approx_count: 50,
        title_vi: "Cá Chép Thương Linh (Trầm Ngọc Cốc)",
        title_en: "Spirit Carp (Chenyu Vale)",
        title_ja: "蒼霊の鯉 (沈玉の谷)",
        title_ru: "Духовный карп (Долина Чэньюй)",
        title_zh: "苍灵鲤（沉玉谷）",
        sub_vi: "Vật phẩm hiến tế Cẩm Lạc Đình · 50 điểm tại Trầm Ngọc Cốc",
        sub_en: "Rainjade Oblation offering · 50 Chenyu Vale pins",
        sub_ja: "祀瓏奉納アイテム · 50ヶ所 (沈玉の谷)",
        sub_ru: "Подношение Заветному нефриту · 50 точек (Долина Чэньюй)",
        sub_zh: "锦落庭供奉物 · 沉玉谷 50 个点位",
        search_aliases: "spirit carp ca chep thuong linh chenyu tram ngoc coc 蒼霊の鯉 苍灵鲤 духовный карп",
    },
    OculiPackSpec {
        pack_id: "oculi_plume_light",
        map_id: 2,
        label_ids: &[470],
        primary_label_id: 470,
        approx_count: 36,
        title_vi: "Tịnh Quang Vũ (Sa Mạc Sumeru)",
        title_en: "Plume of Purifying Light (Sumeru)",
        title_ja: "浄光の羽根 (スメール砂漠)",
        title_ru: "Перо очищающего света (Сумеру)",
        title_zh: "净光翎（须弥沙漠）",
        sub_vi: "Vật phẩm hiến tế Ao Amrita · 36 điểm tại sa mạc Sumeru",
        sub_en: "Amrita Pool offering · 36 Sumeru desert pins",
        sub_ja: "甘露の池奉納アイテム · 36ヶ所 (スメール砂漠)",
        sub_ru: "Озеро Амриты · 36 точек (пустыня Сумеру)",
        sub_zh: "甘露池供奉物 · 须弥沙漠 36 个点位",
        search_aliases: "plume of purifying light tinh quang vu amrita sumeru 浄光の羽根 净光翎 перо очищающего света",
    },
    OculiPackSpec {
        pack_id: "oculi_key_sigils",
        map_id: 7,
        label_ids: &[320, 325, 326, 327, 328],
        primary_label_id: 320,
        approx_count: 59,
        title_vi: "Ấn Khóa I–V (Enkanomiya)",
        title_en: "Key Sigils I–V (Enkanomiya)",
        title_ja: "鍵紋 I–V (淵下宮)",
        title_ru: "Знаки-ключи I–V (Энканомия)",
        title_zh: "键纹 I–V（渊下宫）",
        sub_vi: "Bản đồ 7 · 59 điểm Ấn Khóa (gộp cả 5 loại I–V)",
        sub_en: "Map 7 · 59 Key Sigil pins (types I–V combined)",
        sub_ja: "マップ7 · 鍵紋 I〜V 合計59ヶ所",
        sub_ru: "Карта 7 · 59 знаков-ключей (типы I–V)",
        sub_zh: "地图 7 · 59 个键纹（I–V 合计）",
        search_aliases: "key sigil an khoa enkanomiya 鍵紋 键纹 знаки ключи энканомия",
    },
];

/// Verifies every community fetch and redirect target stays inside allowed HTTPS origins/prefixes.
pub fn is_allowed_community_url(raw_url: &str, allow_loopback: bool) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.contains('\\') {
        return false;
    }
    let Ok(url) = Url::parse(trimmed) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let path = url.path();
    if path.contains("..") {
        return false;
    }

    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };

    if allow_loopback && cfg!(test) {
        let is_lb = host == "127.0.0.1"
            || host == "::1"
            || host == "[::1]"
            || host == "localhost";
        if is_lb && (url.scheme() == "http" || url.scheme() == "https") {
            return true;
        }
    }

    if url.scheme() != "https" || url.port().is_some() {
        return false;
    }

    match host.as_str() {
        "sg-public-api.hoyolab.com" | "sg-public-api-static.hoyolab.com" => {
            path.starts_with("/common/map_user/ys_obc/")
        }
        "api.github.com" => {
            path.starts_with("/repos/babalae/bettergi-scripts-list/git/trees/")
                || path.starts_with("/repos/babalae/bettergi-scripts-list/contents/")
        }
        "raw.githubusercontent.com" => {
            path.starts_with("/babalae/bettergi-scripts-list/main/")
        }
        _ => false,
    }
}

pub fn normalize_hoyolab_lang(lang: &str) -> &'static str {
    let low = lang.trim().to_ascii_lowercase();
    if low.starts_with("vi") {
        "vi-vn"
    } else if low.starts_with("ja") {
        "ja-jp"
    } else if low.starts_with("ru") || low.starts_with("russian") {
        "ru-ru"
    } else if ["zh-tw", "zh_tw", "zh-hk", "zh_hk", "zh-hant", "zh_hant", "cht"].iter().any(|p| low.starts_with(p)) {
        "zh-tw"
    } else if low.starts_with("zh") {
        "zh-cn"
    } else if low.starts_with("ko") {
        "ko-kr"
    } else {
        "en-us"
    }
}

fn strip_lang_from_query(query: &str) -> String {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or(pair).trim();
            !key.eq_ignore_ascii_case("lang")
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Removes HoYoLAB's forced `&lang=zh-cn` override from recommend-path share URLs so opening a
/// community link never switches the user's interactive map UI language.
/// Returns empty string for any URL outside exact `https://act.hoyolab.com/`.
fn sanitize_hoyolab_route_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if !gh_core::route_doc::is_strict_hoyolab_web_url(trimmed) {
        return String::new();
    }
    let (before_hash, hash_part) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let clean_before = match before_hash.split_once('?') {
        Some((base, q)) => {
            let sq = strip_lang_from_query(q);
            if sq.is_empty() {
                base.to_owned()
            } else {
                format!("{base}?{sq}")
            }
        }
        None => before_hash.to_owned(),
    };
    let Some(frag) = hash_part else {
        return clean_before;
    };
    let clean_frag = match frag.split_once('?') {
        Some((f_path, fq)) => {
            let sfq = strip_lang_from_query(fq);
            if sfq.is_empty() {
                f_path.to_owned()
            } else {
                format!("{f_path}?{sfq}")
            }
        }
        None => frag.to_owned(),
    };
    format!("{clean_before}#{clean_frag}")
}

/// Percent-encodes UTF-8 repo paths segment-by-segment while preserving `/`.
pub fn encode_repo_url_path(rel_path: &str) -> String {
    let mut out = String::with_capacity(rel_path.len() * 2);
    for (idx, seg) in rel_path.trim_start_matches('/').split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        for &b in seg.as_bytes() {
            let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'@');
            if safe {
                out.push(char::from(b));
            } else {
                out.push('%');
                let hi = (b >> 4) & 0x0F;
                let lo = b & 0x0F;
                out.push(char::from(if hi < 10 { b'0' + hi } else { b'A' + (hi - 10) }));
                out.push(char::from(if lo < 10 { b'0' + lo } else { b'A' + (lo - 10) }));
            }
        }
    }
    out
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn build_blocking_client(allow_loopback: bool) -> CoreResult<reqwest::blocking::Client> {
    let policy = redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("too many redirects");
        }
        if is_allowed_community_url(attempt.url().as_str(), allow_loopback) {
            attempt.follow()
        } else {
            attempt.error("redirect target blocked by community route URL allowlist")
        }
    });
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .redirect(policy);
    if allow_loopback && cfg!(test) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| CoreError::Sync(format!("Failed to initialize HTTP client: {e}")))
}

fn read_limited_bytes(resp: reqwest::blocking::Response, limit: usize) -> CoreResult<Vec<u8>> {
    if !resp.status().is_success() {
        return Err(CoreError::Sync(format!(
            "Upstream HTTP {}",
            resp.status().as_u16()
        )));
    }
    let content_encoding = crate::http_encoding::extract_content_encoding(resp.headers());
    if let Some(cl) = resp.content_length()
        && cl > limit as u64
    {
        return Err(CoreError::Sync(format!(
            "Upstream payload too large ({cl} > {limit} bytes)"
        )));
    }
    let mut buf = Vec::new();
    let mut limited = resp.take((limit + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| CoreError::Sync(format!("Failed to read HTTP body: {e}")))?;
    if buf.len() > limit {
        return Err(CoreError::Sync(format!(
            "Upstream payload exceeds cap ({limit} bytes)"
        )));
    }
    crate::http_encoding::decode_response_body_bounded(
        buf,
        content_encoding.as_deref(),
        limit,
        "Upstream",
    )
}

fn hoyolab_headers(json_body: bool) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(USER_AGENT, HeaderValue::from_static(COMMUNITY_UA));
    h.insert(ORIGIN, HeaderValue::from_static("https://act.hoyolab.com"));
    h.insert(REFERER, HeaderValue::from_static("https://act.hoyolab.com/"));
    h.insert(
        "x-rpc-map_version",
        HeaderValue::from_static("4.5"),
    );
    h.insert(ACCEPT, HeaderValue::from_static("application/json"));
    h.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    if json_body {
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    h
}

fn http_get_json(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: HeaderMap,
    max_bytes: usize,
    allow_loopback: bool,
) -> CoreResult<Value> {
    if !is_allowed_community_url(url, allow_loopback) {
        return Err(CoreError::InvalidArgument(format!(
            "Blocked URL outside community allowlist: {url}"
        )));
    }
    let resp = client
        .get(url)
        .headers(headers)
        .send()
        .map_err(|e| CoreError::Sync(format!("Request failed: {e}")))?;
    let bytes = read_limited_bytes(resp, max_bytes)?;
    serde_json::from_slice(&bytes).map_err(CoreError::Json)
}

fn http_post_json(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: HeaderMap,
    body: &Value,
    max_bytes: usize,
    allow_loopback: bool,
) -> CoreResult<Value> {
    if !is_allowed_community_url(url, allow_loopback) {
        return Err(CoreError::InvalidArgument(format!(
            "Blocked URL outside community allowlist: {url}"
        )));
    }
    let resp = client
        .post(url)
        .headers(headers)
        .json(body)
        .send()
        .map_err(|e| CoreError::Sync(format!("Request failed: {e}")))?;
    let bytes = read_limited_bytes(resp, max_bytes)?;
    serde_json::from_slice(&bytes).map_err(CoreError::Json)
}

#[derive(Serialize, Deserialize)]
struct DiskCacheEnvelope {
    cached_at_secs: u64,
    payload: Value,
}

fn safe_cache_path(cache_dir: &Path, filename: &str) -> CoreResult<PathBuf> {
    if filename.trim().is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return Err(CoreError::InvalidArgument("Invalid cache filename".to_owned()));
    }
    let sub = cache_dir.join(CACHE_SUBDIR);
    create_dir_all_no_reparse(&sub)?;
    ensure_no_reparse_in_path(&sub)?;
    Ok(sub.join(filename))
}

fn read_disk_cache(cache_dir: &Path, filename: &str, ttl_secs: u64) -> Option<Value> {
    let path = cache_dir.join(CACHE_SUBDIR).join(filename);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let file = open_file_no_follow_read(&path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_DISK_CACHE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_DISK_CACHE_BYTES {
        return None;
    }
    let env: DiskCacheEnvelope = serde_json::from_slice(&buf).ok()?;
    if now_secs().saturating_sub(env.cached_at_secs) >= ttl_secs {
        return None;
    }
    Some(env.payload)
}

fn write_disk_cache(cache_dir: &Path, filename: &str, payload: &Value) {
    let Ok(path) = safe_cache_path(cache_dir, filename) else {
        return;
    };
    let env = DiskCacheEnvelope {
        cached_at_secs: now_secs(),
        payload: payload.clone(),
    };
    if let Ok(val) = serde_json::to_value(&env) {
        let _ = write_json_atomic(&path, &val);
    }
}

fn download_cache_filename(
    source: &str,
    pack_id: &str,
    map_id: i32,
    lang: &str,
    selected_paths: &[String],
) -> String {
    let mut sel_sig = String::new();
    if !selected_paths.is_empty() {
        let mut sorted: Vec<&str> = selected_paths.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let joined = sorted.join("|");
        sel_sig = format!(":sel_{:016x}", fnv1a64(joined.as_bytes()));
    }
    let key = format!("v4:{source}:{pack_id}:{map_id}:{lang}{sel_sig}");
    format!("dl_{:016x}.ghroute.json", fnv1a64(key.as_bytes()))
}

fn raw_bgi_cache_filename(rel_path: &str) -> String {
    format!("bgi_raw_{:016x}.json", fnv1a64(rel_path.as_bytes()))
}

fn parse_cached_at_secs_prefix(prefix: &[u8]) -> Option<u64> {
    let key = br#""cached_at_secs""#;
    let pos = prefix.windows(key.len()).position(|w| w == key)?;
    let mut rest = &prefix[pos + key.len()..];
    while let Some((&b, tail)) = rest.split_first() {
        if b.is_ascii_whitespace() {
            rest = tail;
        } else {
            break;
        }
    }
    rest = rest.strip_prefix(b":")?;
    while let Some((&b, tail)) = rest.split_first() {
        if b.is_ascii_whitespace() {
            rest = tail;
        } else {
            break;
        }
    }
    let end = rest
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 || end == rest.len() {
        return None;
    }
    std::str::from_utf8(&rest[..end]).ok()?.parse::<u64>().ok()
}

fn is_download_cached(cache_dir: &Path, source: &str, pack_id: &str, map_id: i32, lang: &str) -> bool {
    let fname = download_cache_filename(source, pack_id, map_id, lang, &[]);
    let path = cache_dir.join(CACHE_SUBDIR).join(&fname);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    if let Ok(mut file) = open_file_no_follow_read(&path) {
        let mut prefix = [0u8; 256];
        if let Ok(n) = file.read(&mut prefix)
            && let Some(ts) = parse_cached_at_secs_prefix(&prefix[..n])
        {
            return now_secs().saturating_sub(ts) < CACHE_TTL_SECS;
        }
    }
    read_disk_cache(cache_dir, &fname, CACHE_TTL_SECS).is_some()
}

fn is_github_rate_limit_err(err: &CoreError) -> bool {
    let s = err.to_string();
    s.contains("HTTP 403") || s.contains("HTTP 429") || s.contains("GITHUB_RATE_LIMIT")
}

fn map_github_error(err: CoreError) -> CoreError {
    if is_github_rate_limit_err(&err) {
        CoreError::Sync(format!(
            "GITHUB_RATE_LIMIT: GitHub API rate limit exceeded ({err})"
        ))
    } else {
        err
    }
}

fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF))
}

fn strip_item_suffix(zh: &str) -> &str {
    let base = zh.split('@').next().unwrap_or(zh).trim();
    base.split(['(', '（']).next().unwrap_or(base).trim()
}

fn curated_localized_meta(spec: &CuratedBgiPackSpec, short: &str) -> (&'static str, &'static str) {
    match (spec.pack_id, short) {
        ("bgi_artifacts_a", "vi") => (
            "Di Vật — Tuyến Điều Tra A (Yang-z)",
            "Tuyến farm Di Vật 12h/24h hằng ngày · Tuyến A (Teyvat)",
        ),
        ("bgi_artifacts_a", "ja") => (
            "聖遺物調査 ルートA (Yang-z)",
            "毎日聖遺物回収 12h/24h ルートA (テイワット)",
        ),
        ("bgi_artifacts_a", "ru") => (
            "Артефакты — Точки осмотра A (Yang-z)",
            "Ежедневный сбор артефактов 12ч/24ч · Маршрут A (Тейват)",
        ),
        ("bgi_artifacts_a", "zh-hans") => (
            "圣遗物调查路线 A (Yang-z)",
            "每日圣遗物 12h/24h 收集 · 路线 A（提瓦特）",
        ),
        ("bgi_artifacts_b", "vi") => (
            "Di Vật — Tuyến Điều Tra B (Yang-z)",
            "Tuyến farm Di Vật 12h/24h hằng ngày · Tuyến B (Teyvat)",
        ),
        ("bgi_artifacts_b", "ja") => (
            "聖遺物調査 ルートB (Yang-z)",
            "毎日聖遺物回収 12h/24h ルートB (テイワット)",
        ),
        ("bgi_artifacts_b", "ru") => (
            "Артефакты — Точки осмотра B (Yang-z)",
            "Ежедневный сбор артефактов 12ч/24ч · Маршрут B (Тейват)",
        ),
        ("bgi_artifacts_b", "zh-hans") => (
            "圣遗物调查路线 B (Yang-z)",
            "每日圣遗物 12h/24h 收集 · 路线 B（提瓦特）",
        ),
        ("bgi_artifacts_extra", "vi") => (
            "Di Vật — Điểm Điều Tra Bổ Sung (Yang-z)",
            "Các chặng Di Vật bổ sung ngoài tuyến A/B (Teyvat)",
        ),
        ("bgi_artifacts_extra", "ja") => (
            "聖遺物調査 追加スポット (Yang-z)",
            "A/Bルート外の追加聖遺物回収ポイント (テイワット)",
        ),
        ("bgi_artifacts_extra", "ru") => (
            "Артефакты — Доп. точки осмотра (Yang-z)",
            "Дополнительные точки вне маршрутов A/B (Тейват)",
        ),
        ("bgi_artifacts_extra", "zh-hans") => (
            "圣遗物额外调查点 (Yang-z)",
            "A/B 路线之外的额外圣遗物点（提瓦特）",
        ),
        ("bgi_mora_elite400", "vi") => (
            "Farm Mora — Tinh Anh 400",
            "Các chặng diệt Quái Tinh Anh 600/200 Mora mật độ cao",
        ),
        ("bgi_mora_elite400", "ja") => (
            "モラ周回 — 精鋭400ルート",
            "高効率 600/200モラ精鋭魔物討伐ルート",
        ),
        ("bgi_mora_elite400", "ru") => (
            "Фарм моры — Элитные враги 400",
            "Плотные маршруты на элитных врагов (600/200 моры)",
        ),
        ("bgi_mora_elite400", "zh-hans") => (
            "摩拉锄地 — 精英 400",
            "高密度 600/200 摩拉精英怪路线",
        ),
        ("bgi_mora_mob2000", "vi") => (
            "Farm Mora — Quái Thường 2000",
            "Tuyến dọn quái thường chạm trần 2000 con mỗi ngày",
        ),
        ("bgi_mora_mob2000", "ja") => (
            "モラ周回 — 通常魔物2000ルート",
            "1日2000体上限向け 高密度一般魔物ルート",
        ),
        ("bgi_mora_mob2000", "ru") => (
            "Фарм моры — Обычные враги 2000",
            "Маршрут зачистки до дневного лимита 2000 врагов",
        ),
        ("bgi_mora_mob2000", "zh-hans") => (
            "摩拉锄地 — 小怪 2000",
            "清怪路线，直至每日 2000 只上限",
        ),
        ("bgi_mora_nodkrai", "vi") => (
            "Farm Mora — Quái Nod-Krai",
            "Tuyến farm quái lấy Mora tại Nod-Krai (Bản đồ 40)",
        ),
        ("bgi_mora_nodkrai", "ja") => (
            "モラ周回 — ナド・クライ魔物ルート",
            "ナド・クライ (マップ40) モラ周回ルート",
        ),
        ("bgi_mora_nodkrai", "ru") => (
            "Фарм моры — Враги Нод-Края",
            "Маршрут фарма моры в Нод-Крае (Карта 40)",
        ),
        ("bgi_mora_nodkrai", "zh-hans") => (
            "摩拉锄地 — 挪德卡莱",
            "挪德卡莱（地图 40）摩拉路线",
        ),
        ("bgi_artifacts_aaa", "vi") => (
            "Di Vật — Bộ 98 Điểm AAA (Đa Tuyến)",
            "Tuyến 98 điểm Di Vật 12h/24h (Tuyến 1/2, Cao Tốc, Bổ Sung)",
        ),
        ("bgi_artifacts_aaa", "ja") => (
            "聖遺物回収 AAA 98ヶ所 (複数ライン)",
            "毎日聖遺物回収 12h/24h (1号線・2号線・高速・追加)",
        ),
        ("bgi_artifacts_aaa", "ru") => (
            "Артефакты — Набор AAA 98 точек",
            "Мульти-маршрут артефактов 12ч/24ч (Линии 1/2, Экспресс, Доп.)",
        ),
        ("bgi_artifacts_aaa", "zh-hans") => (
            "圣遗物 — AAA 98 点合集",
            "圣遗物多线路 12h/24h（1/2 号线、高铁、额外）",
        ),
        ("bgi_mora_onedragon", "vi") => (
            "Farm Mora — Tổng Hợp Một Mạch (One-Dragon)",
            "Tuyến Mora & Tinh Anh đầy đủ (Huyền thoại, nhánh 汐 & 莫)",
        ),
        ("bgi_mora_onedragon", "ja") => (
            "モラ周回 一括パック (One-Dragon)",
            "伝説・精鋭・一般ルート一括 (汐ルート / 莫ルート切替可)",
        ),
        ("bgi_mora_onedragon", "ru") => (
            "Фарм моры — Единый пак (One-Dragon)",
            "Полный сбор моры и элиток (Легенды, ветки 汐 и 莫)",
        ),
        ("bgi_mora_onedragon", "zh-hans") => (
            "摩拉锄地 — 一条龙",
            "完整摩拉与精英路线（传奇、汐/莫分支）",
        ),
        ("bgi_minerals_abundant", "vi") => (
            "Đào Khoáng Tổng Hợp (Tất cả vùng)",
            "Mảnh Pha Lê, Tử Tinh, Tinh Thể Ngưng Tụ & Cầu Vồng (nhiều bản đồ)",
        ),
        ("bgi_minerals_abundant", "ja") => (
            "鉱石採掘 総合パック (全地域)",
            "水晶・紫晶・萃凝晶・虹滴晶ルート (複数マップ対応)",
        ),
        ("bgi_minerals_abundant", "ru") => (
            "Добыча руды — Сводный пак (Все регионы)",
            "Кристаллы, аметист, конденсация и радужная руда (все карты)",
        ),
        ("bgi_minerals_abundant", "zh-hans") => (
            "矿石采集合集（全地区）",
            "水晶块、紫晶块、萃凝晶与虹滴晶（多地图）",
        ),
        ("bgi_minerals_linnea", "vi") => (
            "Đào Khoáng Nhanh (Natlan & Nod-Krai)",
            "Tuyến đào khoáng tối ưu tại Natlan & Nod-Krai",
        ),
        ("bgi_minerals_linnea", "ja") => (
            "高速鉱石ルート (ナタ・ナド・クライ)",
            "ナタ・ナド・クライ向け高効率鉱石ルート",
        ),
        ("bgi_minerals_linnea", "ru") => (
            "Быстрая руда (Натлан и Нод-Край)",
            "Оптимизированные маршруты руды в Натлане и Нод-Крае",
        ),
        ("bgi_minerals_linnea", "zh-hans") => (
            "高效挖矿（纳塔与挪德卡莱）",
            "纳塔与挪德卡莱优化挖矿路线",
        ),
        ("bgi_wood_teyvat", "vi") => (
            "Chặt Gỗ Ấm Trần Ca (Tất cả vùng)",
            "Tuyến chặt các loại gỗ phổ biến khắp Teyvat",
        ),
        ("bgi_wood_teyvat", "ja") => (
            "木材伐採ルート (全地域・塵歌壺)",
            "テイワット全域の木材伐採まとめルート",
        ),
        ("bgi_wood_teyvat", "ru") => (
            "Рубка древесины (Чайник безмятежности)",
            "Маршруты сбора древесины по всему Тейвату",
        ),
        ("bgi_wood_teyvat", "zh-hans") => (
            "尘歌壶伐木路线（全地区）",
            "提瓦特常见木材砍伐路线合集",
        ),
        ("bgi_fishing_teyvat", "vi") => (
            "Tuyến Chạy Điểm Câu Cá (Teyvat)",
            "Đường đi tới các điểm câu cá khắp Teyvat",
        ),
        ("bgi_fishing_teyvat", "ja") => (
            "テイワット釣りスポット巡回",
            "各地の釣り場への移動ルート一括パック",
        ),
        ("bgi_fishing_teyvat", "ru") => (
            "Точки рыбалки (Весь Тейват)",
            "Маршруты подходов к местам рыбалки по Тейвату",
        ),
        ("bgi_fishing_teyvat", "zh-hans") => (
            "钓鱼点路线（提瓦特）",
            "前往提瓦特各地钓鱼点的路线",
        ),
        _ => (spec.title, spec.subtitle),
    }
}

fn localize_region_zh(zh_region: &str, short: &str) -> &'static str {
    let trimmed = zh_region.trim();
    let (vi, en, ja, ru, zh) = match trimmed {
        "蒙德" => ("Mondstadt", "Mondstadt", "モンド", "Мондштадт", "蒙德"),
        "璃月" => ("Liyue", "Liyue", "璃月", "Ли Юэ", "璃月"),
        "稻妻" => ("Inazuma", "Inazuma", "稲妻", "Инадзума", "稻妻"),
        "须弥" => ("Sumeru", "Sumeru", "スメール", "Сумеру", "须弥"),
        "枫丹" => ("Fontaine", "Fontaine", "フォンテーヌ", "Фонтейн", "枫丹"),
        "纳塔" => ("Natlan", "Natlan", "ナタ", "Натлан", "纳塔"),
        "挪德卡莱" => ("Nod-Krai", "Nod-Krai", "ナド・クライ", "Нод-Край", "挪德卡莱"),
        "至冬" => ("Snezhnaya", "Snezhnaya", "スネージナヤ", "Снежная", "至冬"),
        "雪山" | "龙脊雪山" => ("Long Tích Tuyết Sơn", "Dragonspine", "ドラゴンスパイン", "Драконий хребет", "龙脊雪山"),
        "层岩巨渊" => ("Vực Đá Sâu", "The Chasm", "層岩巨淵", "Разлом", "层岩巨渊"),
        "渊下宫" => ("Enkanomiya", "Enkanomiya", "淵下宮", "Энканомия", "渊下宫"),
        _ => return if short == "zh-hans" { "提瓦特" } else { "Teyvat" },
    };
    match short {
        "vi" => vi,
        "ja" => ja,
        "ru" => ru,
        "zh-hans" => zh,
        _ => en,
    }
}

fn detect_region_in_text(text: &str) -> Option<&'static str> {
    [
        "挪德卡莱",
        "龙脊雪山",
        "雪山",
        "层岩巨渊",
        "渊下宫",
        "蒙德",
        "璃月",
        "稻妻",
        "须弥",
        "枫丹",
        "纳塔",
        "至冬",
    ]
    .into_iter()
    .find(|&tok| text.contains(tok))
}

fn region_to_map_id(zh_region: &str) -> i32 {
    match zh_region.trim() {
        "挪德卡莱" => 40,
        "渊下宫" => 7,
        "层岩巨渊" => 9,
        "旧日之海" => 34,
        "远古圣山" | "古圣山" => 36,
        "空之神殿" | "空间神殿" => 37,
        _ => 2,
    }
}

fn detect_map_id_in_path(path: &str) -> i32 {
    if path.contains("挪德卡莱") {
        40
    } else if path.contains("渊下宫") {
        7
    } else if path.contains("层岩巨渊") && (path.contains("地下") || path.contains("矿区")) {
        9
    } else if path.contains("旧日之海") {
        34
    } else if path.contains("远古圣山") || path.contains("古圣山") {
        36
    } else if path.contains("空之神殿") || path.contains("空间神殿") {
        37
    } else {
        2
    }
}

fn region_search_aliases(zh_region: &str) -> &'static str {
    match zh_region.trim() {
        "蒙德" => "蒙德 mondstadt モンド мондштадт",
        "璃月" => "璃月 liyue リーユエ ли юэ",
        "稻妻" => "稻妻 inazuma いなづま инадзума",
        "须弥" => "须弥 sumeru スメール сумеру",
        "枫丹" => "枫丹 fontaine フォンテーヌ фонтейн",
        "纳塔" => "纳塔 natlan ナタ натлан",
        "挪德卡莱" => "挪德卡莱 nod krai nod-krai ナド クライ нод край",
        "至冬" => "至冬 snezhnaya スネージナヤ снежная",
        "雪山" | "龙脊雪山" => "雪山 dragonspine tuyet son ドラゴンスパイン драконий хребет",
        _ => "",
    }
}

/// Exact BetterGI colloquial folder names that differ slightly from HoYoLAB's zh-cn label/tree.
/// Tuple: `(vi, en, ja, ru, optional_icon_hint_zh)`.
fn bgi_shorthand_override(
    clean_zh: &str,
) -> Option<(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
)> {
    let base = strip_item_suffix(clean_zh);
    match clean_zh {
        "小驮兽(面具驮)" => {
            return Some((
                "Thú Thồ Hàng Nhỏ (Thù Đô)",
                "Sumpter Beast (Mask)",
                "駄獣(仮面)",
                "Вьючный як (в маске)",
                Some("驮兽"),
            ));
        }
        "莉奈娅一条龙" => {
            return Some((
                "Tuyến Đào Quặng Tổng Hợp",
                "All-in-One Ore Route",
                "鉱石一括ルート",
                "Единый маршрут руды",
                Some("水晶块"),
            ));
        }
        _ => {}
    }
    match base {
        "帕蒂沙兰" => Some(("Hoa Padisarah", "Padisarah", "パティサラ", "Падисара", Some("帕蒂沙兰"))),
        "丘丘人射手" => Some(("Hilichurl Xạ Thủ", "Hilichurl Shooter", "ヒルチャール・射手", "Хиличурл-стрелок", Some("丘丘人"))),
        "债务处理人" => Some(("Fatui · Người Xử Lý Nợ Hỏa", "Fatui Pyro Agent", "ファデュイ・デットエージェント・炎", "Фатуи: Пиро агент", Some("债务"))),
        "冬国仕女" => Some(("Fatui · Thiếu Nữ Kính", "Mirror Maiden", "ファデュイ・ミラーメイデン", "Зеркальная дева", Some("仕女"))),
        "大驮兽" => Some(("Thú Thồ Hàng Lớn", "Large Sumpter Beast", "大駄獣", "Крупный вьючный як", Some("驮兽"))),
        "小驮兽" => Some(("Thú Thồ Hàng Nhỏ", "Small Sumpter Beast", "小駄獣", "Малый вьючный як", Some("驮兽"))),
        "奇怪的丘丘人" => Some(("Hilichurl Kỳ Lạ", "Unusual Hilichurl", "珍しいヒルチャール", "Странный хиличурл", Some("丘丘人"))),
        "小型深海龙蜥" => Some(("Rồng Biển Sâu Nhỏ", "Bathysmal Vishap Hatchling", "アビサルヴィシャップ・幼体", "Детёныш вишапа глубин", Some("龙蜥"))),
        "愚人众风役人" => Some(("Đặc Vụ Gió Fatui", "Wind Operative", "ファデュイ・烈風の従者", "Оперативник ветра", Some("役人"))),
        "浊水幻灵" => Some(("Ảo Linh Nước Đục", "Tainted Hydro Phantasm", "濁水幻霊", "Мутный фантазм гидро", Some("幻灵"))),
        "秘源机兵" => Some(("Cơ Binh Bí Nguồn", "Secret Source Automaton", "秘源機兵", "Автоматон таинственного источника", Some("秘源"))),
        "纳塔龙众和部族龙形武士" => Some((
            "Long Thú Natlan & Chiến Sĩ Bộ Lạc",
            "Natlan Saurians & Tribal Warriors",
            "ナタの竜・部族竜戦士",
            "Заврианы Натлана и воины племён",
            None,
        )),
        "萤术士" => Some(("Thuật Sĩ Cicin", "Fatui Cicin Mage", "ファデュイ・蛍術師", "Маг цицинов Фатуи", Some("术士"))),
        "雷火大蕈" => Some(("Nấm Quỷ Lôi/Hỏa Lớn", "Electro/Pyro Winged Shroom", "キノコン(雷/炎)", "Крылатый плесенник (Электро/Пиро)", Some("蕈兽"))),
        "飘浮灵" => Some(("Bóng Ma (Specter)", "Specter", "フライム", "Призрак", Some("飘浮灵"))),
        "飞萤" => Some(("Đom Đóm (Cicin)", "Cicin", "飛蛍", "Цицин", Some("飞萤"))),
        "无智的凝冰体" => Some(("Thể Băng Ngưng Vô Tri", "Mindless Ice Amalgam", "無知の凝氷体", "Бездумная ледяная масса", None)),
        "异种合成魔兽" => Some(("Ma Thú Tổng Hợp Dị Chủng", "Mutated Amalgam Beast", "異種合成魔獣", "Мутировавший гибридный зверь", None)),
        "兽怪暴徒" => Some(("Bạo Đồ Quái Thú", "Beastly Brute", "獣怪暴徒", "Зверь-громила", None)),
        "炉壳山鼬" => Some(("Chồn Núi Mai Lò", "Furnace Shell Mountain Weasel", "炉殻イタチ", "Горностай с панцирем-печью", None)),
        "深邃拟覆叶" => Some(("Lá Mô Phỏng Thẳm Sâu", "Tenebrous Mimiflora", "深邃の擬覆葉", "Сумрачная мимифлора", None)),
        "深黯钓客" => Some(("Ngư Ông U Ám", "Abyssal Angler", "深闇の釣り人", "Бездна-удильщик", None)),
        "先驱秘源统辖阵列" => Some((
            "Trận Pháp Thống Trị Bí Nguồn",
            "Secret Source Overseer Array",
            "秘源統轄アレイ",
            "Надзиратель таинственного источника",
            None,
        )),
        "愚人众特辖队" => Some(("Đặc Nhiệm Fatui", "Fatui Special Corps", "ファデュイ特轄隊", "Спецкорпус Фатуи", None)),
        "大灵显化身" => Some(("Hóa Thân Đại Linh", "Wayob Manifestation", "大霊の化身", "Воплощение Вайоб", None)),
        "熔岩游像" => Some(("Thủy Tượng Dung Nham", "Lava Avatar", "溶岩の像", "Воплощение лавы", None)),
        "堇瓜" => Some(("Dưa Tím", "Lavender Melon", "スミレウリ", "Фиалковая дыня", Some("堇瓜"))),
        "爱可菲" => Some(("Nguyên Liệu Escoffier", "Escoffier Ingredients", "エスコフィエ素材", "Ингредиенты Эскофье", None)),
        "瓦雷莎家的果园" => Some(("Vườn Quả Varesa", "Varesa's Orchard", "ヴァレサの果樹園", "Фруктовый сад Варесы", None)),
        "提瓦特食材一条龙" => Some((
            "Tổng Hợp Nguyên Liệu Teyvat",
            "Teyvat All-in-One Ingredients",
            "テイワット食材一括ルート",
            "Единый маршрут ингредиентов Тейвата",
            None,
        )),
        "纳塔食材一条龙" => Some((
            "Tổng Hợp Nguyên Liệu Natlan",
            "Natlan All-in-One Ingredients",
            "ナタ食材一括ルート",
            "Единый маршрут ингредиентов Натлана",
            None,
        )),
        "晶蝶" => Some(("Hạt Nhân Pha Lê (Tinh Điệp)", "Crystal Core (Crystalfly)", "晶核 (晶蝶)", "Кристальное ядро (Кристальная бабочка)", Some("冰晶蝶"))),
        "木材伐木点" => Some(("Điểm Chặt Gỗ", "Woodcutting Spots", "木材伐採スポット", "Точки рубки древесины", None)),
        "提瓦特钓鱼指南" => Some(("Tuyến Câu Cá Teyvat", "Teyvat Fishing Guide", "テイワット釣りガイド", "Гид по рыбалке в Тейвате", None)),
        "成就" => Some(("Thành Tựu", "Achievements", "アチーブメント", "Достижения", None)),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LabelIndexEntry {
    label_id: i32,
    zh: String,
    en: String,
    localized: String,
    #[serde(default)]
    icon_url: String,
}

fn label_index_cache_file(short: &str) -> String {
    format!("label_index_{short}.json")
}

fn parse_label_tree_response(val: &Value) -> (BTreeMap<i32, String>, BTreeMap<i32, String>) {
    let mut names = BTreeMap::new();
    let mut icons = BTreeMap::new();
    if let Some(tree) = val
        .get("data")
        .and_then(|d| d.get("tree"))
        .and_then(Value::as_array)
    {
        walk_label_tree(tree, &mut names);
        walk_label_icons(tree, &mut icons);
    }
    (names, icons)
}

fn fetch_multilang_label_index(
    client: &reqwest::blocking::Client,
    endpoints: &CommunityEndpoints,
    cache_dir: &Path,
    short: &str,
    refresh: bool,
) -> Vec<LabelIndexEntry> {
    let cache_file = label_index_cache_file(short);
    if !refresh
        && let Some(cached_val) = read_disk_cache(cache_dir, &cache_file, CACHE_TTL_SECS)
        && let Ok(entries) = serde_json::from_value::<Vec<LabelIndexEntry>>(cached_val)
        && !entries.is_empty()
    {
        return entries;
    }

    let target_tag = hoyolab_lang_tag(Some(short));
    let mut tags: Vec<&'static str> = vec!["zh-cn", "en-us"];
    if !tags.contains(&target_tag) {
        tags.push(target_tag);
    }

    let base = endpoints.hoyolab_static_base.trim_end_matches('/');
    let allow_lb = endpoints.allow_loopback;
    let results: Mutex<HashMap<&'static str, Value>> = Mutex::new(HashMap::new());

    std::thread::scope(|s| {
        for tag in tags {
            let cli = client.clone();
            let url = format!("{base}/v1/map/label/tree?map_id=2&app_sn=ys_obc&lang={tag}");
            let res_ref = &results;
            s.spawn(move || {
                if let Ok(val) =
                    http_get_json(&cli, &url, hoyolab_headers(false), MAX_JSON_BYTES, allow_lb)
                    && val.get("retcode").and_then(Value::as_i64) == Some(0)
                    && let Ok(mut guard) = res_ref.lock()
                {
                    guard.insert(tag, val);
                }
            });
        }
    });

    let map = results.into_inner().unwrap_or_default();
    let Some(zh_val) = map.get("zh-cn") else {
        return Vec::new();
    };
    let (zh_names, zh_icons) = parse_label_tree_response(zh_val);
    if zh_names.is_empty() {
        return Vec::new();
    }
    let (en_names, en_icons) = map
        .get("en-us")
        .map(parse_label_tree_response)
        .unwrap_or_default();
    let (loc_names, loc_icons) = if target_tag == "en-us" {
        (en_names.clone(), BTreeMap::new())
    } else {
        map.get(target_tag)
            .map(parse_label_tree_response)
            .unwrap_or_default()
    };

    let entries: Vec<LabelIndexEntry> = zh_names
        .into_iter()
        .map(|(lid, zh)| {
            let en = en_names.get(&lid).cloned().unwrap_or_default();
            let localized = loc_names
                .get(&lid)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| en.clone());
            let icon_raw = loc_icons
                .get(&lid)
                .or_else(|| en_icons.get(&lid))
                .or_else(|| zh_icons.get(&lid))
                .cloned()
                .unwrap_or_default();
            let icon_url = allowlisted_icon_url(&icon_raw).unwrap_or_default();
            LabelIndexEntry {
                label_id: lid,
                zh,
                en,
                localized,
                icon_url,
            }
        })
        .collect();

    if !entries.is_empty()
        && let Ok(val) = serde_json::to_value(&entries)
    {
        write_disk_cache(cache_dir, &cache_file, &val);
    }
    entries
}

fn find_label_entry_by_zh<'a>(
    entries: &'a [LabelIndexEntry],
    zh_query: &str,
) -> Option<&'a LabelIndexEntry> {
    let base = strip_item_suffix(zh_query);
    if base.is_empty() {
        return None;
    }
    if let Some(exact) = entries
        .iter()
        .find(|e| e.zh == zh_query || e.zh == base)
    {
        return Some(exact);
    }
    entries
        .iter()
        .filter(|e| e.zh.contains(base) || base.contains(e.zh.as_str()))
        .min_by_key(|e| e.zh.len())
}

struct ResolvedBgiItemLabel {
    display: String,
    en_alias: String,
    icon_url: String,
}

fn resolve_bgi_item_label(
    raw_zh: &str,
    short: &str,
    entries: &[LabelIndexEntry],
) -> ResolvedBgiItemLabel {
    if let Some((vi, en, ja, ru, icon_hint)) = bgi_shorthand_override(raw_zh) {
        let icon_url = icon_hint
            .and_then(|hint| find_label_entry_by_zh(entries, hint))
            .map(|e| e.icon_url.clone())
            .unwrap_or_default();
        // BetterGI folder names are already Simplified Chinese.
        let base_zh = raw_zh.split('@').next().unwrap_or(raw_zh).trim();
        let display = match short {
            "vi" => vi.to_owned(),
            "ja" => ja.to_owned(),
            "ru" => ru.to_owned(),
            "zh-hans" => base_zh.to_owned(),
            _ => en.to_owned(),
        };
        return ResolvedBgiItemLabel {
            display,
            en_alias: en.to_owned(),
            icon_url,
        };
    }

    if let Some(entry) = find_label_entry_by_zh(entries, raw_zh) {
        let display = if !entry.localized.is_empty() {
            entry.localized.clone()
        } else if !entry.en.is_empty() {
            entry.en.clone()
        } else {
            raw_zh.to_owned()
        };
        return ResolvedBgiItemLabel {
            display,
            en_alias: entry.en.clone(),
            icon_url: entry.icon_url.clone(),
        };
    }

    ResolvedBgiItemLabel {
        display: raw_zh.to_owned(),
        en_alias: String::new(),
        icon_url: String::new(),
    }
}

fn resolve_bgi_target_label_ids(raw_zh: &str, entries: &[LabelIndexEntry]) -> HashSet<i32> {
    let mut out = HashSet::new();
    for raw_part in raw_zh.split(['+', '＋', '、', '&', ',', '，', '/']) {
        let token = raw_part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((_, _, _, _, Some(hint))) = bgi_shorthand_override(token)
            && let Some(entry) = find_label_entry_by_zh(entries, hint)
            && entry.label_id > 0
        {
            out.insert(entry.label_id);
        }
        if let Some(entry) = find_label_entry_by_zh(entries, token)
            && entry.label_id > 0
        {
            out.insert(entry.label_id);
        }
    }
    out
}

fn read_cached_bgi_label_index_any_lang(cache_dir: &Path) -> Vec<LabelIndexEntry> {
    for short in ["vi", "en", "ja", "ru", "zh-hans"] {
        let fname = label_index_cache_file(short);
        if let Some(val) = read_disk_cache(cache_dir, &fname, u64::MAX)
            && let Ok(entries) = serde_json::from_value::<Vec<LabelIndexEntry>>(val)
            && !entries.is_empty()
        {
            return entries;
        }
    }
    Vec::new()
}

/// Extra popular Japanese yomigana, Russian & English community nicknames for common BetterGI items/mobs/ores.
fn bgi_item_extra_search_aliases(raw_zh: &str) -> &'static str {
    let base = strip_item_suffix(raw_zh);
    match base {
        "蒲公英籽" => "たんぽぽ タンポポ одуванчик",
        "鸣草" => "なきくさ трава наку",
        "绯樱绣球" => "さくら ひおうきゅう sakura сакура",
        "琉璃百合" => "るりゆり глазурная лилия",
        "琉璃袋" => "るりぶくろ стеклянный колокольчик",
        "霓裳花" => "げいしょうか шелковица",
        "清心" => "せいしん цинсинь",
        "绝云椒椒" => "ぜつうんのとうがらし заоблачный перчик",
        "石珀" => "せきはく кор ляпис",
        "夜泊石" => "やはくせき полуночный нефрит",
        "塞西莉亚花" => "せしりあ сесилия",
        "慕风蘑菇" => "むふうきのこ гриб филанемо",
        "风车菊" => "ふうしゃあずま ветряная астра",
        "小灯草" => "こひかりそう ламповая трава",
        "落落莓" => "ばるべりー валяшка",
        "晶化骨髓" => "しょうかこつずい кристальный костный мозг",
        "天云草实" => "てんうんそう плод облачной травы",
        "血斛" => "ちくさ кровоцвет",
        "幽灯蕈" => "ゆうとうだけ светящийся гриб",
        "苍晶螺" => "そうしょうら берилловая ракушка",
        "水晶块" => "すいしょうのかたまり crystal chunk обломок кристалла",
        "紫晶块" => "ししょうのかたまり amethyst кусок аметиста",
        "萃凝晶" => "すいぎょうしょう condessence кристалл конденсации",
        "星银矿石" => "せいぎん starsilver звездное серебро",
        "铁块" | "白铁块" => "てつ しろてつ iron железо белое железо",
        "丘丘人" | "丘丘人射手" | "奇怪的丘丘人" => "hili hilichurl ひるちゃーる хиличурл",
        "蕈兽" | "雷火大蕈" => "fungi fungus shroom きのこん плесенник",
        "骗骗花" => "whopper whopperflower とりっくふらわー попрыгунья",
        "野伏众" | "海乱鬼" => "nobushi kairagi handguard のぶし かいらぎ нобуси кайраги гарда",
        "遗迹守卫" | "遗迹机兵" | "遗迹重机" => "ruin guard automaton いせき страж руин",
        "飘浮灵" => "specter ふらいむ призрак",
        "愚人众" | "债务处理人" | "冬国仕女" | "萤术士" | "愚人众特辖队" | "愚人众风役人" => {
            "fatui ふぁでゅい фатуи"
        }
        _ => "",
    }
}

fn has_cjk_or_kana(s: &str) -> bool {
    s.chars().any(|c| c >= '\u{3040}')
}

/// Normalizes text for search: converts full-width ASCII to half-width, folds Latin/Vietnamese
/// diacritics, converts Katakana to Hiragana, and turns punctuation (including middle dot `・`) into spaces.
pub fn normalize_search_text(input: &str) -> String {
    let hw: String = input
        .chars()
        .map(|ch| {
            if matches!(ch, '\u{FF01}'..='\u{FF5E}') {
                char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect();
    let folded = fold_latin_diacritics_to_ascii(&hw);
    let mut out = String::with_capacity(folded.len());
    let mut prev_space = true;
    for ch in folded.chars() {
        let mut c = if ch.is_alphabetic() {
            match ch {
                'ё' | 'Ё' => 'е',
                _ => ch.to_lowercase().next().unwrap_or(ch),
            }
        } else {
            ch
        };
        if matches!(c, '\u{30A1}'..='\u{30F6}') {
            c = char::from_u32(c as u32 - 0x60).unwrap_or(c);
        }
        if c.is_alphanumeric() {
            out.push(c);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

fn category_search_aliases(cat: &str) -> &'static str {
    match cat {
        "oculi" => {
            "oculi oculus than dong phong than dong nham than dong loi than dong thao than dong thuy than dong hoa than dong nguyet than dong bang than dong anemoculus geoculus electroculus dendroculus hydroculus pyroculus lunoculus cryoculus crimson agate lumenspar spirit carp key sigil plume 神瞳 瞳 風神の瞳 岩神の瞳 雷神の瞳 草神の瞳 水神の瞳 炎神の瞳 月神の瞳 氷神の瞳 緋紅玉髄 流明晶石 蒼霊の鯉 鍵紋 окул окулы анемокул геокул электрокул дендрокул гидрокул пирокул лунокул криокул"
        }
        "artifacts" => {
            "tdv tdb di vat thanh di vat artifact artifacts arti artis af investigation invest sparkle shiny 12h 24h exp fodder 聖遺物 聖遺物回収 せいいぶつ せいぶつ キラキラ きらきら 調査 ちょうさ 餌 えさ 狗粮 арт арты артефакт артефакты осмотр"
        }
        "mora" => {
            "mora tinh anh elite elites farm 400 2000 quai thuong モラ もら 精鋭 せいえい 精鋭狩り モラ狩り 雑魚 ざこ 狩り かり 锄地 精英 小怪 мора элитка элитные мобы фарм"
        }
        "monsters" => {
            "quai quai vat nguyen lieu monster monsters enemy enemies mob mobs mat mats material materials drop drops モンスター 敵 てき 魔物 まもの 素材 そざい ドロップ どろっぷ 怪物 敌人 монстры враги мобы материалы дроп лут"
        }
        "specialties" => {
            "dac san specialty specialties local spec 特産 特産品 とくさん とくさんひん 地方特产 特产 диковинки диковинка местные"
        }
        "minerals" => {
            "khoang khoang thach quang pha le ore ores mineral minerals chunk chunks crystal mining 鉱石 鉱石掘り こうせき 水晶 すいしょう 掘り ほり 魔晶 ましょう 矿物 矿石 руда руды кристаллы кристалл обломки добыча"
        }
        "ingredients" => {
            "nguyen lieu nau an food cooking ingredient ingredients alchemy gia kim thuc an bac ha trung cua 食材 料理 錬金 しょくざい りょうり ингредиенты готовка кулинария алхимия"
        }
        "other" => {
            "go chat go cau ca thanh tuu wood woodcutting fish fishing achievement teapot 伐採 木材 釣り アチーブメント древесина рыбалка достижения"
        }
        "hoyolab" => "hoyolab recommend official de xuat 公式 おすすめ рекомендуемые официалка",
        _ => "",
    }
}

fn expand_query_category_hints(norm_query: &str) -> Vec<&'static str> {
    let mut cats = Vec::new();
    let padded = format!(" {norm_query} ");
    let has_word = |words: &[&str]| words.iter().any(|w| padded.contains(&format!(" {w} ")));
    let has_substr = |needles: &[&str]| needles.iter().any(|n| norm_query.contains(n));

    if has_word(&["oculi", "oculus", "окул", "окулы"])
        || has_substr(&[
            "than dong",
            "anemoculus",
            "geoculus",
            "electroculus",
            "dendroculus",
            "hydroculus",
            "pyroculus",
            "lunoculus",
            "cryoculus",
            "crimson agate",
            "lumenspar",
            "spirit carp",
            "key sigil",
            "神瞳",
            "の瞳",
            "緋紅玉髄",
            "流明晶石",
            "鍵紋",
            "анемокул",
            "геокул",
            "электрокул",
            "дендрокул",
            "гидрокул",
            "пирокул",
            "лунокул",
            "криокул",
        ])
    {
        cats.push("oculi");
    }

    if has_word(&[
        "tdv", "tdb", "af", "art", "arti", "artis", "exp", "12h", "24h", "shiny",
        "арт", "арта", "арты",
    ]) || has_substr(&[
        "di vat",
        "thanh di vat",
        "artifact",
        "fodder",
        "invest",
        "sparkle",
        "聖遺物",
        "せいいぶつ",
        "せいぶつ",
        "きらきら",
        "調査",
        "ちょうさ",
        "餌",
        "えさ",
        "狗粮",
        "артефакт",
        "осмотр",
        "блеск",
    ]) {
        cats.push("artifacts");
    }
    if has_word(&["farm", "elites", "фарм", "мора", "мору", "моры", "элитка", "элитки"])
        || has_substr(&[
            "mora",
            "tinh anh",
            "elite",
            "400",
            "2000",
            "もら",
            "精鋭",
            "せいえい",
            "雑魚",
            "ざこ",
            "狩り",
            "かり",
            "精英",
            "小怪",
            "锄地",
            "элитн",
            "зачистк",
        ])
    {
        cats.push("mora");
    }
    if has_word(&[
        "quai", "mat", "mats", "mob", "mobs", "drop", "drops",
        "моб", "моба", "мобы", "лут", "дроп",
    ]) || has_substr(&[
        "quai vat",
        "monster",
        "enemy",
        "enemies",
        "material",
        "もんすたー",
        "敵",
        "てき",
        "魔物",
        "まもの",
        "素材",
        "そざい",
        "どろっぷ",
        "怪物",
        "敌人",
        "монстр",
        "враг",
        "материал",
    ]) {
        cats.push("monsters");
    }
    if has_word(&["spec", "local"])
        || has_substr(&[
            "dac san", "specialty", "specialties", "特産", "とくさん", "特产",
            "диковинк", "местн",
        ])
    {
        cats.push("specialties");
    }
    if has_word(&["ore", "ores", "руд"])
        || has_substr(&[
            "khoang",
            "quang",
            "pha le",
            "mineral",
            "crystal",
            "chunk",
            "mining",
            "鉱石",
            "こうせき",
            "水晶",
            "すいしょう",
            "魔晶",
            "ましょう",
            "掘り",
            "ほり",
            "矿物",
            "руда",
            "руду",
            "руды",
            "кристалл",
            "обломк",
            "рудокоп",
            "добыч",
        ])
    {
        cats.push("minerals");
    }
    if has_word(&["food", "cooking", "alchemy"])
        || has_substr(&[
            "nau an",
            "ingredient",
            "gia kim",
            "食材",
            "料理",
            "錬金",
            "ингредиент",
            "кулинар",
            "готовк",
            "алхими",
        ])
    {
        cats.push("ingredients");
    }
    if has_word(&["wood", "fish", "fishing"])
        || has_substr(&[
            "chat go",
            "cau ca",
            "thanh tuu",
            "woodcut",
            "achievement",
            "伐採",
            "木材",
            "釣り",
            "アチーブメント",
            "древесин",
            "рыбалк",
            "достижени",
        ])
    {
        cats.push("other");
    }
    cats
}

fn damerau_le_1(a: &[char], b: &[char]) -> bool {
    let la = a.len();
    let lb = b.len();
    if la.abs_diff(lb) > 1 {
        return false;
    }
    if la == lb {
        let mut diffs: Vec<usize> = Vec::with_capacity(3);
        for i in 0..la {
            if a[i] != b[i] {
                diffs.push(i);
                if diffs.len() > 2 {
                    return false;
                }
            }
        }
        return match diffs.len() {
            0 | 1 => true,
            2 => diffs[1] == diffs[0] + 1 && a[diffs[0]] == b[diffs[1]] && a[diffs[1]] == b[diffs[0]],
            _ => false,
        };
    }
    let (short_s, long_s) = if la < lb { (a, b) } else { (b, a) };
    let (mut i, mut j, mut skipped) = (0usize, 0usize, false);
    while i < short_s.len() && j < long_s.len() {
        if short_s[i] == long_s[j] {
            i += 1;
            j += 1;
        } else if !skipped {
            skipped = true;
            j += 1;
        } else {
            return false;
        }
    }
    true
}

fn token_matches_with_typo(
    q_tok: &str,
    hay_words: &[Vec<char>],
    norm_hay: &str,
    compact_hay: Option<&str>,
) -> i32 {
    if q_tok.is_empty() {
        return 0;
    }
    if norm_hay.contains(q_tok) {
        return if hay_words.iter().any(|w| w.iter().collect::<String>() == q_tok) {
            25
        } else {
            15
        };
    }
    if let Some(ch) = compact_hay
        && has_cjk_or_kana(q_tok)
        && ch.contains(q_tok)
    {
        return 15;
    }
    let q_chars: Vec<char> = q_tok.chars().collect();
    if q_chars.len() >= 3 {
        for hw in hay_words {
            if damerau_le_1(&q_chars, hw) {
                return 8;
            }
        }
    }
    0
}

fn score_pack_search(
    pack: &CommunityRoutePack,
    norm_haystack: &str,
    norm_title: &str,
    norm_query: &str,
    query_tokens: &[String],
    hinted_cats: &[&str],
) -> i32 {
    let mut score = 0i32;
    if norm_title == norm_query {
        score += 120;
    } else if norm_title.contains(norm_query) {
        score += 70;
    } else if norm_haystack.contains(norm_query) {
        score += 45;
    }

    let cjk_query = has_cjk_or_kana(norm_query);
    let compact_query = if cjk_query {
        norm_query.replace(' ', "")
    } else {
        String::new()
    };
    let compact_title = if cjk_query {
        norm_title.replace(' ', "")
    } else {
        String::new()
    };
    let compact_hay = if cjk_query || query_tokens.iter().any(|qt| has_cjk_or_kana(qt)) {
        norm_haystack.replace(' ', "")
    } else {
        String::new()
    };
    if cjk_query && compact_query.chars().count() >= 2 {
        if compact_title == compact_query {
            score += 110;
        } else if compact_title.contains(&compact_query) {
            score += 65;
        } else if compact_hay.contains(&compact_query) {
            score += 40;
        }
    }

    if hinted_cats.contains(&pack.category.as_str()) {
        score += 40;
    }

    let hay_words: Vec<Vec<char>> = norm_haystack
        .split_whitespace()
        .map(|w| w.chars().collect())
        .collect();
    let compact_hay_opt = (!compact_hay.is_empty()).then_some(compact_hay.as_str());
    let mut all_tokens_hit = !query_tokens.is_empty();
    let mut token_score = 0i32;
    for qt in query_tokens {
        let hit = token_matches_with_typo(qt, &hay_words, norm_haystack, compact_hay_opt);
        if hit > 0 {
            token_score += hit;
        } else {
            all_tokens_hit = false;
        }
    }
    if all_tokens_hit {
        score += 30 + token_score;
    } else if score == 0 {
        return 0;
    }
    score
}

fn fetch_bgi_tree_paths(
    client: &reqwest::blocking::Client,
    endpoints: &CommunityEndpoints,
    cache_dir: &Path,
    refresh: bool,
) -> CoreResult<Vec<String>> {
    const TREE_CACHE_FILE: &str = "bgi_tree_main_v2.json";
    if !refresh && let Some(cached) = read_disk_cache(cache_dir, TREE_CACHE_FILE, CACHE_TTL_SECS)
        && let Some(arr) = cached.as_array()
    {
        return Ok(arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect());
    }

    let url = format!("{}/git/trees/main?recursive=1", endpoints.github_api_base.trim_end_matches('/'));
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(COMMUNITY_UA));
    headers.insert(ACCEPT, HeaderValue::from_static("application/vnd.github+json"));
    let val = http_get_json(client, &url, headers, MAX_TREE_JSON_BYTES, endpoints.allow_loopback)
        .map_err(map_github_error)?;
    let tree_arr = val
        .get("tree")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::InvalidData("GitHub tree response missing 'tree'".to_owned()))?;

    let mut json_paths = Vec::new();
    for item in tree_arr {
        let Some(obj) = item.as_object() else { continue };
        if obj.get("type").and_then(Value::as_str) != Some("blob") {
            continue;
        }
        let Some(path) = obj.get("path").and_then(Value::as_str) else {
            continue;
        };
        if !path.ends_with(".json") || path.contains("..") || path.contains('\\') {
            continue;
        }
        if path.starts_with("repo/pathing/")
            || ALLOWED_BGI_JS_PREFIXES.iter().any(|pfx| path.starts_with(pfx))
        {
            json_paths.push(path.to_owned());
        }
    }
    write_disk_cache(cache_dir, TREE_CACHE_FILE, &json!(json_paths));
    Ok(json_paths)
}

fn bgi_subtitle_text(category: &str, count: usize, region_opt: Option<&str>, short: &str) -> String {
    let reg_str = region_opt.map(|r| localize_region_zh(r, short));
    match short {
        "vi" => match (category, reg_str) {
            ("specialties", Some(reg)) => format!("Đặc sản {reg} · {count} đoạn đường"),
            ("monsters", _) => format!("Tuyến farm quái · {count} đoạn đường"),
            ("minerals", _) => format!("Tuyến đào khoáng · {count} đoạn đường"),
            ("ingredients", _) => format!("Nguyên liệu nấu ăn / giả kim · {count} đoạn đường"),
            ("other", _) => format!("Tuyến phụ (Gỗ / Câu cá / Thành tựu) · {count} đoạn đường"),
            _ => format!("Tuyến BetterGI · {count} đoạn đường"),
        },
        "ja" => match (category, reg_str) {
            ("specialties", Some(reg)) => format!("{reg} 特産品 · {count}ルート"),
            ("monsters", _) => format!("魔物・素材ルート · {count}ルート"),
            ("minerals", _) => format!("鉱石採取ルート · {count}ルート"),
            ("ingredients", _) => format!("食材・錬金素材 · {count}ルート"),
            ("other", _) => format!("その他 (伐採・釣り・実績) · {count}ルート"),
            _ => format!("BetterGI ルート · {count}ルート"),
        },
        "ru" => match (category, reg_str) {
            ("specialties", Some(reg)) => format!("Диковинки: {reg} · {count} сегм."),
            ("monsters", _) => format!("Маршрут на врагов · {count} сегм."),
            ("minerals", _) => format!("Маршрут добычи руды · {count} сегм."),
            ("ingredients", _) => format!("Ингредиенты / алхимия · {count} сегм."),
            ("other", _) => format!("Прочее (дерево / рыбалка / достижения) · {count} сегм."),
            _ => format!("Маршрут BetterGI · {count} сегм."),
        },
        "zh-hans" => match (category, reg_str) {
            ("specialties", Some(reg)) => format!("{reg}特产 · {count} 段"),
            ("monsters", _) => format!("怪物材料路线 · {count} 段"),
            ("minerals", _) => format!("挖矿路线 · {count} 段"),
            ("ingredients", _) => format!("食材/炼金材料 · {count} 段"),
            ("other", _) => format!("其他（木材/钓鱼/成就）· {count} 段"),
            _ => format!("BetterGI 路线 · {count} 段"),
        },
        _ => match (category, reg_str) {
            ("specialties", Some(reg)) => format!("{reg} Local Specialty · {count} segments"),
            ("monsters", _) => format!("Monster Material Route · {count} segments"),
            ("minerals", _) => format!("Ore Mining Route · {count} segments"),
            ("ingredients", _) => format!("Cooking / Alchemy Ingredient · {count} segments"),
            ("other", _) => format!("Utility Route (Wood / Fishing / Achievements) · {count} segments"),
            _ => format!("BetterGI {category} route · {count} scripts"),
        },
    }
}

struct CatalogPackEntry {
    pack: CommunityRoutePack,
    search_extra: String,
    is_curated: bool,
    supported_map_ids: HashSet<i32>,
    tier: u8,
}

fn collect_oculi_catalog_entries(
    short: &str,
    label_entries: &[LabelIndexEntry],
    cache_dir: &Path,
) -> Vec<CatalogPackEntry> {
    OCULI_PACKS
        .iter()
        .map(|spec| {
            let icon_url = label_entries
                .iter()
                .find(|e| e.label_id == spec.primary_label_id)
                .map(|e| e.icon_url.clone())
                .unwrap_or_default();
            let mut supported_map_ids = HashSet::new();
            supported_map_ids.insert(spec.map_id);
            let web_url = format!(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/{}",
                spec.map_id
            );
            let pack = CommunityRoutePack {
                pack_id: spec.pack_id.to_owned(),
                source: "hoyolab_oculi".to_owned(),
                category: "oculi".to_owned(),
                title: spec.localized_title(short).to_owned(),
                subtitle: spec.localized_subtitle(short).to_owned(),
                author: "HoYoLAB Pins · TSP".to_owned(),
                map_id: spec.map_id,
                section_hint: spec.approx_count,
                source_url: web_url.clone(),
                share_url: None,
                cached: is_download_cached(cache_dir, "hoyolab_oculi", spec.pack_id, spec.map_id, short),
                orig_title: String::new(),
                icon_url,
                lang_badge: String::new(),
                web_url,
                has_branches: true,
            };
            let search_extra = format!(
                "{} {} {} {} {} {} {}",
                spec.title_en,
                spec.title_vi,
                spec.title_ja,
                spec.title_ru,
                spec.title_zh,
                spec.search_aliases,
                category_search_aliases("oculi")
            );
            CatalogPackEntry {
                pack,
                search_extra,
                is_curated: false,
                supported_map_ids,
                tier: 1,
            }
        })
        .collect()
}

fn collect_bgi_specialty_packs(
    paths: &[String],
    short: &str,
    label_entries: &[LabelIndexEntry],
    endpoints: &CommunityEndpoints,
    cache_dir: &Path,
) -> Vec<CatalogPackEntry> {
    const ROOT: &str = "repo/pathing/地方特产/";
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for p in paths {
        let Some(rest) = p.strip_prefix(ROOT) else {
            continue;
        };
        let Some((region, after_reg)) = rest.split_once('/') else {
            continue;
        };
        let Some((item_name, _)) = after_reg.split_once('/') else {
            continue;
        };
        if region.trim().is_empty() || item_name.trim().is_empty() {
            continue;
        }
        *counts
            .entry((region.trim().to_owned(), item_name.trim().to_owned()))
            .or_insert(0) += 1;
    }

    counts
        .into_iter()
        .map(|((region_zh, item_zh), count)| {
            let folder_rel = format!("{ROOT}{region_zh}/{item_zh}/");
            let encoded = encode_repo_url_path(&folder_rel);
            let resolved = resolve_bgi_item_label(&item_zh, short, label_entries);
            let map_id = region_to_map_id(&region_zh);
            let reg_loc = localize_region_zh(&region_zh, short);
            let title = if resolved.display == item_zh {
                format!("{item_zh} ({reg_loc})")
            } else {
                resolved.display.clone()
            };
            let pack = CommunityRoutePack {
                pack_id: format!("bgi_dir:{folder_rel}"),
                source: "bettergi".to_owned(),
                category: "specialties".to_owned(),
                title,
                subtitle: bgi_subtitle_text("specialties", count, Some(&region_zh), short),
                author: "BetterGI Community".to_owned(),
                map_id,
                section_hint: count,
                source_url: format!("{}/{encoded}", endpoints.github_raw_base.trim_end_matches('/')),
                share_url: None,
                cached: is_download_cached(
                    cache_dir,
                    "bettergi",
                    &format!("bgi_dir:{folder_rel}"),
                    map_id,
                    short,
                ),
                orig_title: if resolved.display != item_zh {
                    item_zh.clone()
                } else {
                    String::new()
                },
                icon_url: resolved.icon_url,
                lang_badge: String::new(),
                web_url: format!("{}/{encoded}", endpoints.github_web_base.trim_end_matches('/')),
                has_branches: true,
            };
            let search_extra = format!(
                "{} {} {} {} {}",
                item_zh,
                resolved.en_alias,
                region_search_aliases(&region_zh),
                bgi_item_extra_search_aliases(&item_zh),
                category_search_aliases("specialties")
            );
            let mut supported_map_ids = HashSet::new();
            supported_map_ids.insert(map_id);
            CatalogPackEntry {
                pack,
                search_extra,
                is_curated: false,
                supported_map_ids,
                tier: 3,
            }
        })
        .collect()
}

struct BgiFolderScanCtx<'a> {
    root_prefix: &'a str,
    category: &'a str,
    author: &'a str,
    short: &'a str,
    label_entries: &'a [LabelIndexEntry],
    endpoints: &'a CommunityEndpoints,
    cache_dir: &'a Path,
}

fn collect_bgi_folder_packs(paths: &[String], ctx: &BgiFolderScanCtx<'_>) -> Vec<CatalogPackEntry> {
    let mut counts: BTreeMap<String, (usize, HashMap<i32, usize>)> = BTreeMap::new();
    for p in paths {
        let Some(rest) = p.strip_prefix(ctx.root_prefix) else {
            continue;
        };
        let Some((subdir, _)) = rest.split_once('/') else {
            continue;
        };
        if subdir.trim().is_empty() {
            continue;
        }
        let detected = detect_map_id_in_path(p);
        let entry = counts.entry(subdir.to_owned()).or_insert_with(|| (0, HashMap::new()));
        entry.0 += 1;
        *entry.1.entry(detected).or_insert(0) += 1;
    }
    let tier = match ctx.category {
        "monsters" => 4,
        "minerals" => 5,
        "ingredients" => 6,
        "other" => 7,
        _ => 6,
    };
    counts
        .into_iter()
        .map(|(subdir, (count, map_hist))| {
            let folder_rel = format!("{}{subdir}/", ctx.root_prefix);
            let encoded = encode_repo_url_path(&folder_rel);
            let resolved = resolve_bgi_item_label(&subdir, ctx.short, ctx.label_entries);
            let title = resolved.display.clone();
            let supported_map_ids: HashSet<i32> = map_hist.keys().copied().collect();
            let map_id = map_hist
                .into_iter()
                .max_by(|(ma, ca), (mb, cb)| ca.cmp(cb).then_with(|| mb.cmp(ma)))
                .map(|(m, _)| m)
                .unwrap_or(2);
            let pack = CommunityRoutePack {
                pack_id: format!("bgi_dir:{folder_rel}"),
                source: "bettergi".to_owned(),
                category: ctx.category.to_owned(),
                title,
                subtitle: bgi_subtitle_text(ctx.category, count, None, ctx.short),
                author: ctx.author.to_owned(),
                map_id,
                section_hint: count,
                source_url: format!(
                    "{}/{encoded}",
                    ctx.endpoints.github_raw_base.trim_end_matches('/')
                ),
                share_url: None,
                cached: is_download_cached(
                    ctx.cache_dir,
                    "bettergi",
                    &format!("bgi_dir:{folder_rel}"),
                    map_id,
                    ctx.short,
                ),
                orig_title: if resolved.display != subdir {
                    subdir.clone()
                } else {
                    String::new()
                },
                icon_url: resolved.icon_url,
                lang_badge: String::new(),
                web_url: format!(
                    "{}/{encoded}",
                    ctx.endpoints.github_web_base.trim_end_matches('/')
                ),
                has_branches: true,
            };
            let search_extra = format!(
                "{} {} {} {}",
                subdir,
                resolved.en_alias,
                bgi_item_extra_search_aliases(&subdir),
                category_search_aliases(ctx.category)
            );
            CatalogPackEntry {
                pack,
                search_extra,
                is_curated: false,
                supported_map_ids,
                tier,
            }
        })
        .collect()
}

fn is_generic_hoyolab_title(title: &str) -> bool {
    let low = title.trim().to_ascii_lowercase();
    if matches!(low.as_str(), "" | "hoyolab route" | "harvest routes" | "routes" | "route") {
        return true;
    }
    let norm = normalize_search_text(title);
    matches!(
        norm.as_str(),
        "" | "tuyen duong hai"
            | "cac tuyen duong hai"
            | "cac tuyen hai"
            | "lo trinh hai"
            | "con duong hai"
            | "harvest routes"
            | "harvest route"
            | "routes"
            | "route"
            | "採集ルート"
            | "ルート"
            | "маршруты"
            | "маршрут"
            | "маршруты сбора"
    )
}

fn extract_hoyolab_item_prefix(subtitle: &str) -> Option<String> {
    let head = subtitle.split(['*', '×']).next()?.trim();
    if head.is_empty() || head.chars().count() > 48 {
        None
    } else {
        Some(head.to_owned())
    }
}

fn match_label_entry_for_hoyolab<'a>(
    entries: &'a [LabelIndexEntry],
    title: &str,
    subtitle: &str,
) -> Option<&'a LabelIndexEntry> {
    let hay = normalize_search_text(&format!("{title} {subtitle}"));
    if hay.is_empty() {
        return None;
    }
    let mut best: Option<(usize, &'a LabelIndexEntry)> = None;
    for entry in entries {
        for cand in [&entry.localized, &entry.en, &entry.zh] {
            let norm_c = normalize_search_text(cand);
            let char_len = norm_c.chars().count();
            if char_len < 3 {
                continue;
            }
            if hay.contains(&norm_c) && best.is_none_or(|(bl, _)| char_len > bl) {
                best = Some((char_len, entry));
            }
        }
    }
    best.map(|(_, e)| e)
}

fn fetch_hoyolab_catalog_packs_for_lang(
    client: &reqwest::blocking::Client,
    endpoints: &CommunityEndpoints,
    cache_dir: &Path,
    map_id: i32,
    h_lang: &str,
    lang_badge: &str,
    refresh: bool,
) -> CoreResult<Vec<CommunityRoutePack>> {
    let cache_file = format!("hoyolab_cat_{map_id}_{h_lang}.json");
    let raw = if !refresh && let Some(cached) = read_disk_cache(cache_dir, &cache_file, CACHE_TTL_SECS) {
        cached
    } else {
        let url = format!(
            "{}/v2/map/get_recommend_path?map_id={map_id}&app_sn=ys_obc&lang={h_lang}&page=1&size=30",
            endpoints.hoyolab_api_base.trim_end_matches('/')
        );
        let resp = http_get_json(
            client,
            &url,
            hoyolab_headers(false),
            MAX_JSON_BYTES,
            endpoints.allow_loopback,
        )?;
        let retcode = resp.get("retcode").and_then(Value::as_i64).unwrap_or(-1);
        if retcode != 0 {
            let msg = resp
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("HoYoLAB error");
            return Err(CoreError::Sync(format!("HoYoLAB retcode {retcode}: {msg}")));
        }
        write_disk_cache(cache_dir, &cache_file, &resp);
        resp
    };

    let list = raw
        .get("data")
        .and_then(|d| d.get("list"))
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::InvalidData("HoYoLAB recommend_path missing data.list".to_owned()))?;

    let mut out = Vec::new();
    for item in list {
        let Some(obj) = item.as_object() else { continue };
        let path_id = obj
            .get("path_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let share_url_str = obj
            .get("url")
            .and_then(Value::as_str)
            .map(sanitize_hoyolab_route_url)
            .filter(|s| !s.is_empty());
        let parsed_url = share_url_str.as_deref().and_then(parse_hoyolab_route_share_url);
        let share_id = obj
            .get("share_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_owned)
            .or_else(|| parsed_url.as_ref().map(|(_, s)| s.clone()))
            .unwrap_or_default();
        if path_id.is_empty() && share_id.is_empty() {
            continue;
        }
        let item_map_id = parsed_url.as_ref().map(|(m, _)| *m).unwrap_or(map_id);
        let subtitle = obj
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let mut title = obj
            .get("path_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| obj.get("name").and_then(Value::as_str).map(str::trim))
            .filter(|s| !s.is_empty())
            .unwrap_or("HoYoLAB Route")
            .to_owned();
        if is_generic_hoyolab_title(&title)
            && let Some(item_prefix) = extract_hoyolab_item_prefix(&subtitle)
        {
            title = format!("{item_prefix} — {title}");
        }
        let count = obj
            .get("point_cnt_without_trans")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let pack_id = format!("{path_id}|{share_id}");
        let cached = is_download_cached(cache_dir, "hoyolab", &pack_id, item_map_id, h_lang);
        let safe_web = share_url_str
            .as_deref()
            .filter(|u| u.starts_with("https://act.hoyolab.com/"))
            .unwrap_or("")
            .to_owned();
        out.push(CommunityRoutePack {
            pack_id,
            source: "hoyolab".to_owned(),
            category: "hoyolab".to_owned(),
            title,
            subtitle,
            author: "HoYoLAB Official".to_owned(),
            map_id: item_map_id,
            section_hint: count,
            source_url: format!(
                "{}/v2/map/spot_kind/get_share_map_spots",
                endpoints.hoyolab_api_base.trim_end_matches('/')
            ),
            share_url: share_url_str,
            cached,
            orig_title: String::new(),
            icon_url: String::new(),
            lang_badge: lang_badge.to_owned(),
            web_url: safe_web,
            has_branches: false,
        });
    }
    Ok(out)
}

fn fetch_hoyolab_catalog_packs(
    client: &reqwest::blocking::Client,
    endpoints: &CommunityEndpoints,
    cache_dir: &Path,
    map_id: i32,
    lang: &str,
    refresh: bool,
) -> CoreResult<Vec<CommunityRoutePack>> {
    let h_lang = normalize_hoyolab_lang(lang);
    let mut packs = fetch_hoyolab_catalog_packs_for_lang(
        client, endpoints, cache_dir, map_id, h_lang, "", refresh,
    )?;
    if h_lang != "en-us" && packs.len() < 5 {
        let mut seen: HashSet<String> = packs.iter().map(|p| p.pack_id.clone()).collect();
        if let Ok(en_packs) = fetch_hoyolab_catalog_packs_for_lang(
            client, endpoints, cache_dir, map_id, "en-us", "EN", refresh,
        ) {
            for p in en_packs {
                if seen.insert(p.pack_id.clone()) {
                    packs.push(p);
                }
            }
        }
    }
    Ok(packs)
}

/// Fetches the on-demand community route catalog (never bundled locally).
pub fn fetch_community_catalog(
    cache_dir: &Path,
    req: &CommunityCatalogRequest,
) -> CoreResult<CommunityCatalogResponse> {
    fetch_community_catalog_with_endpoints(cache_dir, req, &CommunityEndpoints::default())
}

fn fetch_community_catalog_with_endpoints(
    cache_dir: &Path,
    req: &CommunityCatalogRequest,
    endpoints: &CommunityEndpoints,
) -> CoreResult<CommunityCatalogResponse> {
    let client = build_blocking_client(endpoints.allow_loopback)?;
    let src = req.source.trim().to_ascii_lowercase();
    let cat = req.category.trim().to_ascii_lowercase();
    let norm_q = normalize_search_text(&req.query);
    let filter_map = req.map_id.filter(|&m| m > 0);
    let short = short_lang(Some(&req.lang));
    let h_lang = normalize_hoyolab_lang(&req.lang);

    let want_hoyolab = (src.is_empty() || src == "all" || src == "hoyolab")
        && (cat.is_empty() || cat == "all" || cat == "hoyolab");
    let want_oculi = (src.is_empty() || src == "all" || src == "hoyolab_oculi")
        && (cat.is_empty() || cat == "all" || cat == "oculi");
    let want_bgi = (src.is_empty() || src == "all" || src == "bettergi")
        && cat != "hoyolab"
        && cat != "oculi";

    let mut entries: Vec<CatalogPackEntry> = Vec::new();
    let mut hoyolab_error = None;
    let mut repo_error = None;

    let tree_paths = if want_bgi {
        let need_tree = cat.is_empty()
            || matches!(
                cat.as_str(),
                "all" | "specialties" | "monsters" | "minerals" | "ingredients" | "other"
            )
            || !norm_q.is_empty();
        if need_tree {
            match fetch_bgi_tree_paths(&client, endpoints, cache_dir, req.refresh) {
                Ok(p) => Some(p),
                Err(e) => {
                    repo_error = Some(e.to_string());
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    let need_labels = (want_bgi && tree_paths.is_some()) || want_hoyolab || want_oculi;
    let label_entries = if need_labels {
        fetch_multilang_label_index(&client, endpoints, cache_dir, short, req.refresh)
    } else {
        Vec::new()
    };

    if want_bgi {
        for spec in CURATED_BGI_PACKS {
            if !cat.is_empty() && cat != "all" && spec.category != cat {
                continue;
            }
            let mut supported_map_ids = HashSet::new();
            supported_map_ids.insert(spec.map_id);
            let section_hint = tree_paths
                .as_ref()
                .map(|paths| {
                    let mut count = 0usize;
                    for p in paths {
                        if p.starts_with(spec.repo_prefix) {
                            count += 1;
                            supported_map_ids.insert(detect_map_id_in_path(p));
                        }
                    }
                    count
                })
                .unwrap_or(0);
            if let Some(mid) = filter_map
                && spec.map_id != mid
                && !supported_map_ids.contains(&mid)
            {
                continue;
            }
            let (loc_title, loc_sub) = curated_localized_meta(spec, short);
            let encoded = encode_repo_url_path(spec.repo_prefix);
            let pack = CommunityRoutePack {
                pack_id: spec.pack_id.to_owned(),
                source: "bettergi".to_owned(),
                category: spec.category.to_owned(),
                title: loc_title.to_owned(),
                subtitle: loc_sub.to_owned(),
                author: spec.author.to_owned(),
                map_id: spec.map_id,
                section_hint,
                source_url: format!("{}/{encoded}", endpoints.github_raw_base.trim_end_matches('/')),
                share_url: None,
                cached: is_download_cached(cache_dir, "bettergi", spec.pack_id, spec.map_id, short),
                orig_title: String::new(),
                icon_url: String::new(),
                lang_badge: String::new(),
                web_url: format!("{}/{encoded}", endpoints.github_web_base.trim_end_matches('/')),
                has_branches: true,
            };
            let search_extra = format!(
                "{} {} {} {}",
                spec.title,
                spec.subtitle,
                if spec.map_id == 40 {
                    "nod krai nod-krai 挪德卡莱 ナド クライ"
                } else {
                    "teyvat"
                },
                category_search_aliases(spec.category)
            );
            entries.push(CatalogPackEntry {
                pack,
                search_extra,
                is_curated: true,
                supported_map_ids,
                tier: 0,
            });
        }

        if let Some(paths) = &tree_paths {
            let scan_all = cat.is_empty() || cat == "all";
            if cat == "specialties" || scan_all {
                entries.extend(collect_bgi_specialty_packs(
                    paths,
                    short,
                    &label_entries,
                    endpoints,
                    cache_dir,
                ));
            }
            if cat == "monsters" || scan_all {
                entries.extend(collect_bgi_folder_packs(
                    paths,
                    &BgiFolderScanCtx {
                        root_prefix: "repo/pathing/敌人与魔物/",
                        category: "monsters",
                        author: "BetterGI Community",
                        short,
                        label_entries: &label_entries,
                        endpoints,
                        cache_dir,
                    },
                ));
            }
            if cat == "minerals" || scan_all {
                entries.extend(collect_bgi_folder_packs(
                    paths,
                    &BgiFolderScanCtx {
                        root_prefix: "repo/pathing/矿物/",
                        category: "minerals",
                        author: "BetterGI Community",
                        short,
                        label_entries: &label_entries,
                        endpoints,
                        cache_dir,
                    },
                ));
            }
            if cat == "ingredients" || scan_all {
                entries.extend(collect_bgi_folder_packs(
                    paths,
                    &BgiFolderScanCtx {
                        root_prefix: "repo/pathing/食材与炼金/",
                        category: "ingredients",
                        author: "BetterGI Community",
                        short,
                        label_entries: &label_entries,
                        endpoints,
                        cache_dir,
                    },
                ));
            }
            if cat == "other" || scan_all {
                entries.extend(collect_bgi_folder_packs(
                    paths,
                    &BgiFolderScanCtx {
                        root_prefix: "repo/pathing/其他/",
                        category: "other",
                        author: "BetterGI Community",
                        short,
                        label_entries: &label_entries,
                        endpoints,
                        cache_dir,
                    },
                ));
            }
        }
    }

    if want_oculi {
        entries.extend(collect_oculi_catalog_entries(short, &label_entries, cache_dir));
    }

    if let Some(mid) = filter_map {
        entries.retain(|e| e.pack.map_id == mid || e.supported_map_ids.contains(&mid));
    }

    if want_hoyolab {
        let target_map = filter_map.unwrap_or(2);
        match fetch_hoyolab_catalog_packs(
            &client,
            endpoints,
            cache_dir,
            target_map,
            h_lang,
            req.refresh,
        ) {
            Ok(hl_packs) => {
                for mut p in hl_packs {
                    let mut extra = category_search_aliases("hoyolab").to_owned();
                    if let Some(matched) =
                        match_label_entry_for_hoyolab(&label_entries, &p.title, &p.subtitle)
                    {
                        extra.push(' ');
                        extra.push_str(&matched.zh);
                        extra.push(' ');
                        extra.push_str(&matched.en);
                        extra.push(' ');
                        extra.push_str(&matched.localized);
                        extra.push(' ');
                        extra.push_str(bgi_item_extra_search_aliases(&matched.zh));
                        if p.icon_url.is_empty() && !matched.icon_url.is_empty() {
                            p.icon_url = matched.icon_url.clone();
                        }
                    }
                    let mut supported_map_ids = HashSet::new();
                    supported_map_ids.insert(p.map_id);
                    entries.push(CatalogPackEntry {
                        search_extra: extra,
                        pack: p,
                        is_curated: false,
                        supported_map_ids,
                        tier: 2,
                    });
                }
            }
            Err(e) => hoyolab_error = Some(e.to_string()),
        }
    }

    let char_match = if !norm_q.is_empty() {
        match_character_query(&norm_q, short)
    } else {
        None
    };
    let search_hint = char_match.as_ref().map(|m| m.hint_label.clone());

    let mut all_packs: Vec<CommunityRoutePack> = if !norm_q.is_empty() {
        let query_tokens: Vec<String> = norm_q
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let hinted_cats = expand_query_category_hints(&norm_q);
        let mut scored: Vec<(i32, bool, u8, usize, CommunityRoutePack)> = Vec::new();
        for e in entries {
            let norm_title = normalize_search_text(&e.pack.title);
            let raw_hay = format!(
                "{} {} {} {} {} {} {}",
                e.pack.title,
                e.pack.subtitle,
                e.pack.orig_title,
                e.pack.author,
                e.pack.category,
                category_search_aliases(&e.pack.category),
                e.search_extra
            );
            let norm_hay = normalize_search_text(&raw_hay);
            let mut sc = score_pack_search(
                &e.pack,
                &norm_hay,
                &norm_title,
                &norm_q,
                &query_tokens,
                &hinted_cats,
            );
            if let Some(ref cm) = char_match {
                sc += score_character_material_match(&norm_hay, cm.material_terms);
            }
            if sc > 0 {
                scored.push((sc, e.is_curated, e.tier, e.pack.section_hint, e.pack));
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| a.4.title.cmp(&b.4.title))
        });
        scored.into_iter().map(|x| x.4).collect()
    } else {
        entries.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.is_curated.cmp(&a.is_curated))
                .then_with(|| a.pack.title.cmp(&b.pack.title))
        });
        entries.into_iter().map(|e| e.pack).collect()
    };

    let total_count = all_packs.len();
    let effective_limit = if req.limit == 0 {
        DEFAULT_CATALOG_PAGE_LIMIT
    } else {
        req.limit.clamp(1, MAX_CATALOG_PAGE_LIMIT)
    };
    let start = req.offset.min(total_count);
    let end = start.saturating_add(effective_limit).min(total_count);
    let has_more = end < total_count;
    let packs = all_packs.drain(start..end).collect();

    Ok(CommunityCatalogResponse {
        packs,
        total_count,
        has_more,
        search_hint,
        hoyolab_error,
        repo_error,
    })
}

fn is_safe_remote_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !s.contains("..")
}

struct BgiPackInfo {
    prefix: String,
    title: String,
    category: String,
    default_map: i32,
    raw_item_zh: Option<String>,
}

fn resolve_bgi_pack_info(pack_id: &str, short: &str) -> CoreResult<BgiPackInfo> {
    if let Some(spec) = CURATED_BGI_PACKS.iter().find(|s| s.pack_id == pack_id) {
        let (loc_title, _) = curated_localized_meta(spec, short);
        return Ok(BgiPackInfo {
            prefix: spec.repo_prefix.to_owned(),
            title: loc_title.to_owned(),
            category: spec.category.to_owned(),
            default_map: spec.map_id,
            raw_item_zh: None,
        });
    }
    let rel = pack_id.strip_prefix("bgi_dir:").ok_or_else(|| {
        CoreError::InvalidArgument(format!("Unknown BetterGI pack_id: {pack_id}"))
    })?;
    let clean = rel.trim();
    if clean.contains("..")
        || clean.contains('\\')
        || clean.chars().any(|c| c.is_control())
        || !(clean.starts_with("repo/pathing/")
            || ALLOWED_BGI_JS_PREFIXES.iter().any(|pfx| clean.starts_with(pfx)))
    {
        return Err(CoreError::InvalidArgument(
            "Invalid BetterGI directory pack_id".to_owned(),
        ));
    }
    let normalized = if clean.ends_with('/') {
        clean.to_owned()
    } else {
        format!("{clean}/")
    };
    let category = if normalized.starts_with("repo/pathing/地方特产/") {
        "specialties"
    } else if normalized.starts_with("repo/pathing/敌人与魔物/") {
        "monsters"
    } else if normalized.starts_with("repo/pathing/矿物/")
        || normalized.starts_with("repo/js/AbundantOre/")
        || normalized.starts_with("repo/js/LinneaMining/")
    {
        "minerals"
    } else if normalized.starts_with("repo/pathing/食材与炼金/") {
        "ingredients"
    } else if normalized.starts_with("repo/pathing/其他/")
        || normalized.starts_with("repo/js/AutoWoodcutting-Pathing/")
        || normalized.starts_with("repo/js/AutoFishingTeyvat/")
    {
        "other"
    } else if normalized.starts_with("repo/js/AutoArtifacts_A_B_Extra/")
        || normalized.starts_with("repo/js/AAA-Artifacts-Bulk-Supply/")
    {
        "artifacts"
    } else {
        "mora"
    }
    .to_owned();

    let default_map = normalized
        .strip_prefix("repo/pathing/地方特产/")
        .and_then(|r| r.split('/').next())
        .map(region_to_map_id)
        .unwrap_or_else(|| detect_map_id_in_path(&normalized));

    let raw_item = normalized
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("BetterGI Pack")
        .to_owned();

    Ok(BgiPackInfo {
        prefix: normalized,
        title: raw_item.clone(),
        category,
        default_map,
        raw_item_zh: Some(raw_item),
    })
}

fn is_low_efficiency_folder(subdir: &str) -> bool {
    subdir.starts_with("3-")
        || subdir.starts_with("9_0_")
        || subdir.starts_with("9_3_")
        || subdir.contains("低效")
        || subdir.contains("不跑")
}

fn is_recovery_filename(stem: &str) -> bool {
    stem.contains("（恢复）") || stem.contains("(恢复)") || stem.contains("恢复")
}

fn extract_spot_count_hint(stem: &str) -> usize {
    let bytes = stem.as_bytes();
    for (idx, ch) in stem.char_indices() {
        if ch == '个' || ch == '只' {
            let before = &stem[..idx];
            let digits: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(n) = digits.parse::<usize>()
                && n > 0
            {
                return n;
            }
        }
    }
    let _ = bytes;
    0
}

fn localize_bgi_branch_name(subdir: &str, short: &str) -> String {
    let clean = subdir.trim();
    if clean.starts_with("0-传奇") {
        return match short {
            "vi" => "Huyền thoại (600 Mora)".to_owned(),
            "ja" => "伝説精鋭 (600モラ)".to_owned(),
            "ru" => "Легендарные элитки (600 моры)".to_owned(),
            "zh-hans" => "传奇精英（600 摩拉）".to_owned(),
            _ => "Legend Elites (600 Mora)".to_owned(),
        };
    }
    if clean.starts_with("1-精英") {
        return match short {
            "vi" => "Tinh anh nhanh".to_owned(),
            "ja" => "高速精鋭".to_owned(),
            "ru" => "Быстрые элитки".to_owned(),
            "zh-hans" => "高速精英".to_owned(),
            _ => "Fast Elites".to_owned(),
        };
    }
    if clean.starts_with("2-收尾") {
        return match short {
            "vi" => "Dọn nốt".to_owned(),
            "ja" => "仕上げルート".to_owned(),
            "ru" => "Добор точек".to_owned(),
            "zh-hans" => "收尾路线".to_owned(),
            _ => "Finisher Spots".to_owned(),
        };
    }
    if clean.starts_with("0-汐酱") {
        return match short {
            "vi" => "Nhánh 汐 (Xi · Mặc định)".to_owned(),
            "ja" => "汐ルート (既定)".to_owned(),
            "ru" => "Ветка 汐 (Xi · осн.)".to_owned(),
            "zh-hans" => "汐线（默认）".to_owned(),
            _ => "Xi Line (Default)".to_owned(),
        };
    }
    if clean.starts_with("1-莫酱") {
        return match short {
            "vi" => "Nhánh 莫 (Mo · Thay thế)".to_owned(),
            "ja" => "莫ルート (代替)".to_owned(),
            "ru" => "Ветка 莫 (Mo · альт.)".to_owned(),
            "zh-hans" => "莫线（备选）".to_owned(),
            _ => "Mo Line (Alternative)".to_owned(),
        };
    }
    if clean == "普通98点1号线" {
        return match short {
            "vi" => "Tuyến 98 điểm #1 (Mặc định)".to_owned(),
            "ja" => "通常98ヶ所 1号線 (既定)".to_owned(),
            "ru" => "98 точек · Линия 1 (осн.)".to_owned(),
            "zh-hans" => "普通 98 点 1 号线（默认）".to_owned(),
            _ => "98-Spot Line 1 (Default)".to_owned(),
        };
    }
    if clean == "普通98点2号线" {
        return match short {
            "vi" => "Tuyến 98 điểm #2 (Thay thế)".to_owned(),
            "ja" => "通常98ヶ所 2号線 (代替)".to_owned(),
            "ru" => "98 точек · Линия 2 (альт.)".to_owned(),
            "zh-hans" => "普通 98 点 2 号线（备选）".to_owned(),
            _ => "98-Spot Line 2 (Alternative)".to_owned(),
        };
    }
    if clean == "高铁" {
        return match short {
            "vi" => "Tuyến Cao Tốc (Express)".to_owned(),
            "ja" => "高速ライン (Express)".to_owned(),
            "ru" => "Экспресс-линия".to_owned(),
            "zh-hans" => "高铁线".to_owned(),
            _ => "Express Line".to_owned(),
        };
    }
    if clean == "优先收尾路线" {
        return match short {
            "vi" => "Dọn nốt ưu tiên".to_owned(),
            "ja" => "優先仕上げルート".to_owned(),
            "ru" => "Приоритетный добор".to_owned(),
            "zh-hans" => "优先收尾路线".to_owned(),
            _ => "Priority Finisher".to_owned(),
        };
    }
    if clean == "额外" {
        return match short {
            "vi" => "Bổ sung (Extra)".to_owned(),
            "ja" => "追加スポット (Extra)".to_owned(),
            "ru" => "Доп. точки (Extra)".to_owned(),
            "zh-hans" => "额外点位".to_owned(),
            _ => "Extra Spots".to_owned(),
        };
    }
    if clean == "水晶块" {
        return match short {
            "vi" => "Mảnh Pha Lê".to_owned(),
            "ja" => "水晶の塊".to_owned(),
            "ru" => "Обломок кристалла".to_owned(),
            "zh-hans" => "水晶块".to_owned(),
            _ => "Crystal Chunk".to_owned(),
        };
    }
    if clean == "紫晶块" {
        return match short {
            "vi" => "Mảnh Tử Tinh".to_owned(),
            "ja" => "紫晶の塊".to_owned(),
            "ru" => "Кусок аметиста".to_owned(),
            "zh-hans" => "紫晶块".to_owned(),
            _ => "Amethyst Lump".to_owned(),
        };
    }
    if clean == "萃凝晶" {
        return match short {
            "vi" => "Tinh Thể Ngưng Tụ".to_owned(),
            "ja" => "萃凝晶".to_owned(),
            "ru" => "Кристалл конденсации".to_owned(),
            "zh-hans" => "萃凝晶".to_owned(),
            _ => "Condessence Crystal".to_owned(),
        };
    }
    if clean == "虹滴晶" {
        return match short {
            "vi" => "Tinh Thể Cầu Vồng".to_owned(),
            "ja" => "虹滴晶".to_owned(),
            "ru" => "Радужный кристалл".to_owned(),
            "zh-hans" => "虹滴晶".to_owned(),
            _ => "Rainbowdrop Crystal".to_owned(),
        };
    }
    if is_low_efficiency_folder(clean) {
        return match short {
            "vi" => "Hiệu suất thấp (Tùy chọn)".to_owned(),
            "ja" => "低効率ルート (任意)".to_owned(),
            "ru" => "Низкая отдача (опц.)".to_owned(),
            "zh-hans" => "低收益（可选）".to_owned(),
            _ => "Low Efficiency (Optional)".to_owned(),
        };
    }
    if clean.contains("飞萤") {
        return match short {
            "vi" => "Đom Đóm (Cicin)".to_owned(),
            "ja" => "飛蛍".to_owned(),
            "ru" => "Цицин".to_owned(),
            "zh-hans" => "飞萤".to_owned(),
            _ => "Cicin".to_owned(),
        };
    }
    if let Some((prefix_part, author_part)) = clean.split_once('@') {
        let prefix_loc = match prefix_part.trim() {
            "大剑" => match short {
                "vi" => "Trọng Kiếm",
                "ja" => "両手剣",
                "ru" => "Двуручное",
                "zh-hans" => "大剑",
                _ => "Claymore",
            },
            "单手剑" => match short {
                "vi" => "Kiếm Đơn",
                "ja" => "片手剣",
                "ru" => "Одноручное",
                "zh-hans" => "单手剑",
                _ => "Sword",
            },
            "钟离" => match short {
                "ja" => "鍾離",
                "ru" => "Чжун Ли",
                "zh-hans" => "钟离",
                _ => "Zhongli",
            },
            "迪希雅" => match short {
                "ja" => "ディシア",
                "ru" => "Дэхья",
                "zh-hans" => "迪希雅",
                _ => "Dehya",
            },
            "纳西妲" => match short {
                "ja" => "ナヒーダ",
                "ru" => "Нахида",
                "zh-hans" => "纳西妲",
                _ => "Nahida",
            },
            "坎蒂丝" => match short {
                "ja" => "キャンディス",
                "ru" => "Кандакия",
                "zh-hans" => "坎蒂丝",
                _ => "Candace",
            },
            "雷泽" => match short {
                "ja" => "レザー",
                "ru" => "Рэйзор",
                "zh-hans" => "雷泽",
                _ => "Razor",
            },
            "凝光" => match short {
                "ja" => "凝光",
                "ru" => "Нин Гуан",
                "zh-hans" => "凝光",
                _ => "Ningguang",
            },
            _ => "",
        };
        if !prefix_loc.is_empty() {
            return format!("{prefix_loc} (@{author_part})");
        }
        if short != "zh-hans" && contains_cjk(prefix_part) {
            return format!("@{author_part}");
        }
        return clean.to_owned();
    }
    if let Some(reg) = detect_region_in_text(clean) {
        return localize_region_zh(reg, short).to_owned();
    }
    if !contains_cjk(clean) {
        clean.to_owned()
    } else {
        match short {
            "vi" => "Nhánh phụ".to_owned(),
            "ja" => "サブルート".to_owned(),
            "ru" => "Ветка маршрута".to_owned(),
            "zh-hans" => clean.to_owned(),
            _ => "Route Variant".to_owned(),
        }
    }
}

fn localize_segment_label(
    stem: &str,
    idx_1based: usize,
    short: &str,
    branch_fallback: Option<&str>,
) -> String {
    let reg = detect_region_in_text(stem).map(|r| localize_region_zh(r, short));
    let count = extract_spot_count_hint(stem);
    let is_rec = is_recovery_filename(stem);
    let is_fin = stem.contains("收尾");
    let is_ext = stem.contains("额外");

    let base_name = reg
        .map(str::to_owned)
        .or_else(|| branch_fallback.map(str::to_owned))
        .unwrap_or_else(|| match short {
            "vi" => "Chặng".to_owned(),
            "ja" => "区間".to_owned(),
            "ru" => "Участок".to_owned(),
            "zh-hans" => "路段".to_owned(),
            _ => "Segment".to_owned(),
        });

    let mut tag_parts: Vec<&str> = Vec::new();
    if is_rec {
        tag_parts.push(match short {
            "vi" => "Hồi máu",
            "ja" => "回復",
            "ru" => "Лечение",
            "zh-hans" => "回血",
            _ => "Heal",
        });
    }
    if is_fin {
        tag_parts.push(match short {
            "vi" => "Dọn nốt",
            "ja" => "仕上げ",
            "ru" => "Добор",
            "zh-hans" => "收尾",
            _ => "Finisher",
        });
    }
    if is_ext {
        tag_parts.push(match short {
            "vi" => "Bổ sung",
            "ja" => "追加",
            "ru" => "Доп.",
            "zh-hans" => "额外",
            _ => "Extra",
        });
    }

    let count_str = if count > 0 {
        match short {
            "vi" => format!(" · {count} điểm"),
            "ja" => format!(" · {count}ヶ所"),
            "ru" => format!(" · {count} т."),
            "zh-hans" => format!(" · {count} 个点"),
            _ => format!(" · {count} spots"),
        }
    } else {
        String::new()
    };

    let tag_str = if tag_parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tag_parts.join(", "))
    };

    format!("#{idx_1based} · {base_name}{tag_str}{count_str}")
}

fn make_bgi_segment(
    rel: String,
    idx: usize,
    short: &str,
    branch_fallback: Option<&str>,
    br_default: bool,
) -> CommunityPackSegment {
    let (label, spot_count_hint, is_rec) = {
        let stem = rel
            .rsplit('/')
            .next()
            .and_then(|s| s.strip_suffix(".json"))
            .unwrap_or("segment");
        (
            localize_segment_label(stem, idx + 1, short, branch_fallback),
            extract_spot_count_hint(stem),
            is_recovery_filename(stem),
        )
    };
    CommunityPackSegment {
        rel_path: rel,
        label,
        spot_count_hint,
        is_recovery: is_rec,
        default_selected: br_default && !is_rec,
    }
}

fn build_bgi_branches(
    prefix: &str,
    matching_paths: &[String],
    short: &str,
) -> Vec<CommunityPackBranch> {
    let mut has_subdirs = false;
    for p in matching_paths {
        if let Some(rest) = p.strip_prefix(prefix)
            && rest.contains('/')
        {
            has_subdirs = true;
            break;
        }
    }

    if has_subdirs {
        let mut by_subdir: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut flat_files: Vec<String> = Vec::new();
        for p in matching_paths {
            let Some(rest) = p.strip_prefix(prefix) else {
                continue;
            };
            if let Some((subdir, _)) = rest.split_once('/') {
                by_subdir
                    .entry(subdir.to_owned())
                    .or_default()
                    .push(p.clone());
            } else {
                flat_files.push(p.clone());
            }
        }

        let keys: Vec<String> = by_subdir.keys().cloned().collect();
        let is_author_variants = keys.len() > 1
            && keys
                .iter()
                .all(|k| k.contains('@') && !is_low_efficiency_folder(k));
        let primary_variant = if is_author_variants {
            by_subdir
                .iter()
                .max_by(|(ka, va), (kb, vb)| va.len().cmp(&vb.len()).then_with(|| kb.cmp(ka)))
                .map(|(k, _)| k.clone())
        } else {
            None
        };

        let mut branches = Vec::new();
        for (subdir, mut paths) in by_subdir {
            paths.sort();
            let br_label = localize_bgi_branch_name(&subdir, short);
            let br_default = if let Some(ref primary) = primary_variant {
                &subdir == primary
            } else if prefix.contains("AutoHoeingOneDragon/") {
                !is_low_efficiency_folder(&subdir) && !subdir.starts_with("1-莫酱")
            } else if prefix.contains("AAA-Artifacts-Bulk-Supply/") {
                subdir == "普通98点1号线"
            } else {
                !is_low_efficiency_folder(&subdir)
            };
            let segments: Vec<CommunityPackSegment> = paths
                .into_iter()
                .enumerate()
                .map(|(idx, rel)| make_bgi_segment(rel, idx, short, Some(&br_label), br_default))
                .collect();
            let seg_count = segments.len();
            let effective_default = segments.iter().any(|s| s.default_selected);
            branches.push(CommunityPackBranch {
                branch_id: subdir,
                label: br_label,
                default_selected: effective_default,
                segment_count: seg_count,
                segments,
            });
        }

        if is_author_variants {
            branches.sort_by(|a, b| {
                b.default_selected
                    .cmp(&a.default_selected)
                    .then_with(|| b.segment_count.cmp(&a.segment_count))
                    .then_with(|| a.label.cmp(&b.label))
            });
        }

        if !flat_files.is_empty() {
            flat_files.sort();
            let lbl = match short {
                "vi" => "Chặng chính",
                "ja" => "メイン区間",
                "ru" => "Основные участки",
                "zh-hans" => "主要路段",
                _ => "Main Segments",
            }
            .to_owned();
            let segments: Vec<CommunityPackSegment> = flat_files
                .into_iter()
                .enumerate()
                .map(|(idx, rel)| make_bgi_segment(rel, idx, short, None, true))
                .collect();
            let seg_count = segments.len();
            branches.push(CommunityPackBranch {
                branch_id: "main".to_owned(),
                label: lbl,
                default_selected: segments.iter().any(|s| s.default_selected),
                segment_count: seg_count,
                segments,
            });
        }
        return branches;
    }

    // Flat files directly under prefix: group by detected region + separate recovery branch
    let mut by_group: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in matching_paths {
        let stem = p
            .rsplit('/')
            .next()
            .and_then(|s| s.strip_suffix(".json"))
            .unwrap_or("segment");
        let group_key = if is_recovery_filename(stem) {
            "__recovery__".to_owned()
        } else if let Some(reg) = detect_region_in_text(stem) {
            reg.to_owned()
        } else {
            "__general__".to_owned()
        };
        by_group.entry(group_key).or_default().push(p.clone());
    }

    let mut branches = Vec::new();
    for (group_key, mut paths) in by_group {
        paths.sort();
        let (br_label, br_default) = if group_key == "__recovery__" {
            (
                match short {
                    "vi" => "Hồi máu (Thất Thiên Thần Tượng)".to_owned(),
                    "ja" => "七天神像回復 (任意)".to_owned(),
                    "ru" => "Исцеление у Статуи (опц.)".to_owned(),
                    "zh-hans" => "七天神像回血（可选）".to_owned(),
                    _ => "Statue Healing (Optional)".to_owned(),
                },
                false,
            )
        } else if group_key == "__general__" {
            (
                match short {
                    "vi" => "Chặng chung".to_owned(),
                    "ja" => "一般ルート".to_owned(),
                    "ru" => "Общие участки".to_owned(),
                    "zh-hans" => "通用路段".to_owned(),
                    _ => "General Segments".to_owned(),
                },
                true,
            )
        } else {
            (localize_region_zh(&group_key, short).to_owned(), true)
        };

        let segments: Vec<CommunityPackSegment> = paths
            .into_iter()
            .enumerate()
            .map(|(idx, rel)| make_bgi_segment(rel, idx, short, Some(&br_label), br_default))
            .collect();
        let seg_count = segments.len();
        branches.push(CommunityPackBranch {
            branch_id: group_key,
            label: br_label,
            default_selected: br_default,
            segment_count: seg_count,
            segments,
        });
    }
    branches.sort_by(|a, b| b.default_selected.cmp(&a.default_selected).then_with(|| a.branch_id.cmp(&b.branch_id)));
    branches
}

fn default_selected_bgi_paths(branches: &[CommunityPackBranch], all_matching: &[String]) -> Vec<String> {
    let mut picked: Vec<String> = Vec::new();
    for br in branches {
        for seg in &br.segments {
            if seg.default_selected {
                picked.push(seg.rel_path.clone());
            }
        }
    }
    if picked.is_empty() {
        return all_matching.to_vec();
    }
    picked
}

struct OculiPartition {
    branches: Vec<CommunityPackBranch>,
    buckets: HashMap<String, Vec<GuideCandidatePin>>,
}

fn find_oculi_spec(pack_id: &str) -> CoreResult<&'static OculiPackSpec> {
    let id = pack_id.trim();
    OCULI_PACKS
        .iter()
        .find(|s| s.pack_id == id)
        .ok_or_else(|| CoreError::InvalidArgument(format!("Unknown Oculi pack_id: {id}")))
}

fn build_oculi_partition(
    pins: Vec<GuideCandidatePin>,
    map_id: i32,
    short: &str,
    db: Option<&MultimapDb>,
) -> OculiPartition {
    let mut surface: Vec<GuideCandidatePin> = Vec::new();
    let mut ug_by_floor: BTreeMap<i32, Vec<GuideCandidatePin>> = BTreeMap::new();
    for pin in pins {
        if let Some(fid) = pin.floor_id.filter(|&f| f > 0) {
            ug_by_floor.entry(fid).or_default().push(pin);
        } else {
            surface.push(pin);
        }
    }

    surface.sort_by(|a, b| {
        (a.lng + a.lat)
            .total_cmp(&(b.lng + b.lat))
            .then_with(|| a.lat.total_cmp(&b.lat))
            .then_with(|| a.lng.total_cmp(&b.lng))
            .then_with(|| a.id.cmp(&b.id))
    });

    let map_name = HoYoLABLabelCatalog::get_map_name(map_id, Some(short), "");
    let mut branches = Vec::new();
    let mut buckets: HashMap<String, Vec<GuideCandidatePin>> = HashMap::new();

    if !surface.is_empty() {
        let mut segs = Vec::new();
        for (idx, chunk) in surface.chunks(OCULI_SURFACE_BUCKET_SIZE).enumerate() {
            let rel_path = format!("sf:{idx}");
            let cnt = chunk.len();
            let label = match short {
                "vi" => format!("#{} · {map_name} · {cnt} điểm", idx + 1),
                "ja" => format!("#{} · {map_name} · {cnt}ヶ所", idx + 1),
                "ru" => format!("#{} · {map_name} · {cnt} т.", idx + 1),
                "zh-hans" => format!("#{} · {map_name} · {cnt} 个点", idx + 1),
                _ => format!("#{} · {map_name} · {cnt} pins", idx + 1),
            };
            segs.push(CommunityPackSegment {
                rel_path: rel_path.clone(),
                label,
                spot_count_hint: cnt,
                is_recovery: false,
                default_selected: true,
            });
            buckets.insert(rel_path, chunk.to_vec());
        }
        let br_label = match short {
            "vi" => "Mặt đất",
            "ja" => "地上",
            "ru" => "Поверхность",
            "zh-hans" => "地表",
            _ => "Surface",
        }
        .to_owned();
        let seg_count = segs.len();
        branches.push(CommunityPackBranch {
            branch_id: "surface".to_owned(),
            label: br_label,
            default_selected: true,
            segment_count: seg_count,
            segments: segs,
        });
    }

    if !ug_by_floor.is_empty() {
        let mut segs = Vec::new();
        for (fid, mut floor_pins) in ug_by_floor {
            floor_pins.sort_by_key(|p| p.id);
            let rel_path = format!("ug:{fid}");
            let cnt = floor_pins.len();
            let fl_name = db
                .and_then(|d| d.resolve_floor_label(map_id, fid))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Floor #{fid}"));
            let label = match short {
                "vi" => format!("{fl_name} · {cnt} điểm"),
                "ja" => format!("{fl_name} · {cnt}ヶ所"),
                "ru" => format!("{fl_name} · {cnt} т."),
                "zh-hans" => format!("{fl_name} · {cnt} 个点"),
                _ => format!("{fl_name} · {cnt} pins"),
            };
            segs.push(CommunityPackSegment {
                rel_path: rel_path.clone(),
                label,
                spot_count_hint: cnt,
                is_recovery: false,
                default_selected: true,
            });
            buckets.insert(rel_path, floor_pins);
        }
        let br_label = match short {
            "vi" => "Hang ngầm",
            "ja" => "地下",
            "ru" => "Подземелье",
            "zh-hans" => "地下",
            _ => "Underground",
        }
        .to_owned();
        let seg_count = segs.len();
        branches.push(CommunityPackBranch {
            branch_id: "underground".to_owned(),
            label: br_label,
            default_selected: true,
            segment_count: seg_count,
            segments: segs,
        });
    }

    OculiPartition { branches, buckets }
}

/// Previews branches and selectable segments of a community route pack (zero raw file downloads).
pub fn preview_community_pack(
    cache_dir: &Path,
    req: &CommunityPreviewRequest,
) -> CoreResult<CommunityPackPreview> {
    preview_community_pack_with_db(cache_dir, req, None)
}

/// Previews branches and selectable segments with optional `MultimapDb` floor-label enrichment.
pub fn preview_community_pack_with_db(
    cache_dir: &Path,
    req: &CommunityPreviewRequest,
    db: Option<&MultimapDb>,
) -> CoreResult<CommunityPackPreview> {
    preview_community_pack_with_db_and_endpoints(
        cache_dir,
        req,
        db,
        &CommunityEndpoints::default(),
    )
}

#[cfg(test)]
fn preview_community_pack_with_endpoints(
    cache_dir: &Path,
    req: &CommunityPreviewRequest,
    endpoints: &CommunityEndpoints,
) -> CoreResult<CommunityPackPreview> {
    preview_community_pack_with_db_and_endpoints(cache_dir, req, None, endpoints)
}

fn preview_community_pack_with_db_and_endpoints(
    cache_dir: &Path,
    req: &CommunityPreviewRequest,
    db: Option<&MultimapDb>,
    endpoints: &CommunityEndpoints,
) -> CoreResult<CommunityPackPreview> {
    let short = short_lang(Some(&req.lang));
    let src = req.source.trim().to_ascii_lowercase();
    if src == "hoyolab_oculi" {
        let spec = find_oculi_spec(&req.pack_id)?;
        let client = build_blocking_client(endpoints.allow_loopback)?;
        let index = load_or_build_hoyolab_guide_index(
            cache_dir,
            spec.map_id,
            true,
            Some(&client),
            endpoints,
        )
        .ok_or_else(|| {
            CoreError::Sync(format!(
                "Failed to load HoYoLAB pin catalog for map {}",
                spec.map_id
            ))
        })?;
        let label_set: HashSet<i32> = spec.label_ids.iter().copied().collect();
        let pins: Vec<GuideCandidatePin> = index
            .pins
            .iter()
            .filter(|p| label_set.contains(&p.label_id))
            .cloned()
            .collect();
        if pins.is_empty() {
            return Err(CoreError::InvalidData(format!(
                "No HoYoLAB pins found for {}",
                spec.pack_id
            )));
        }
        let part = build_oculi_partition(pins, spec.map_id, short, db);
        let total_segments: usize = part.branches.iter().map(|b| b.segment_count).sum();
        let default_selected_count: usize = part
            .branches
            .iter()
            .flat_map(|b| b.segments.iter())
            .filter(|s| s.default_selected)
            .count();
        return Ok(CommunityPackPreview {
            pack_id: req.pack_id.clone(),
            source: "hoyolab_oculi".to_owned(),
            title: spec.localized_title(short).to_owned(),
            map_id: spec.map_id,
            web_url: format!(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/{}",
                spec.map_id
            ),
            total_segments,
            default_selected_count,
            branches: part.branches,
        });
    }
    if src != "bettergi" {
        return Err(CoreError::InvalidArgument(
            "Segment preview is currently available for BetterGI and Oculi packs".to_owned(),
        ));
    }
    let info = resolve_bgi_pack_info(&req.pack_id, short)?;
    let client = build_blocking_client(endpoints.allow_loopback)?;
    let tree_paths = fetch_bgi_tree_paths(&client, endpoints, cache_dir, req.refresh)?;
    let mut matching: Vec<String> = tree_paths
        .into_iter()
        .filter(|p| p.starts_with(&info.prefix) && p.ends_with(".json"))
        .collect();
    matching.sort();

    if matching.is_empty() {
        return Err(CoreError::InvalidData(format!(
            "No BetterGI route scripts found under {}",
            info.prefix
        )));
    }

    let title = if let Some(ref item_zh) = info.raw_item_zh {
        let label_entries =
            fetch_multilang_label_index(&client, endpoints, cache_dir, short, req.refresh);
        resolve_bgi_item_label(item_zh, short, &label_entries).display
    } else {
        info.title.clone()
    };

    let branches = build_bgi_branches(&info.prefix, &matching, short);
    let total_segments: usize = branches.iter().map(|b| b.segment_count).sum();
    let default_selected_count: usize = branches
        .iter()
        .flat_map(|b| b.segments.iter())
        .filter(|s| s.default_selected)
        .count();

    let encoded = encode_repo_url_path(&info.prefix);
    Ok(CommunityPackPreview {
        pack_id: req.pack_id.clone(),
        source: "bettergi".to_owned(),
        title,
        map_id: req.map_id.filter(|&m| m > 0).unwrap_or(info.default_map),
        web_url: format!("{}/{encoded}", endpoints.github_web_base.trim_end_matches('/')),
        total_segments,
        default_selected_count,
        branches,
    })
}

fn translate_bgi_action_token(tok: &str, short: &str) -> Option<&'static str> {
    let low = tok.trim().to_ascii_lowercase();
    match low.as_str() {
        "walk" => Some(match short {
            "vi" => "Đi bộ",
            "ja" => "徒歩",
            "ru" => "Пешком",
            "zh-hans" => "步行",
            _ => "Walk",
        }),
        "run" => Some(match short {
            "vi" => "Chạy",
            "ja" => "走る",
            "ru" => "Бег",
            "zh-hans" => "奔跑",
            _ => "Run",
        }),
        "dash" => Some(match short {
            "vi" => "Lướt",
            "ja" => "ダッシュ",
            "ru" => "Рывок",
            "zh-hans" => "冲刺",
            _ => "Dash",
        }),
        "fly" => Some(match short {
            "vi" => "Lượn",
            "ja" => "滑翔",
            "ru" => "Планёр",
            "zh-hans" => "滑翔",
            _ => "Glide",
        }),
        "climb" => Some(match short {
            "vi" => "Leo trèo",
            "ja" => "登攀",
            "ru" => "Скалолазание",
            "zh-hans" => "攀爬",
            _ => "Climb",
        }),
        "swim" => Some(match short {
            "vi" => "Bơi",
            "ja" => "泳ぐ",
            "ru" => "Плавание",
            "zh-hans" => "游泳",
            _ => "Swim",
        }),
        "fight" | "combat_script" => Some(match short {
            "vi" => "Đánh quái",
            "ja" => "戦闘",
            "ru" => "Бой",
            "zh-hans" => "战斗",
            _ => "Combat",
        }),
        "mining" => Some(match short {
            "vi" => "Đào quặng",
            "ja" => "採掘",
            "ru" => "Добыча руды",
            "zh-hans" => "挖矿",
            _ => "Mine",
        }),
        "investigate" | "pick_around" => Some(match short {
            "vi" => "Điều tra / Nhặt",
            "ja" => "調査・回収",
            "ru" => "Осмотр / Сбор",
            "zh-hans" => "调查/拾取",
            _ => "Investigate",
        }),
        "nahida_collect" | "hydro_collect" | "anemo_collect" | "electro_collect"
        | "pyro_collect" => Some(match short {
            "vi" => "Nhặt nguyên liệu",
            "ja" => "採取",
            "ru" => "Сбор",
            "zh-hans" => "采集",
            _ => "Collect",
        }),
        "up_down_grab_leaf" => Some(match short {
            "vi" => "Dùng Ấn Tứ Diệp",
            "ja" => "クローバーマーク",
            "ru" => "Четырёхлистный символ",
            "zh-hans" => "四叶印",
            _ => "Four-Leaf Sigil",
        }),
        "exit_and_relogin" | "stop_flying" => None,
        _ => None,
    }
}

fn translate_bgi_note(note: &str, short: &str) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    for part in note.split('·') {
        if let Some(lbl) = translate_bgi_action_token(part, short)
            && !parts.contains(&lbl)
        {
            parts.push(lbl);
        }
    }
    parts.join(" · ")
}

/// Replaces the raw BetterGI codes of an imported route file (`dash`, `fly · nahida_collect`)
/// with readable text, as community downloads get. Text that holds no known code is kept, so a
/// route saved earlier with readable notes stays as it is.
pub fn localize_bettergi_stop_texts(doc: &mut RouteDocument, lang: &str) {
    if !doc.source.provider.eq_ignore_ascii_case("bettergi") {
        return;
    }
    let short = short_lang(Some(lang));
    for stop in doc.sections.iter_mut().flat_map(|sec| &mut sec.stops) {
        let note = translate_bgi_note(&stop.note, short);
        if !note.is_empty() {
            stop.note = note;
        }
        if stop.kind == RouteStopKind::Waypoint
            && translate_bgi_action_token(&stop.name, short).is_some()
        {
            // An empty name shows as the localized "Path Waypoint".
            stop.name.clear();
        } else if stop.kind == RouteStopKind::Collectible
            && let Some((base, code)) = stop.name.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
            && let Some(label) = translate_bgi_action_token(code, short)
        {
            stop.name = format!("{base} ({label})");
        }
    }
}

fn localized_stop_item_noun(category: &str, pack_title: &str, short: &str) -> String {
    match category {
        "artifacts" => match short {
            "vi" => "Điểm Di Vật".to_owned(),
            "ja" => "聖遺物ポイント".to_owned(),
            "ru" => "Точка артефактов".to_owned(),
            "zh-hans" => "圣遗物点".to_owned(),
            _ => "Artifact Spot".to_owned(),
        },
        "mora" => match short {
            "vi" => "Điểm Farm Mora".to_owned(),
            "ja" => "モラ討伐".to_owned(),
            "ru" => "Точка моры".to_owned(),
            "zh-hans" => "摩拉点".to_owned(),
            _ => "Mora Spot".to_owned(),
        },
        _ if !pack_title.trim().is_empty() => pack_title.trim().to_owned(),
        _ => match short {
            "vi" => "Mục tiêu".to_owned(),
            "ja" => "目標".to_owned(),
            "ru" => "Цель".to_owned(),
            "zh-hans" => "目标".to_owned(),
            _ => "Target".to_owned(),
        },
    }
}

fn localize_bettergi_route_doc(
    doc: &mut RouteDocument,
    pack_title: &str,
    category: &str,
    short: &str,
    segment_labels: &[String],
    db: Option<&MultimapDb>,
) {
    let tp_label = match short {
        "vi" => "Điểm Dịch Chuyển",
        "ja" => "ワープポイント",
        "ru" => "Точка телепортации",
        "zh-hans" => "传送锚点",
        _ => "Teleport Waypoint",
    };
    let wp_label = match short {
        "vi" => "Điểm dẫn hướng",
        "ja" => "経路ポイント",
        "ru" => "Путевая точка",
        "zh-hans" => "路径点",
        _ => "Path Waypoint",
    };
    let item_noun = localized_stop_item_noun(category, pack_title, short);
    let map_id = doc.map_id;
    let map_fallback = HoYoLABLabelCatalog::get_map_name(map_id, Some(short), &doc.map_name);

    let mut sec_collectible_counter = 0usize;
    for (sec_idx, sec) in doc.sections.iter_mut().enumerate() {
        let anchor_area = sec
            .anchor_teleport
            .as_ref()
            .and_then(|a| a.point_id.as_deref())
            .and_then(|pid| pid.parse::<i64>().ok())
            .and_then(|wp_id| {
                db.and_then(|d| d.waypoints_for_map(map_id).iter().find(|w| w.id == wp_id))
            })
            .and_then(|wp| HoYoLABLabelCatalog::known_area_name(wp.area_id, Some(short)));

        let floor_label = sec
            .anchor_teleport
            .as_ref()
            .filter(|a| a.is_underground && !a.floor_name.is_empty())
            .map(|a| a.floor_name.clone())
            .or_else(|| {
                sec.stops
                    .iter()
                    .find(|s| s.is_underground && !s.floor_name.is_empty())
                    .map(|s| s.floor_name.clone())
            });

        let c_count = sec.collectible_count();
        let base_label = segment_labels
            .get(sec_idx)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                let area = anchor_area.unwrap_or(map_fallback.as_str());
                match short {
                    "vi" => format!("Chặng {} · {area} · {c_count} điểm", sec_idx + 1),
                    "ja" => format!("区間 {} · {area} · {c_count}ヶ所", sec_idx + 1),
                    "ru" => format!("Участок {} · {area} · {c_count} т.", sec_idx + 1),
                    "zh-hans" => format!("第 {} 段 · {area} · {c_count} 个点", sec_idx + 1),
                    _ => format!("Section {} · {area} · {c_count} spots", sec_idx + 1),
                }
            });

        let mut clean_sec_name = base_label;
        if let Some(area) = anchor_area
            && !clean_sec_name.contains(area)
            && !clean_sec_name.contains("Mondstadt")
            && !clean_sec_name.contains("Liyue")
            && !clean_sec_name.contains("Inazuma")
            && !clean_sec_name.contains("Sumeru")
            && !clean_sec_name.contains("Fontaine")
            && !clean_sec_name.contains("Natlan")
            && !clean_sec_name.contains("Nod-Krai")
        {
            clean_sec_name = format!("{clean_sec_name} ({area})");
        }
        if let Some(fl) = floor_label
            && (matches!(short, "ja" | "zh-hans") || !contains_cjk(&fl))
            && !clean_sec_name.contains(&fl)
        {
            clean_sec_name = format!("{clean_sec_name} · {fl}");
        }
        sec.name = clean_sec_name;

        for stop in &mut sec.stops {
            match stop.kind {
                RouteStopKind::Teleport => {
                    if stop.name.trim().is_empty()
                        || stop.name == "Teleport Waypoint"
                        || contains_cjk(&stop.name)
                    {
                        stop.name = tp_label.to_owned();
                    }
                }
                RouteStopKind::Collectible => {
                    sec_collectible_counter += 1;
                    stop.name = format!("{item_noun} #{sec_collectible_counter}");
                }
                RouteStopKind::Waypoint => {
                    stop.name = wp_label.to_owned();
                }
            }

            if !stop.note.trim().is_empty() {
                stop.note = translate_bgi_note(&stop.note, short);
            }
        }
    }
}

fn update_download_progress(
    registry: Option<&DownloadProgressRegistry>,
    mut progress: CommunityDownloadProgress,
) {
    let Some(reg) = registry else {
        return;
    };
    let capped_id = truncate_utf8_bytes(progress.job_id.trim(), MAX_JOB_ID_BYTES).to_owned();
    if capped_id.is_empty() {
        return;
    }
    progress.job_id = capped_id.clone();
    if progress.title.len() > MAX_JOB_TITLE_BYTES {
        progress.title = truncate_utf8_bytes(&progress.title, MAX_JOB_TITLE_BYTES).to_owned();
    }
    if let Ok(mut guard) = reg.lock() {
        guard.insert(capped_id.clone(), progress);
        if guard.len() > MAX_PROGRESS_REGISTRY_ENTRIES {
            let mut finished_keys: Vec<String> = guard
                .iter()
                .filter(|(k, v)| v.finished && k.as_str() != capped_id.as_str())
                .map(|(k, _)| k.clone())
                .collect();
            for k in finished_keys.drain(..) {
                if guard.len() <= MAX_PROGRESS_REGISTRY_ENTRIES {
                    break;
                }
                guard.remove(&k);
            }
            if guard.len() > MAX_PROGRESS_REGISTRY_ENTRIES {
                let extra_keys: Vec<String> = guard
                    .keys()
                    .filter(|k| k.as_str() != capped_id.as_str())
                    .cloned()
                    .collect();
                for k in extra_keys {
                    if guard.len() <= MAX_PROGRESS_REGISTRY_ENTRIES {
                        break;
                    }
                    guard.remove(&k);
                }
            }
        }
    }
}

/// Downloads and parses a community route pack on demand (never static).
pub fn download_community_route(
    cache_dir: &Path,
    req: &CommunityDownloadRequest,
    db: Option<&MultimapDb>,
) -> CoreResult<RouteDocument> {
    download_community_route_detailed(cache_dir, req, db, None).map(|o| o.doc)
}

/// Downloads and parses a community route pack with live progress reporting and truncation metadata.
pub fn download_community_route_detailed(
    cache_dir: &Path,
    req: &CommunityDownloadRequest,
    db: Option<&MultimapDb>,
    progress: Option<&DownloadProgressRegistry>,
) -> CoreResult<CommunityDownloadOutcome> {
    download_community_route_with_endpoints(
        cache_dir,
        req,
        db,
        &CommunityEndpoints::default(),
        progress,
    )
}

fn download_community_route_with_endpoints(
    cache_dir: &Path,
    req: &CommunityDownloadRequest,
    db: Option<&MultimapDb>,
    endpoints: &CommunityEndpoints,
    progress: Option<&DownloadProgressRegistry>,
) -> CoreResult<CommunityDownloadOutcome> {
    let src = req.source.trim().to_ascii_lowercase();
    let short = short_lang(Some(&req.lang));
    let h_lang = if src == "bettergi" || src == "hoyolab_oculi" {
        short
    } else {
        normalize_hoyolab_lang(&req.lang)
    };
    let req_map = req.map_id.filter(|&m| m > 0).unwrap_or(2);
    let cache_key_map = if src == "bettergi" {
        req.map_id.filter(|&m| m > 0).unwrap_or_else(|| {
            resolve_bgi_pack_info(&req.pack_id, short)
                .map(|i| i.default_map)
                .unwrap_or(2)
        })
    } else if src == "hoyolab_oculi" {
        find_oculi_spec(&req.pack_id)
            .map(|s| s.map_id)
            .unwrap_or(req_map)
    } else {
        req_map
    };

    let job_id_capped = req
        .job_id
        .as_deref()
        .map(|s| truncate_utf8_bytes(s.trim(), MAX_JOB_ID_BYTES))
        .filter(|s| !s.is_empty());
    let job_id_owned = job_id_capped.unwrap_or_default().to_owned();
    let initial_title = truncate_utf8_bytes(
        req.title_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&req.pack_id),
        MAX_JOB_TITLE_BYTES,
    );

    let is_oculi = src == "hoyolab_oculi";
    let skip_disk_cache = is_oculi && !req.exclude_pin_ids.is_empty();
    let cache_fname =
        download_cache_filename(&src, &req.pack_id, cache_key_map, h_lang, &req.selected_paths);
    if !req.refresh
        && !skip_disk_cache
        && let Some(cached_val) = read_disk_cache(cache_dir, &cache_fname, CACHE_TTL_SECS)
        && let Ok(mut doc) = GhRouteJsonAdapter.parse(&cached_val, db)
    {
        if route_doc_needs_guide_enrichment(&doc) {
            let _ = enrich_route_doc_guide_pins_with_endpoints(
                cache_dir,
                &mut doc,
                Some(&req.pack_id),
                None,
                None,
                false,
                None,
                endpoints,
            );
        }
        if let Some(title) = req.title_override.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            doc.title = title.to_owned();
        }
        let secs = doc.sections.len();
        update_download_progress(
            progress,
            CommunityDownloadProgress {
                job_id: job_id_owned,
                title: doc.title.clone(),
                done: secs,
                total: secs,
                phase: "done".to_owned(),
                finished: true,
                error: None,
            },
        );
        return Ok(CommunityDownloadOutcome {
            doc,
            downloaded_files: secs,
            total_selected_files: secs,
            truncated_files: 0,
            total_pins_before_exclude: 0,
            excluded_pin_count: 0,
        });
    }

    let mut finish_guard = ProgressFinishGuard {
        registry: progress,
        job_id: job_id_owned.clone(),
        title: initial_title.to_owned(),
        done: 0,
        total: 1,
        finished: false,
        error: None,
    };

    update_download_progress(
        progress,
        CommunityDownloadProgress {
            job_id: job_id_owned.clone(),
            title: initial_title.to_owned(),
            done: 0,
            total: 1,
            phase: "tree".to_owned(),
            finished: false,
            error: None,
        },
    );

    let client = match build_blocking_client(endpoints.allow_loopback) {
        Ok(c) => c,
        Err(e) => {
            finish_guard.error = Some(e.to_string());
            return Err(e);
        }
    };

    let mut downloaded_files = 1usize;
    let mut total_selected_files = 1usize;
    let mut truncated_files = 0usize;
    let mut total_pins_before_exclude = 0usize;
    let mut excluded_pin_count = 0usize;

    let doc_res: CoreResult<RouteDocument> = match src.as_str() {
        "hoyolab_oculi" => {
            let spec = find_oculi_spec(&req.pack_id)?;
            let index = load_or_build_hoyolab_guide_index(
                cache_dir,
                spec.map_id,
                true,
                Some(&client),
                endpoints,
            )
            .ok_or_else(|| {
                CoreError::Sync(format!(
                    "Failed to load HoYoLAB pin catalog for map {}",
                    spec.map_id
                ))
            })?;
            let label_set: HashSet<i32> = spec.label_ids.iter().copied().collect();
            let raw_pins: Vec<GuideCandidatePin> = index
                .pins
                .iter()
                .filter(|p| label_set.contains(&p.label_id))
                .cloned()
                .collect();
            if raw_pins.is_empty() {
                return Err(CoreError::InvalidData(format!(
                    "No HoYoLAB pins found for {}",
                    spec.pack_id
                )));
            }

            let mut filtered_pins = if !req.selected_paths.is_empty() {
                let part = build_oculi_partition(raw_pins, spec.map_id, short, db);
                let mut seen = HashSet::new();
                let mut picked = Vec::new();
                for sel in &req.selected_paths {
                    let key = sel.trim();
                    let Some(bucket) = part.buckets.get(key) else {
                        return Err(CoreError::InvalidArgument(format!(
                            "Invalid Oculi segment path: {key}"
                        )));
                    };
                    if seen.insert(key.to_owned()) {
                        picked.extend(bucket.iter().cloned());
                    }
                }
                if picked.is_empty() {
                    return Err(CoreError::InvalidArgument(
                        "No valid Oculi segments selected".to_owned(),
                    ));
                }
                picked
            } else {
                raw_pins
            };

            total_pins_before_exclude = filtered_pins.len();
            if !req.exclude_pin_ids.is_empty() {
                let excluded_set: HashSet<i64> = req
                    .exclude_pin_ids
                    .iter()
                    .copied()
                    .filter(|&id| id > 0)
                    .collect();
                filtered_pins.retain(|p| !excluded_set.contains(&p.id));
                excluded_pin_count = total_pins_before_exclude.saturating_sub(filtered_pins.len());
            }

            if filtered_pins.is_empty() {
                if excluded_pin_count > 0 {
                    return Err(CoreError::InvalidData(format!(
                        "ALL_OCULI_MARKED: All {total_pins_before_exclude} pins in {} are already marked",
                        spec.title_en
                    )));
                }
                return Err(CoreError::InvalidData(format!(
                    "No HoYoLAB pins found for {}",
                    spec.pack_id
                )));
            }

            let label_entries = read_cached_bgi_label_index_any_lang(cache_dir);
            let pack_icon_url = label_entries
                .iter()
                .find(|e| e.label_id == spec.primary_label_id)
                .map(|e| e.icon_url.clone())
                .unwrap_or_default();
            let item_title = spec.localized_title(short);
            let pin_inputs: Vec<RoutePinInput> = filtered_pins
                .iter()
                .enumerate()
                .map(|(idx, p)| RoutePinInput {
                    id: p.id.to_string(),
                    lat: p.lat,
                    lng: p.lng,
                    name: format!("{item_title} #{}", idx + 1),
                    note: String::new(),
                    label_id: p.label_id,
                    floor_id: p.floor_id.map(|f| f.to_string()),
                    floor_name: String::new(),
                    is_underground: p.floor_id.is_some(),
                    img_url: String::new(),
                    icon_url: pack_icon_url.clone(),
                    is_custom: false,
                })
                .collect();

            let mut doc = build_route_doc_from_pins(
                item_title,
                spec.map_id,
                "hoyolab",
                &pin_inputs,
                BuildRouteFromPinsOptions {
                    optimize: true,
                    cluster_by_teleport: true,
                    max_stops_per_section: 12,
                },
                db,
            )?;

            let map_fallback = HoYoLABLabelCatalog::get_map_name(spec.map_id, Some(short), &doc.map_name);
            let mut stop_seq = 0usize;
            for (sec_idx, sec) in doc.sections.iter_mut().enumerate() {
                let area_or_map = sec
                    .area_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(map_fallback.as_str());
                let c_count = sec.collectible_count();
                let mut sec_name = match short {
                    "vi" => format!("Chặng {} · {area_or_map} · {c_count} điểm", sec_idx + 1),
                    "ja" => format!("区間 {} · {area_or_map} · {c_count}ヶ所", sec_idx + 1),
                    "ru" => format!("Участок {} · {area_or_map} · {c_count} т.", sec_idx + 1),
                    "zh-hans" => format!("第 {} 段 · {area_or_map} · {c_count} 个点", sec_idx + 1),
                    _ => format!("Section {} · {area_or_map} · {c_count} pins", sec_idx + 1),
                };
                if let Some(fl) = sec
                    .stops
                    .iter()
                    .find(|s| s.is_underground && !s.floor_name.is_empty())
                    .map(|s| s.floor_name.clone())
                    && !sec_name.contains(&fl)
                {
                    sec_name = format!("{sec_name} · {fl}");
                }
                sec.name = sec_name;
                for stop in &mut sec.stops {
                    if stop.kind == RouteStopKind::Collectible {
                        stop_seq += 1;
                        stop.name = format!("{item_title} #{stop_seq}");
                    }
                }
            }

            doc.source.provider = "hoyolab".to_owned();
            doc.source.path_id = Some(req.pack_id.clone());
            doc.source.share_url = Some(format!(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/{}",
                spec.map_id
            ));
            doc.source.author = Some("HoYoLAB Pins · TSP".to_owned());
            downloaded_files = doc.sections.len();
            total_selected_files = doc.sections.len();
            Ok(doc)
        }
        "hoyolab" => {
            let (raw_path_id, raw_share_id) = match req.pack_id.split_once('|') {
                Some((p, s)) => (p.trim(), s.trim()),
                None => ("", req.pack_id.trim()),
            };
            if !raw_path_id.is_empty() && !is_safe_remote_id(raw_path_id) {
                return Err(CoreError::InvalidArgument("Invalid HoYoLAB path_id".to_owned()));
            }
            if !is_safe_remote_id(raw_share_id) {
                return Err(CoreError::InvalidArgument("Invalid HoYoLAB share_id".to_owned()));
            }
            let url = format!(
                "{}/v2/map/spot_kind/get_share_map_spots?app_sn=ys_obc&lang={h_lang}",
                endpoints.hoyolab_api_base.trim_end_matches('/')
            );
            let body = json!({
                "share_id": raw_share_id,
                "path_id": raw_path_id,
                "map_id": req_map,
                "share_type": "path"
            });
            let resp = http_post_json(
                &client,
                &url,
                hoyolab_headers(true),
                &body,
                MAX_JSON_BYTES,
                endpoints.allow_loopback,
            )?;
            let retcode = resp.get("retcode").and_then(Value::as_i64).unwrap_or(-1);
            if retcode != 0 {
                let msg = resp
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("HoYoLAB error");
                return Err(CoreError::Sync(format!(
                    "HoYoLAB share spots retcode {retcode}: {msg}"
                )));
            }
            let mut parsed = HoYoLabRouteAdapter.parse(&resp, db)?;
            if parsed.source.share_url.is_none()
                && let Some(su) = req
                    .share_url
                    .as_deref()
                    .map(sanitize_hoyolab_route_url)
                    .filter(|s| !s.is_empty())
            {
                parsed.source.share_url = Some(su);
            }
            if parsed.source.path_id.is_none() && !raw_path_id.is_empty() {
                parsed.source.path_id = Some(raw_path_id.to_owned());
            }
            Ok(parsed)
        }
        "bettergi" => {
            let info = resolve_bgi_pack_info(&req.pack_id, short)?;
            let tree_paths = fetch_bgi_tree_paths(&client, endpoints, cache_dir, req.refresh)?;
            let mut all_under_prefix: Vec<String> = tree_paths
                .into_iter()
                .filter(|p| p.starts_with(&info.prefix) && p.ends_with(".json"))
                .collect();
            all_under_prefix.sort();

            if all_under_prefix.is_empty() {
                return Err(CoreError::InvalidData(format!(
                    "No BetterGI route scripts found under {}",
                    info.prefix
                )));
            }

            let pack_title = if let Some(ref item_zh) = info.raw_item_zh {
                if let Some(ov) = req
                    .title_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ov.to_owned()
                } else {
                    let entries =
                        fetch_multilang_label_index(&client, endpoints, cache_dir, short, false);
                    resolve_bgi_item_label(item_zh, short, &entries).display
                }
            } else {
                info.title.clone()
            };

            let branches = build_bgi_branches(&info.prefix, &all_under_prefix, short);
            let segment_label_map: HashMap<String, String> = branches
                .iter()
                .flat_map(|b| b.segments.iter())
                .map(|s| (s.rel_path.clone(), s.label.clone()))
                .collect();

            let mut matching: Vec<String> = if !req.selected_paths.is_empty() {
                let allowed_set: HashSet<&str> =
                    all_under_prefix.iter().map(String::as_str).collect();
                let mut seen = HashSet::new();
                let mut out = Vec::new();
                for raw in req.selected_paths.iter().take(HARD_MAX_BGI_FILES) {
                    let p = raw.trim();
                    if p.is_empty()
                        || p.contains("..")
                        || p.contains('\\')
                        || p.chars().any(|c| c.is_control())
                        || !p.starts_with(&info.prefix)
                        || !p.ends_with(".json")
                        || !allowed_set.contains(p)
                    {
                        return Err(CoreError::InvalidArgument(format!(
                            "Invalid selected segment path: {p}"
                        )));
                    }
                    if seen.insert(p.to_owned()) {
                        out.push(p.to_owned());
                    }
                }
                if out.is_empty() {
                    return Err(CoreError::InvalidArgument(
                        "No valid route segments selected".to_owned(),
                    ));
                }
                out
            } else {
                default_selected_bgi_paths(&branches, &all_under_prefix)
            };

            total_selected_files = matching.len();
            let file_cap = if req.max_files == 0 {
                DEFAULT_MAX_BGI_FILES
            } else {
                req.max_files.clamp(1, HARD_MAX_BGI_FILES)
            };
            if matching.len() > file_cap {
                truncated_files = matching.len() - file_cap;
                matching.truncate(file_cap);
            }

            let total_files = matching.len();
            finish_guard.title = truncate_utf8_bytes(&pack_title, MAX_JOB_TITLE_BYTES).to_owned();
            finish_guard.total = total_files;
            update_download_progress(
                progress,
                CommunityDownloadProgress {
                    job_id: job_id_owned.clone(),
                    title: pack_title.clone(),
                    done: 0,
                    total: total_files,
                    phase: "downloading".to_owned(),
                    finished: false,
                    error: None,
                },
            );

            let mut headers = HeaderMap::new();
            headers.insert(USER_AGENT, HeaderValue::from_static(COMMUNITY_UA));
            headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

            let mut parsed_docs: Vec<RouteDocument> = Vec::new();
            let mut per_section_labels: Vec<String> = Vec::new();
            let mut map_counts: HashMap<i32, usize> = HashMap::new();
            let mut approx_stops = 0usize;
            let mut first_rate_err: Option<CoreError> = None;
            let done_count = AtomicUsize::new(0);
            let mut stop_chunking = false;

            for (chunk_idx, chunk) in matching.chunks(PARALLEL_DOWNLOAD_THREADS).enumerate() {
                let chunk_base = chunk_idx * PARALLEL_DOWNLOAD_THREADS;
                let chunk_slots: Vec<Mutex<Option<CoreResult<Value>>>> =
                    (0..chunk.len()).map(|_| Mutex::new(None)).collect();
                let next_idx = AtomicUsize::new(0);
                let workers = chunk.len().clamp(1, PARALLEL_DOWNLOAD_THREADS);

                std::thread::scope(|scope| {
                    for _ in 0..workers {
                        let cli = client.clone();
                        let hdrs = headers.clone();
                        let raw_base = endpoints.github_raw_base.trim_end_matches('/');
                        let allow_lb = endpoints.allow_loopback;
                        let slots_ref = &chunk_slots;
                        let next_ref = &next_idx;
                        let done_ref = &done_count;
                        let pack_title_ref = &pack_title;
                        let job_id_ref = job_id_owned.as_str();
                        scope.spawn(move || {
                            loop {
                                let i = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                                if i >= chunk.len() {
                                    break;
                                }
                                let rel = &chunk[i];
                                let raw_cache_fname = raw_bgi_cache_filename(rel);
                                let val_res = if !req.refresh
                                    && let Some(cached) = read_disk_cache(
                                        cache_dir,
                                        &raw_cache_fname,
                                        CACHE_TTL_SECS,
                                    ) {
                                    Ok(cached)
                                } else {
                                    let raw_url =
                                        format!("{raw_base}/{}", encode_repo_url_path(rel));
                                    match http_get_json(
                                        &cli,
                                        &raw_url,
                                        hdrs.clone(),
                                        MAX_JSON_BYTES,
                                        allow_lb,
                                    ) {
                                        Ok(v) => {
                                            write_disk_cache(cache_dir, &raw_cache_fname, &v);
                                            Ok(v)
                                        }
                                        Err(e) => Err(map_github_error(e)),
                                    }
                                };
                                if let Ok(mut g) = slots_ref[i].lock() {
                                    *g = Some(val_res);
                                }
                                let cur_done = done_ref.fetch_add(1, AtomicOrdering::Relaxed) + 1;
                                update_download_progress(
                                    progress,
                                    CommunityDownloadProgress {
                                        job_id: job_id_ref.to_owned(),
                                        title: pack_title_ref.clone(),
                                        done: cur_done,
                                        total: total_files,
                                        phase: "downloading".to_owned(),
                                        finished: false,
                                        error: None,
                                    },
                                );
                            }
                        });
                    }
                });

                finish_guard.done = done_count.load(AtomicOrdering::Relaxed);
                for (local_i, rel) in chunk.iter().enumerate() {
                    let idx = chunk_base + local_i;
                    let slot_res = chunk_slots[local_i].lock().ok().and_then(|mut g| g.take());
                    let val = match slot_res {
                        Some(Ok(v)) => v,
                        Some(Err(e)) => {
                            if first_rate_err.is_none() && is_github_rate_limit_err(&e) {
                                first_rate_err = Some(e);
                            }
                            continue;
                        }
                        None => continue,
                    };
                    let parsed = BetterGiRouteAdapter.parse(&val, db);
                    drop(val);
                    if let Ok(d) = parsed {
                        let seg_stop_count: usize = d.sections.iter().map(|s| s.stops.len()).sum();
                        if approx_stops + seg_stop_count > MAX_ROUTE_NODES {
                            stop_chunking = true;
                            break;
                        }
                        let base_seg_lbl = segment_label_map
                            .get(rel)
                            .cloned()
                            .unwrap_or_else(|| {
                                let stem = rel
                                    .rsplit('/')
                                    .next()
                                    .and_then(|f| f.strip_suffix(".json"))
                                    .unwrap_or("segment");
                                localize_segment_label(stem, idx + 1, short, None)
                            });
                        approx_stops += seg_stop_count;
                        *map_counts.entry(d.map_id).or_insert(0) += 1;
                        let sub_count = d.sections.len();
                        for sub_i in 0..sub_count {
                            if sub_count == 1 {
                                per_section_labels.push(base_seg_lbl.clone());
                            } else {
                                per_section_labels
                                    .push(format!("{base_seg_lbl} ({}/{sub_count})", sub_i + 1));
                            }
                        }
                        parsed_docs.push(d);
                    }
                }
                if stop_chunking {
                    break;
                }
            }

            if parsed_docs.is_empty() {
                if let Some(rate_err) = first_rate_err {
                    return Err(rate_err);
                }
                return Err(CoreError::InvalidData(format!(
                    "No valid BetterGI pathing scripts decoded in {}",
                    info.prefix
                )));
            }

            downloaded_files = parsed_docs.len();
            let target_map = req.map_id.filter(|&m| m > 0).unwrap_or_else(|| {
                if map_counts.contains_key(&info.default_map) {
                    info.default_map
                } else {
                    map_counts
                        .into_iter()
                        .max_by_key(|(_, c)| *c)
                        .map(|(m, _)| m)
                        .unwrap_or(2)
                }
            });

            // Keep only section labels belonging to `target_map` (matching merge_route_documents filter)
            let mut filtered_labels: Vec<String> = Vec::new();
            let mut label_cursor = 0usize;
            for d in &parsed_docs {
                let sec_len = d.sections.len();
                if d.map_id == target_map && !d.sections.is_empty() {
                    filtered_labels.extend(
                        per_section_labels[label_cursor..label_cursor + sec_len].iter().cloned(),
                    );
                }
                label_cursor += sec_len;
            }

            let mut merged = merge_route_documents(&pack_title, parsed_docs, Some(target_map), db)?;
            localize_bettergi_route_doc(
                &mut merged,
                &pack_title,
                &info.category,
                short,
                &filtered_labels,
                db,
            );
            merged.source.path_id = Some(req.pack_id.clone());
            merged.source.share_url = Some(format!(
                "{}/{}",
                endpoints.github_web_base.trim_end_matches('/'),
                encode_repo_url_path(&info.prefix)
            ));
            Ok(merged)
        }
        _ => Err(CoreError::InvalidArgument(format!(
            "Unsupported community route source '{}'",
            req.source
        ))),
    };

    let mut doc = match doc_res {
        Ok(d) => d,
        Err(e) => {
            finish_guard.total = total_selected_files;
            finish_guard.error = Some(e.to_string());
            return Err(e);
        }
    };

    if route_doc_needs_guide_enrichment(&doc) {
        let _ = enrich_route_doc_guide_pins_with_endpoints(
            cache_dir,
            &mut doc,
            Some(&req.pack_id),
            None,
            None,
            false,
            None,
            endpoints,
        );
    }

    if !skip_disk_cache
        && let Ok(val) = doc.to_value()
    {
        write_disk_cache(cache_dir, &cache_fname, &val);
    }

    if let Some(title) = req.title_override.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        doc.title = title.to_owned();
    }
    doc.normalize_and_enrich(db);
    finish_guard.finished = true;
    update_download_progress(
        progress,
        CommunityDownloadProgress {
            job_id: job_id_owned,
            title: doc.title.clone(),
            done: downloaded_files,
            total: total_selected_files,
            phase: "done".to_owned(),
            finished: true,
            error: None,
        },
    );
    Ok(CommunityDownloadOutcome {
        doc,
        downloaded_files,
        total_selected_files,
        truncated_files,
        total_pins_before_exclude,
        excluded_pin_count,
    })
}

fn is_numeric_pin_id(id: &str) -> bool {
    let t = id.trim();
    !t.is_empty() && t.len() <= 24 && t.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` when `doc` has at least one `Collectible` stop without an inline image,
/// numeric HoYoLAB ID, or resolved `guide_pin_id`.
pub fn route_doc_needs_guide_enrichment(doc: &RouteDocument) -> bool {
    doc.sections.iter().flat_map(|s| &s.stops).any(|s| {
        s.kind == RouteStopKind::Collectible
            && s.guide_pin_id.is_none()
            && s.img_url.trim().is_empty()
            && !is_numeric_pin_id(&s.id)
    })
}

#[derive(Debug, Clone)]
struct GuideCandidatePin {
    id: i64,
    lat: f64,
    lng: f64,
    label_id: i32,
    floor_id: Option<i32>,
}

struct HoyolabGuidePointIndex {
    pins: Vec<GuideCandidatePin>,
    grid: Vec<((i32, i32), u32)>,
    parent_children: HashMap<i32, HashSet<i32>>,
}

type GuideIndexCacheKey = (PathBuf, i32);
type GuideIndexCacheVal = (u64, u64, u64, Arc<HoyolabGuidePointIndex>);
static HOYOLAB_GUIDE_INDEX_CACHE: OnceLock<Mutex<HashMap<GuideIndexCacheKey, GuideIndexCacheVal>>> =
    OnceLock::new();
static HOYOLAB_GUIDE_INDEX_CLOCK: AtomicUsize = AtomicUsize::new(1);

fn parse_i32_loose(v: &Value) -> Option<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
}

#[cfg(test)]
fn parse_i64_loose(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

#[cfg(test)]
fn parse_f64_loose(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

fn collect_descendant_label_ids(node: &Value, depth: usize, out: &mut HashSet<i32>) {
    if depth > 8 {
        return;
    }
    if let Some(id) = node.get("id").and_then(parse_i32_loose).filter(|&i| i > 0) {
        out.insert(id);
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for ch in children {
            collect_descendant_label_ids(ch, depth + 1, out);
        }
    }
}

impl HoyolabGuidePointIndex {
    fn finalize(
        pins: Vec<GuideCandidatePin>,
        mut grid: Vec<((i32, i32), u32)>,
        label_tree_env: Option<&Value>,
    ) -> Option<Self> {
        if pins.is_empty() {
            return None;
        }
        grid.sort_unstable_by_key(|&(cell, idx)| (cell, idx));

        let mut parent_children: HashMap<i32, HashSet<i32>> = HashMap::new();
        if let Some(tree_arr) = label_tree_env
            .and_then(|env| env.get("data").and_then(|d| d.get("tree")).or_else(|| env.get("tree")))
            .and_then(Value::as_array)
        {
            for cat in tree_arr {
                let mut child_ids = HashSet::new();
                if let Some(children) = cat.get("children").and_then(Value::as_array) {
                    for ch in children {
                        collect_descendant_label_ids(ch, 0, &mut child_ids);
                    }
                }
                if child_ids.is_empty() {
                    continue;
                }
                if let Some(cat_id) = cat.get("id").and_then(parse_i32_loose).filter(|&i| i > 0) {
                    parent_children
                        .entry(cat_id)
                        .or_default()
                        .extend(child_ids.iter().copied());
                }
                let name_low = cat
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if let Some(canon_id) = match name_low.as_str() {
                    "local specialties" => Some(HOYOLAB_PARENT_SPECIALTIES),
                    "ores" => Some(HOYOLAB_PARENT_ORES),
                    "enemies" => Some(HOYOLAB_PARENT_ENEMIES),
                    "experience" => Some(HOYOLAB_PARENT_EXPERIENCE),
                    "inventory / materials" => Some(HOYOLAB_PARENT_MATERIALS),
                    _ => None,
                } {
                    parent_children
                        .entry(canon_id)
                        .or_default()
                        .extend(child_ids.iter().copied());
                }
            }
        }

        Some(Self {
            pins,
            grid,
            parent_children,
        })
    }

    fn from_streamed_points(
        raw_points: &[RawHoyoPoint],
        label_tree_env: Option<&Value>,
    ) -> Option<Self> {
        let mut pins = Vec::with_capacity(raw_points.len());
        let mut grid: Vec<((i32, i32), u32)> = Vec::with_capacity(raw_points.len());
        for pt in raw_points {
            let Some(id) = pt.id.filter(|&v| v > 0) else {
                continue;
            };
            let Some(label_id) = pt.label_id.and_then(|v| i32::try_from(v).ok()).filter(|&v| v > 0) else {
                continue;
            };
            let Some(lng) = pt.x_pos else {
                continue;
            };
            let Some(lat) = pt.y_pos else {
                continue;
            };
            if !lat.is_finite() || !lng.is_finite() {
                continue;
            }
            let pg_floor = pt
                .point_group
                .as_ref()
                .and_then(|pg| pg.floor_id)
                .and_then(|f| i32::try_from(f).ok())
                .filter(|&f| f > 0);
            let ext_floor = pt
                .ext_floor_id
                .and_then(|f| i32::try_from(f).ok())
                .filter(|&f| f > 0);
            let floor_id = pg_floor.or(ext_floor);

            let Ok(idx) = u32::try_from(pins.len()) else {
                break;
            };
            pins.push(GuideCandidatePin {
                id,
                lat,
                lng,
                label_id,
                floor_id,
            });
            let cx = (lng / GUIDE_GRID_CELL_M).floor() as i32;
            let cy = (lat / GUIDE_GRID_CELL_M).floor() as i32;
            grid.push(((cx, cy), idx));
        }
        Self::finalize(pins, grid, label_tree_env)
    }

    #[cfg(test)]
    fn from_json(point_list_env: &Value, label_tree_env: Option<&Value>) -> Option<Self> {
        let data = point_list_env
            .get("data")
            .filter(|v| v.is_object())
            .unwrap_or(point_list_env);
        let raw_points = data
            .get("point_list")
            .and_then(Value::as_array)
            .or_else(|| point_list_env.as_array())?;

        let mut pins = Vec::with_capacity(raw_points.len());
        let mut grid: Vec<((i32, i32), u32)> = Vec::with_capacity(raw_points.len());
        for pt in raw_points {
            let Some(obj) = pt.as_object() else {
                continue;
            };
            let Some(id) = obj.get("id").and_then(parse_i64_loose).filter(|&v| v > 0) else {
                continue;
            };
            let Some(label_id) = obj.get("label_id").and_then(parse_i32_loose).filter(|&v| v > 0)
            else {
                continue;
            };
            let Some(lng) = obj.get("x_pos").and_then(parse_f64_loose) else {
                continue;
            };
            let Some(lat) = obj.get("y_pos").and_then(parse_f64_loose) else {
                continue;
            };
            if !lat.is_finite() || !lng.is_finite() {
                continue;
            }
            let pg_floor = obj
                .get("point_group")
                .and_then(Value::as_object)
                .and_then(|pg| pg.get("floor_id"))
                .and_then(parse_i32_loose)
                .filter(|&f| f > 0);
            let ext_floor = obj
                .get("ext_attrs_map")
                .and_then(Value::as_object)
                .and_then(|m| m.get("floor_id"))
                .and_then(parse_i32_loose)
                .filter(|&f| f > 0);
            let floor_id = pg_floor.or(ext_floor);

            let Ok(idx) = u32::try_from(pins.len()) else {
                break;
            };
            pins.push(GuideCandidatePin {
                id,
                lat,
                lng,
                label_id,
                floor_id,
            });
            let cx = (lng / GUIDE_GRID_CELL_M).floor() as i32;
            let cy = (lat / GUIDE_GRID_CELL_M).floor() as i32;
            grid.push(((cx, cy), idx));
        }
        Self::finalize(pins, grid, label_tree_env)
    }

    fn cell_slice(&self, cx: i32, cy: i32) -> &[((i32, i32), u32)] {
        let target = (cx, cy);
        let start = self.grid.partition_point(|&(cell, _)| cell < target);
        let rest = &self.grid[start..];
        let len = rest.partition_point(|&(cell, _)| cell == target);
        &rest[..len]
    }
}

fn file_mtime_epoch_secs(path: &Path) -> Option<u64> {
    ensure_no_reparse_in_path(path).ok()?;
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn guide_file_is_fresh(path: &Path, ttl_secs: u64) -> bool {
    file_mtime_epoch_secs(path)
        .is_some_and(|mtime| now_secs().saturating_sub(mtime) < ttl_secs)
}

fn read_cached_json_no_follow(path: &Path, max_bytes: usize) -> Option<Value> {
    let bytes = read_bytes_no_follow_bounded(path, max_bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_cached_guide_points_stream(path: &Path, max_bytes: usize) -> Option<Vec<RawHoyoPoint>> {
    ensure_no_reparse_in_path(path).ok()?;
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    if meta.len() > max_bytes as u64 {
        return None;
    }
    let file = open_file_no_follow_read(path).ok()?;
    let parsed: StreamedHoyoPoints =
        serde_json::from_reader(BufReader::new(file.take(max_bytes as u64))).ok()?;
    parsed.point_list
}

fn fetch_json_bytes_allowed(
    client: &reqwest::blocking::Client,
    url: &str,
    max_bytes: usize,
    allow_loopback: bool,
) -> Option<(Vec<u8>, Value)> {
    if !is_allowed_community_url(url, allow_loopback) {
        return None;
    }
    let resp = client.get(url).headers(hoyolab_headers(false)).send().ok()?;
    let bytes = read_limited_bytes(resp, max_bytes).ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(rc) = val.get("retcode").and_then(Value::as_i64)
        && rc != 0
    {
        return None;
    }
    Some((bytes, val))
}

fn fetch_guide_points_stream_allowed(
    client: &reqwest::blocking::Client,
    url: &str,
    max_bytes: usize,
    allow_loopback: bool,
) -> Option<(Vec<u8>, Vec<RawHoyoPoint>)> {
    if !is_allowed_community_url(url, allow_loopback) {
        return None;
    }
    const MAX_ATTEMPTS: usize = 2;
    for attempt in 0..MAX_ATTEMPTS {
        let mut req = client
            .get(url)
            .headers(hoyolab_headers(false))
            .timeout(Duration::from_secs(60));
        if attempt > 0 {
            req = req.header(CONNECTION, HeaderValue::from_static("close"));
        }
        if let Ok(resp) = req.send() {
            let status = resp.status();
            if !status.is_success() {
                if status != reqwest::StatusCode::REQUEST_TIMEOUT
                    && status != reqwest::StatusCode::TOO_MANY_REQUESTS
                    && !status.is_server_error()
                {
                    return None;
                }
            } else if let Ok(bytes) = read_limited_bytes(resp, max_bytes)
                && let Ok(parsed) = serde_json::from_slice::<StreamedHoyoPoints>(&bytes)
                && parsed.retcode.unwrap_or(0) == 0
                && let Some(pts) = parsed.point_list
            {
                return Some((bytes, pts));
            }
        }
        if attempt + 1 < MAX_ATTEMPTS {
            let delay = if cfg!(test) {
                Duration::from_millis(10)
            } else {
                Duration::from_millis(300)
            };
            std::thread::sleep(delay);
        }
    }
    None
}

fn load_or_build_hoyolab_guide_index(
    cache_dir: &Path,
    map_id: i32,
    allow_network: bool,
    client_opt: Option<&reqwest::blocking::Client>,
    endpoints: &CommunityEndpoints,
) -> Option<Arc<HoyolabGuidePointIndex>> {
    if map_id <= 0 {
        return None;
    }
    let effective_network = allow_network
        && !(endpoints.allow_loopback && endpoints.hoyolab_static_base == PROD_HOYOLAB_STATIC_BASE);

    let pt_path = cache_dir.join(format!("crossmap_hoyo_pts_map{map_id}_v1.json"));
    let tree_path = cache_dir.join(format!("crossmap_hoyo_tree_map{map_id}_v1.json"));

    let pt_fresh = guide_file_is_fresh(&pt_path, HOYOLAB_GUIDE_CACHE_TTL_SECS);
    let tree_fresh = guide_file_is_fresh(&tree_path, HOYOLAB_GUIDE_CACHE_TTL_SECS);

    if !endpoints.allow_loopback
        && let Some(pt_mtime) = file_mtime_epoch_secs(&pt_path)
    {
        let tree_mtime = file_mtime_epoch_secs(&tree_path).unwrap_or(0);
        let can_use_mem = !effective_network || (pt_fresh && (tree_fresh || tree_mtime > 0));
        if can_use_mem
            && let Ok(mut guard) = HOYOLAB_GUIDE_INDEX_CACHE
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
            && let Some((last_used, c_pt, c_tree, idx)) =
                guard.get_mut(&(cache_dir.to_path_buf(), map_id))
            && *c_pt == pt_mtime
            && *c_tree == tree_mtime
        {
            *last_used = HOYOLAB_GUIDE_INDEX_CLOCK.fetch_add(1, AtomicOrdering::Relaxed) as u64;
            return Some(Arc::clone(idx));
        }
    }

    let owned_client = if effective_network && client_opt.is_none() {
        build_blocking_client(endpoints.allow_loopback).ok()
    } else {
        None
    };
    let cli_ref = client_opt.or(owned_client.as_ref());

    let raw_points: Vec<RawHoyoPoint> = if !effective_network || pt_fresh {
        read_cached_guide_points_stream(&pt_path, MAX_HOYOLAB_GUIDE_POINTS_BYTES)?
    } else if let Some(cli) = cli_ref {
        let base = endpoints.hoyolab_static_base.trim_end_matches('/');
        let url = format!("{base}/v2/map/point/list?map_id={map_id}&app_sn=ys_obc&lang=en-us");
        if let Some((bytes, pts)) = fetch_guide_points_stream_allowed(
            cli,
            &url,
            MAX_HOYOLAB_GUIDE_POINTS_BYTES,
            endpoints.allow_loopback,
        ) {
            if create_dir_all_no_reparse(cache_dir).is_ok()
                && ensure_no_reparse_in_path(cache_dir).is_ok()
            {
                let _ = write_bytes_atomic(&pt_path, &bytes);
            }
            pts
        } else {
            read_cached_guide_points_stream(&pt_path, MAX_HOYOLAB_GUIDE_POINTS_BYTES)?
        }
    } else {
        read_cached_guide_points_stream(&pt_path, MAX_HOYOLAB_GUIDE_POINTS_BYTES)?
    };

    let tree_val: Option<Value> = if !effective_network || tree_fresh {
        read_cached_json_no_follow(&tree_path, MAX_TREE_JSON_BYTES)
    } else if let Some(cli) = cli_ref {
        let base = endpoints.hoyolab_static_base.trim_end_matches('/');
        let url = format!("{base}/v1/map/label/tree?map_id={map_id}&app_sn=ys_obc&lang=en-us");
        if let Some((bytes, val)) = fetch_json_bytes_allowed(
            cli,
            &url,
            MAX_TREE_JSON_BYTES,
            endpoints.allow_loopback,
        ) {
            if create_dir_all_no_reparse(cache_dir).is_ok()
                && ensure_no_reparse_in_path(cache_dir).is_ok()
            {
                let _ = write_bytes_atomic(&tree_path, &bytes);
            }
            Some(val)
        } else {
            read_cached_json_no_follow(&tree_path, MAX_TREE_JSON_BYTES)
        }
    } else {
        read_cached_json_no_follow(&tree_path, MAX_TREE_JSON_BYTES)
    };

    let built = Arc::new(HoyolabGuidePointIndex::from_streamed_points(
        &raw_points,
        tree_val.as_ref(),
    )?);
    if !endpoints.allow_loopback {
        let pt_mtime = file_mtime_epoch_secs(&pt_path).unwrap_or(0);
        let tree_mtime = file_mtime_epoch_secs(&tree_path).unwrap_or(0);
        if let Ok(mut guard) = HOYOLAB_GUIDE_INDEX_CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
        {
            while guard.len() >= MAX_GUIDE_INDEX_CACHE_MAPS {
                let Some(evict_key) = guard
                    .iter()
                    .min_by_key(|(_, (used, _, _, _))| *used)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                guard.remove(&evict_key);
            }
            let tick = HOYOLAB_GUIDE_INDEX_CLOCK.fetch_add(1, AtomicOrdering::Relaxed) as u64;
            guard.insert(
                (cache_dir.to_path_buf(), map_id),
                (tick, pt_mtime, tree_mtime, Arc::clone(&built)),
            );
        }
    }
    Some(built)
}

#[inline]
fn guide_candidate_cost(
    cand: &GuideCandidatePin,
    lat: f64,
    lng: f64,
    stop_floor_id: Option<i32>,
    anchor_floor_id: Option<i32>,
    allowed: &HashSet<i32>,
    max_radius: f64,
) -> Option<(f64, f64)> {
    if cand.id <= 0 || !allowed.contains(&cand.label_id) {
        return None;
    }
    if let Some(sfid) = stop_floor_id
        && cand.floor_id != Some(sfid)
    {
        return None;
    }
    let dist = (cand.lat - lat).hypot(cand.lng - lng);
    if !dist.is_finite() || dist > max_radius {
        return None;
    }
    let floor_penalty = if stop_floor_id.is_none() && cand.floor_id != anchor_floor_id {
        2.0
    } else {
        0.0
    };
    Some((dist + floor_penalty, dist))
}

fn collect_guide_candidates(
    index: &HoyolabGuidePointIndex,
    lat: f64,
    lng: f64,
    stop_floor_id: Option<i32>,
    anchor_floor_id: Option<i32>,
    allowed: &HashSet<i32>,
    max_radius: f64,
) -> Vec<(usize, f64)> {
    if allowed.is_empty() || !lat.is_finite() || !lng.is_finite() {
        return Vec::new();
    }
    let cx = (lng / GUIDE_GRID_CELL_M).floor() as i32;
    let cy = (lat / GUIDE_GRID_CELL_M).floor() as i32;
    let mut out = Vec::new();
    for dx in -1..=1 {
        for dy in -1..=1 {
            for &(_, idx_u32) in index.cell_slice(cx + dx, cy + dy) {
                let idx = idx_u32 as usize;
                if let Some((eff, _)) = guide_candidate_cost(
                    &index.pins[idx],
                    lat,
                    lng,
                    stop_floor_id,
                    anchor_floor_id,
                    allowed,
                    max_radius,
                ) {
                    out.push((idx, eff));
                }
            }
        }
    }
    out
}

fn find_best_guide_candidate<'a>(
    index: &'a HoyolabGuidePointIndex,
    lat: f64,
    lng: f64,
    stop_floor_id: Option<i32>,
    anchor_floor_id: Option<i32>,
    allowed: &HashSet<i32>,
    max_radius: f64,
) -> Option<&'a GuideCandidatePin> {
    if allowed.is_empty() || !lat.is_finite() || !lng.is_finite() {
        return None;
    }
    let cx = (lng / GUIDE_GRID_CELL_M).floor() as i32;
    let cy = (lat / GUIDE_GRID_CELL_M).floor() as i32;
    let mut best: Option<(f64, f64, &'a GuideCandidatePin)> = None;
    for dx in -1..=1 {
        for dy in -1..=1 {
            for &(_, idx_u32) in index.cell_slice(cx + dx, cy + dy) {
                let cand = &index.pins[idx_u32 as usize];
                let Some((eff, dist)) = guide_candidate_cost(
                    cand,
                    lat,
                    lng,
                    stop_floor_id,
                    anchor_floor_id,
                    allowed,
                    max_radius,
                ) else {
                    continue;
                };
                let better = match best {
                    None => true,
                    Some((best_eff, best_dist, best_pin)) => {
                        eff < best_eff
                            || ((eff - best_eff).abs() < 1e-9
                                && (dist < best_dist
                                    || ((dist - best_dist).abs() < 1e-9 && cand.id < best_pin.id)))
                    }
                };
                if better {
                    best = Some((eff, dist, cand));
                }
            }
        }
    }
    best.map(|(_, _, p)| p)
}

fn match_route_doc_guide_pins(
    doc: &mut RouteDocument,
    index: &HoyolabGuidePointIndex,
    label_entries: &[LabelIndexEntry],
    pack_id_hint: Option<&str>,
    category_hint: Option<&str>,
    raw_item_zh_hint: Option<&str>,
) -> usize {
    let effective_pack = pack_id_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| doc.source.path_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    let bgi_info = effective_pack.and_then(|pid| resolve_bgi_pack_info(pid, "en").ok());
    let effective_category = category_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| bgi_info.as_ref().map(|i| i.category.clone()));
    let effective_raw_zh = raw_item_zh_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| bgi_info.as_ref().and_then(|i| i.raw_item_zh.clone()));

    let mut primary = HashSet::new();
    let primary_radius: f64;
    let mut fallback: Option<(HashSet<i32>, f64)> = None;

    if doc.source.provider.eq_ignore_ascii_case("hoyolab") && bgi_info.is_none() {
        for sec in &doc.sections {
            for s in &sec.stops {
                if s.label_id > 0
                    && is_numeric_pin_id(&s.id)
                    && !gh_core::route_doc::TELEPORT_LABEL_IDS.contains(&s.label_id)
                {
                    primary.insert(s.label_id);
                }
            }
        }
        if !primary.is_empty() {
            primary_radius = 20.0;
        } else {
            for pid in [
                HOYOLAB_PARENT_SPECIALTIES,
                HOYOLAB_PARENT_ORES,
                HOYOLAB_PARENT_ENEMIES,
                HOYOLAB_PARENT_EXPERIENCE,
                HOYOLAB_PARENT_MATERIALS,
            ] {
                if let Some(children) = index.parent_children.get(&pid) {
                    primary.extend(children.iter().copied());
                }
            }
            primary.insert(HOYOLAB_LABEL_ARTIFACT);
            primary_radius = 12.0;
        }
    } else if effective_category.as_deref() == Some("artifacts")
        || effective_pack.is_some_and(|p| p.starts_with("bgi_artifacts_"))
    {
        primary.insert(HOYOLAB_LABEL_ARTIFACT);
        primary_radius = 20.0;
    } else if let Some(ref zh) = effective_raw_zh {
        let exact = resolve_bgi_target_label_ids(zh, label_entries);
        let is_combo_or_all = zh.contains('+')
            || zh.contains('＋')
            || zh.contains('、')
            || zh.contains("一条龙");
        let parent_id = match effective_category.as_deref() {
            Some("specialties") => Some(HOYOLAB_PARENT_SPECIALTIES),
            Some("minerals") => Some(HOYOLAB_PARENT_ORES),
            Some("monsters" | "mora") => Some(HOYOLAB_PARENT_ENEMIES),
            Some("ingredients") => Some(HOYOLAB_PARENT_MATERIALS),
            _ => None,
        };
        let parent_set = parent_id
            .and_then(|pid| index.parent_children.get(&pid))
            .filter(|s| !s.is_empty())
            .cloned();
        if !exact.is_empty() {
            primary = exact;
            primary_radius = match effective_category.as_deref() {
                Some("minerals" | "monsters" | "mora") => 25.0,
                _ => 20.0,
            };
            if (is_combo_or_all || effective_category.as_deref() == Some("monsters"))
                && let Some(pset) = parent_set
            {
                let fb_rad = if effective_category.as_deref() == Some("monsters") {
                    20.0
                } else {
                    18.0
                };
                fallback = Some((pset, fb_rad));
            }
        } else if let Some(pset) = parent_set {
            primary = pset;
            primary_radius = match effective_category.as_deref() {
                Some("specialties") => 18.0,
                _ => 25.0,
            };
        } else {
            return 0;
        }
    } else if matches!(effective_category.as_deref(), Some("mora" | "monsters")) {
        let Some(pset) = index
            .parent_children
            .get(&HOYOLAB_PARENT_ENEMIES)
            .filter(|s| !s.is_empty())
            .cloned()
        else {
            return 0;
        };
        primary = pset;
        primary_radius = 25.0;
    } else {
        return 0;
    }

    if primary.is_empty() {
        return 0;
    }

    let mut matched_count = 0usize;
    for sec in &mut doc.sections {
        let anchor_floor_id = sec
            .anchor_teleport
            .as_ref()
            .and_then(|a| a.floor_id.as_deref())
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&f| f > 0);
        let eligible: Vec<(usize, Option<i32>)> = sec
            .stops
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.kind == RouteStopKind::Collectible
                    && s.guide_pin_id.is_none()
                    && s.img_url.trim().is_empty()
                    && !is_numeric_pin_id(&s.id)
            })
            .map(|(idx, s)| {
                let sfid = s
                    .floor_id
                    .as_deref()
                    .and_then(|f| f.trim().parse::<i32>().ok())
                    .filter(|&f| f > 0);
                (idx, sfid)
            })
            .collect();
        if eligible.is_empty() {
            continue;
        }

        let mut assigned_pin_idx: Vec<Option<usize>> = vec![None; eligible.len()];
        let mut claimed_pins: HashSet<usize> = HashSet::new();

        // Pass 1: section-scoped 1-to-1 optimal bipartite matching on primary labels.
        let mut primary_edges: Vec<(usize, usize, f64)> = Vec::new();
        for (u, &(stop_idx, stop_floor_id)) in eligible.iter().enumerate() {
            let stop = &sec.stops[stop_idx];
            for (pin_idx, cost) in collect_guide_candidates(
                index,
                stop.lat,
                stop.lng,
                stop_floor_id,
                anchor_floor_id,
                &primary,
                primary_radius,
            ) {
                primary_edges.push((u, pin_idx, cost));
            }
        }
        if !primary_edges.is_empty() {
            for (u, (pin_idx, _)) in
                gh_core::map_bridge::solve_bipartite_one_to_one(&primary_edges, true)
            {
                assigned_pin_idx[u] = Some(pin_idx);
                claimed_pins.insert(pin_idx);
            }
        }

        // Pass 2: 1-to-1 optimal bipartite matching on fallback labels for remaining stops.
        if let Some((ref fb_labels, fb_rad)) = fallback {
            let mut fb_edges: Vec<(usize, usize, f64)> = Vec::new();
            for (u, &(stop_idx, stop_floor_id)) in eligible.iter().enumerate() {
                if assigned_pin_idx[u].is_some() {
                    continue;
                }
                let stop = &sec.stops[stop_idx];
                for (pin_idx, cost) in collect_guide_candidates(
                    index,
                    stop.lat,
                    stop.lng,
                    stop_floor_id,
                    anchor_floor_id,
                    fb_labels,
                    fb_rad,
                ) {
                    if !claimed_pins.contains(&pin_idx) {
                        fb_edges.push((u, pin_idx, cost));
                    }
                }
            }
            if !fb_edges.is_empty() {
                for (u, (pin_idx, _)) in
                    gh_core::map_bridge::solve_bipartite_one_to_one(&fb_edges, true)
                {
                    assigned_pin_idx[u] = Some(pin_idx);
                    claimed_pins.insert(pin_idx);
                }
            }
        }

        // Pass 3: cluster reuse fallback only for genuine excess stops sharing one HoYoLAB pin.
        for (u, &(stop_idx, stop_floor_id)) in eligible.iter().enumerate() {
            let stop = &mut sec.stops[stop_idx];
            if let Some(pin_idx) = assigned_pin_idx[u] {
                stop.guide_pin_id = Some(index.pins[pin_idx].id.to_string());
                matched_count += 1;
                continue;
            }
            let picked = find_best_guide_candidate(
                index,
                stop.lat,
                stop.lng,
                stop_floor_id,
                anchor_floor_id,
                &primary,
                primary_radius,
            )
            .or_else(|| {
                fallback.as_ref().and_then(|(fb_labels, fb_rad)| {
                    find_best_guide_candidate(
                        index,
                        stop.lat,
                        stop.lng,
                        stop_floor_id,
                        anchor_floor_id,
                        fb_labels,
                        *fb_rad,
                    )
                })
            });
            if let Some(best) = picked {
                stop.guide_pin_id = Some(best.id.to_string());
                matched_count += 1;
            }
        }
    }
    matched_count
}

#[allow(clippy::too_many_arguments)]
fn enrich_route_doc_guide_pins_with_endpoints(
    cache_dir: &Path,
    doc: &mut RouteDocument,
    pack_id_hint: Option<&str>,
    category_hint: Option<&str>,
    raw_item_zh_hint: Option<&str>,
    allow_network: bool,
    client_opt: Option<&reqwest::blocking::Client>,
    endpoints: &CommunityEndpoints,
) -> usize {
    if !route_doc_needs_guide_enrichment(doc) {
        return 0;
    }
    let effective_network = allow_network
        && !(endpoints.allow_loopback && endpoints.hoyolab_static_base == PROD_HOYOLAB_STATIC_BASE);
    let owned_client = if effective_network && client_opt.is_none() {
        build_blocking_client(endpoints.allow_loopback).ok()
    } else {
        None
    };
    let cli_ref = client_opt.or(owned_client.as_ref());

    let effective_pack = pack_id_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| doc.source.path_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    let bgi_info = effective_pack.and_then(|pid| resolve_bgi_pack_info(pid, "en").ok());
    let has_raw_zh = raw_item_zh_hint
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        || bgi_info
            .as_ref()
            .and_then(|i| i.raw_item_zh.as_deref())
            .is_some_and(|s| !s.trim().is_empty());

    let mut label_entries = read_cached_bgi_label_index_any_lang(cache_dir);
    if label_entries.is_empty()
        && has_raw_zh
        && effective_network
        && let Some(cli) = cli_ref
    {
        label_entries = fetch_multilang_label_index(cli, endpoints, cache_dir, "en", false);
    }

    let Some(index) = load_or_build_hoyolab_guide_index(
        cache_dir,
        doc.map_id,
        allow_network,
        cli_ref,
        endpoints,
    ) else {
        return 0;
    };

    match_route_doc_guide_pins(
        doc,
        &index,
        &label_entries,
        pack_id_hint,
        category_hint,
        raw_item_zh_hint,
    )
}

/// Auto-matches eligible route stops against HoYoLAB's public static map catalog (`point/list` +
/// `label/tree`), downloading missing/stale cache files on demand when permitted.
pub fn enrich_route_doc_guide_pins(
    cache_dir: &Path,
    doc: &mut RouteDocument,
    pack_id_hint: Option<&str>,
    category_hint: Option<&str>,
    raw_item_zh_hint: Option<&str>,
) -> usize {
    enrich_route_doc_guide_pins_with_endpoints(
        cache_dir,
        doc,
        pack_id_hint,
        category_hint,
        raw_item_zh_hint,
        true,
        None,
        &CommunityEndpoints::default(),
    )
}

/// Cache-only variant of [`enrich_route_doc_guide_pins`] (zero network I/O).
pub fn enrich_route_doc_guide_pins_cached_only(
    cache_dir: &Path,
    doc: &mut RouteDocument,
    pack_id_hint: Option<&str>,
    category_hint: Option<&str>,
    raw_item_zh_hint: Option<&str>,
) -> usize {
    enrich_route_doc_guide_pins_with_endpoints(
        cache_dir,
        doc,
        pack_id_hint,
        category_hint,
        raw_item_zh_hint,
        false,
        None,
        &CommunityEndpoints::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assert_test_listener;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gh_net_comm_routes_{label}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn spawn_mock_http<F>(handler: F) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>)
    where
        F: Fn(&str, &str) -> (u16, Value) + Send + Sync + 'static,
    {
        assert_test_listener("127.0.0.1", 0, 8765);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
        listener.set_nonblocking(false).ok();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let target = parts.next().unwrap_or("/");
                if method == "GET" && target == "/__stop" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
                    break;
                }
                hits_bg.fetch_add(1, Ordering::Relaxed);
                let body_part = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let (code, json_body) = handler(target, body_part);
                let payload = json_body.to_string();
                let resp = format!(
                    "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://127.0.0.1:{port}"), hits, handle)
    }

    fn stop_mock(base: &str, handle: std::thread::JoinHandle<()>) {
        let _ = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
            .get(format!("{base}/__stop"))
            .send();
        let _ = handle.join();
    }

    #[test]
    fn imported_bettergi_file_shows_readable_text_and_keeps_text_already_readable() {
        let raw = serde_json::json!({
            "info": { "name": "Mỏ sắt", "map_name": "Teyvat" },
            "positions": [
                { "x": -848.24, "y": 2128.02, "type": "teleport" },
                { "x": -880.0, "y": 2100.0, "type": "path", "move_mode": "dash" },
                { "x": -920.0, "y": 2060.0, "type": "path", "move_mode": "fly", "action": "stop_flying" },
                { "x": -960.0, "y": 2020.0, "type": "target", "move_mode": "walk", "action": "mining" },
            ]
        });
        let mut doc = gh_core::route_doc::parse_route_auto(&raw, None).unwrap();
        localize_bettergi_stop_texts(&mut doc, "vi");
        let texts: Vec<(String, String)> = doc.sections[0]
            .stops
            .iter()
            .skip(1)
            .map(|s| (s.name.clone(), s.note.clone()))
            .collect();
        let want = [("", "Lướt"), ("", "Lượn"), ("Mỏ sắt (Đào quặng)", "Đi bộ · Đào quặng")]
            .map(|(n, t)| (n.to_owned(), t.to_owned()));
        assert_eq!(texts, want);

        let before = doc.clone();
        localize_bettergi_stop_texts(&mut doc, "vi");
        assert_eq!(doc, before, "already readable text must stay");
    }

    #[test]
    fn url_allowlist_blocks_ssrf_http_wrong_host_and_traversal() {
        assert!(is_allowed_community_url(
            "https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v2/map/get_recommend_path?map_id=2",
            false
        ));
        assert!(is_allowed_community_url(
            "https://raw.githubusercontent.com/babalae/bettergi-scripts-list/main/repo/pathing/a.json",
            false
        ));
        assert!(is_allowed_community_url(
            "https://api.github.com/repos/babalae/bettergi-scripts-list/git/trees/main?recursive=1",
            false
        ));

        // Disallowed hosts, schemes, userinfo, traversal
        assert!(!is_allowed_community_url("http://sg-public-api.hoyolab.com/common/map_user/ys_obc/v2/map/get_recommend_path", false));
        assert!(!is_allowed_community_url("http://127.0.0.1:8765/shutdown", false));
        assert!(!is_allowed_community_url("http://169.254.169.254/latest/meta-data", false));
        assert!(!is_allowed_community_url("https://raw.githubusercontent.com/other/repo/main/x.json", false));
        assert!(!is_allowed_community_url("https://raw.githubusercontent.com/babalae/bettergi-scripts-list/main/../../etc/passwd", false));
        assert!(!is_allowed_community_url("https://user:pass@api.github.com/repos/babalae/bettergi-scripts-list/git/trees/main", false));
    }

    #[test]
    fn percent_encode_preserves_slashes_and_encodes_utf8_cjk() {
        let encoded = encode_repo_url_path("repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/spot 1.json");
        assert_eq!(
            encoded,
            "repo/js/AutoArtifacts_A_B_Extra/assets/%E7%8B%97%E7%B2%AEA%E7%BA%BF@Yang-z/spot%201.json"
        );
    }

    #[test]
    fn offline_bettergi_pack_download_merge_and_cache_hit() {
        let tmp = TempTestDir::new("bgi");
        let (base, hits, handle) = spawn_mock_http(|target, _| {
            if target.contains("/git/trees/main") {
                return (
                    200,
                    json!({
                        "truncated": false,
                        "tree": [
                            { "type": "blob", "path": "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/a1.json" },
                            { "type": "blob", "path": "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/a2.json" }
                        ]
                    }),
                );
            }
            if target.ends_with("/a1.json") {
                return (
                    200,
                    json!({
                        "info": { "name": "Art Spot 1", "author": "Yang-z", "map_name": "Teyvat" },
                        "positions": [
                            { "x": -100.0, "y": 200.0, "type": "teleport" },
                            { "x": -130.0, "y": 220.0, "type": "target", "action": "investigate" }
                        ]
                    }),
                );
            }
            if target.ends_with("/a2.json") {
                return (
                    200,
                    json!({
                        "info": { "name": "Art Spot 2", "author": "Yang-z", "map_name": "Teyvat" },
                        "positions": [
                            { "x": -500.0, "y": 400.0, "type": "teleport" },
                            { "x": -540.0, "y": 420.0, "type": "path" }
                        ]
                    }),
                );
            }
            (404, json!({"error": "not found"}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        let out = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                map_id: Some(2),
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("offline bgi download");
        let doc = out.doc;
        assert_eq!(doc.sections.len(), 2);
        assert_eq!(doc.total_collectibles(), 2);
        let hits_after_first = hits.load(Ordering::Relaxed);
        assert_eq!(hits_after_first, 3); // tree + a1 + a2

        // Second call must hit disk cache with zero HTTP calls
        let cached = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                map_id: Some(2),
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("cache hit");
        assert_eq!(cached.doc.sections.len(), 2);
        assert_eq!(hits.load(Ordering::Relaxed), hits_after_first);

        stop_mock(&base, handle);
    }

    #[test]
    fn offline_hoyolab_recommend_catalog_and_post_detail_parse() {
        let tmp = TempTestDir::new("hl");
        let (base, hits, handle) = spawn_mock_http(|target, body| {
            if target.contains("/v2/map/get_recommend_path") {
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "message": "OK",
                        "data": {
                            "list": [
                                {
                                    "path_id": "p123",
                                    "path_name": "Starfell Route",
                                    "content": "Mora & Fodder * 12",
                                    "point_cnt_without_trans": 12,
                                    "url": "https://act.hoyolab.com/ys/app/interactive-map/index.html?bbs_presentation_style=no_header&utm_source=hoyolab&lang=zh-cn&bbs_theme=dark#/map/2?share_id=sid999&lang=zh-cn&share_type=path"
                                }
                            ]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/spot_kind/get_share_map_spots") {
                assert!(body.contains("sid999") && body.contains("p123"));
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "message": "OK",
                        "data": {
                            "path": {
                                "name": "Starfell Route",
                                "sections": [{
                                    "name": "Part 1",
                                    "system_points": [
                                        { "id": 1001, "label_id": 3, "x_pos": 10.0, "y_pos": 20.0 },
                                        { "id": 1002, "label_id": 17, "x_pos": 40.0, "y_pos": 50.0, "point_name": "Chest" }
                                    ],
                                    "relations": [
                                        { "point1": { "id": 1001, "point_type": 1 }, "point2": { "id": 1002, "point_type": 1 } }
                                    ]
                                }]
                            }
                        }
                    }),
                );
            }
            (404, json!({"retcode": -1}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        let cat = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "hoyolab".to_owned(),
                map_id: Some(2),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("hoyolab catalog");
        assert_eq!(cat.packs.len(), 1);
        assert_eq!(cat.packs[0].pack_id, "p123|sid999");
        let sanitized_url = cat.packs[0].share_url.as_deref().unwrap_or("");
        assert!(
            !sanitized_url.to_ascii_lowercase().contains("lang="),
            "expected lang=zh-cn stripped from share_url, got {sanitized_url}"
        );
        assert!(sanitized_url.contains("bbs_theme=dark"));
        assert!(sanitized_url.contains("#/map/2?share_id=sid999&share_type=path"));
        assert_eq!(cat.packs[0].web_url, sanitized_url);
        assert_eq!(
            sanitize_hoyolab_route_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=zh-cn#/map/2?share_id=abc"
            ),
            "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=abc"
        );

        let out = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab".to_owned(),
                pack_id: "p123|sid999".to_owned(),
                map_id: Some(2),
                lang: "vi".to_owned(),
                share_url: cat.packs[0].share_url.clone(),
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("hoyolab route download");
        let doc = out.doc;
        assert_eq!(doc.source.provider, "hoyolab");
        assert_eq!(doc.total_collectibles(), 1);
        assert!(hits.load(Ordering::Relaxed) >= 2);

        stop_mock(&base, handle);
    }

    #[test]
    fn multilingual_catalog_label_tree_search_preview_and_parallel_localized_download() {
        let tmp = TempTestDir::new("multilang");
        let (base, hits, handle) = spawn_mock_http(|target, _| {
            if target.contains("/git/trees/main") {
                return (
                    200,
                    json!({
                        "truncated": false,
                        "tree": [
                            { "type": "blob", "path": "repo/pathing/地方特产/蒙德/蒲公英籽/蒲公英籽@Alice/01-蒙德-蒲公英籽-9个.json" },
                            { "type": "blob", "path": "repo/pathing/地方特产/蒙德/蒲公英籽/蒲公英籽@Alice/02-蒙德-蒲公英籽-6个.json" },
                            { "type": "blob", "path": "repo/pathing/地方特产/蒙德/蒲公英籽/蒲公英籽@Bob/01-蒙德-蒲公英籽-4个.json" },
                            { "type": "blob", "path": "repo/pathing/地方特产/挪德卡莱/冬凌草/01-挪德卡莱-冬凌草-5个.json" },
                            { "type": "blob", "path": "repo/pathing/敌人与魔物/飘浮灵/01-稻妻-飘浮灵-8只.json" },
                            { "type": "blob", "path": "repo/pathing/矿物/水晶块/01-璃月-水晶块-12个.json" },
                            { "type": "blob", "path": "repo/pathing/锄地专区/精英400@汐/0-传奇/01-传奇-6个.json" },
                            { "type": "blob", "path": "repo/pathing/锄地专区/精英400@汐/3-低效/99-低效-2个.json" },
                            { "type": "blob", "path": "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/（恢复）狗粮-璃月.json" },
                            { "type": "blob", "path": "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/狗粮-枫丹-苍晶区-9个.json" }
                        ]
                    }),
                );
            }
            if target.contains("/v1/map/label/tree") {
                if target.contains("lang=zh-cn") {
                    return (
                        200,
                        json!({
                            "retcode": 0,
                            "data": {
                                "tree": [
                                    { "id": 100, "name": "特产", "children": [
                                        { "id": 101, "name": "蒲公英籽", "icon": "https://upload-os-bbs.hoyolab.com/dandelion.png" },
                                        { "id": 102, "name": "冬凌草", "icon": "https://upload-os-bbs.hoyolab.com/winter_icelea.png" }
                                    ]},
                                    { "id": 200, "name": "矿物", "children": [
                                        { "id": 201, "name": "水晶块", "icon": "https://upload-os-bbs.hoyolab.com/crystal.png" }
                                    ]}
                                ]
                            }
                        }),
                    );
                }
                if target.contains("lang=vi-vn") {
                    return (
                        200,
                        json!({
                            "retcode": 0,
                            "data": {
                                "tree": [
                                    { "id": 101, "name": "Hạt Bồ Công Anh", "icon": "https://upload-os-bbs.hoyolab.com/dandelion.png" },
                                    { "id": 102, "name": "Thảo Băng Đông", "icon": "https://upload-os-bbs.hoyolab.com/winter_icelea.png" },
                                    { "id": 201, "name": "Mảnh Pha Lê" }
                                ]
                            }
                        }),
                    );
                }
                if target.contains("lang=ja-jp") {
                    return (
                        200,
                        json!({
                            "retcode": 0,
                            "data": {
                                "tree": [
                                    { "id": 101, "name": "蒲公英の種", "icon": "https://upload-os-bbs.hoyolab.com/dandelion.png" },
                                    { "id": 201, "name": "水晶の塊" }
                                ]
                            }
                        }),
                    );
                }
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "tree": [
                                { "id": 101, "name": "Dandelion Seed", "icon": "https://upload-os-bbs.hoyolab.com/dandelion.png" },
                                { "id": 102, "name": "Winter Icelea" },
                                { "id": 201, "name": "Crystal Chunk" }
                            ]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/get_recommend_path") {
                return (200, json!({ "retcode": 0, "data": { "list": [] } }));
            }
            if target.ends_with(".json") {
                return (
                    200,
                    json!({
                        "info": { "name": "01-枫丹-苍晶区-9个", "author": "Test", "map_name": "Teyvat" },
                        "positions": [
                            { "x": -100.0, "y": 200.0, "type": "teleport", "move_mode": "walk" },
                            { "x": -140.0, "y": 230.0, "type": "target", "action": "nahida_collect", "move_mode": "fly" }
                        ]
                    }),
                );
            }
            (404, json!({}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        let client = build_blocking_client(true).unwrap();
        let zh = fetch_multilang_label_index(&client, &endpoints, tmp.path(), "zh-hans", true);
        assert_eq!(hits.load(Ordering::Relaxed), 2, "fetch zh-cn and en-us once each");
        assert!(zh.iter().any(|item| item.localized == "蒲公英籽" && item.en == "Dandelion Seed"));

        // 1. Depth-4 specialties & map_id 40 for Nod-Krai + icon + localization
        let vi_specs = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "specialties".to_owned(),
                map_id: Some(0),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("vi specialties");
        assert_eq!(vi_specs.packs.len(), 2);
        let dand = vi_specs
            .packs
            .iter()
            .find(|p| p.orig_title == "蒲公英籽")
            .expect("dandelion pack");
        assert_eq!(dand.title, "Hạt Bồ Công Anh");
        assert_eq!(dand.icon_url, "https://upload-os-bbs.hoyolab.com/dandelion.png");
        let winter = vi_specs
            .packs
            .iter()
            .find(|p| p.orig_title == "冬凌草")
            .expect("winter icelea pack");
        assert_eq!(winter.map_id, 40, "Nod-Krai specialty should report map_id=40");

        // 2. Monster category & shorthand translation
        let en_mobs = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "monsters".to_owned(),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("en monsters");
        assert_eq!(en_mobs.packs.len(), 1);
        assert_eq!(en_mobs.packs[0].title, "Specter");

        // 3. Multilingual search: VI, EN shorthands, JA IME/yomigana/no-dot & negative word-boundary guards
        assert_eq!(normalize_search_text("ＭＯＲＡ　４００"), "mora 400");
        assert_eq!(normalize_search_text("ナド・クライ"), "など くらい");
        assert_eq!(normalize_search_text("Нод-Край · Звёздное"), "нод край звездное");
        assert!(expand_query_category_hints(&normalize_search_text("before")).is_empty());
        assert!(expand_query_category_hints(&normalize_search_text("heart")).is_empty());
        assert!(expand_query_category_hints(&normalize_search_text("craft")).is_empty());
        assert!(expand_query_category_hints(&normalize_search_text("море")).is_empty());

        for (lang, q, expected_cat) in [
            ("vi", "tdv", "artifacts"),
            ("vi", "tdb", "artifacts"),
            ("vi", "bo cong anh", "specialties"),
            ("vi", "dandelion", "specialties"),
            ("en", "arti", "artifacts"),
            ("en", "artis", "artifacts"),
            ("en", "af", "artifacts"),
            ("en", "sparkle", "artifacts"),
            ("en", "invest", "artifacts"),
            ("en", "elites", "mora"),
            ("en", "mats", "monsters"),
            ("en", "specialties", "specialties"),
            ("en", "ores", "minerals"),
            ("en", "specter", "monsters"),
            ("ja", "聖遺物", "artifacts"),
            ("ja", "せいいぶつ", "artifacts"),
            ("ja", "キラキラ", "artifacts"),
            ("ja", "きらきら", "artifacts"),
            ("ja", "調査", "artifacts"),
            ("ja", "えさ", "artifacts"),
            ("ja", "雑魚", "mora"),
            ("ja", "ざこ", "mora"),
            ("ja", "精鋭４００", "mora"),
            ("ja", "ＭＯＲＡ", "mora"),
            ("ja", "ナドクライ", "mora"),
            ("ja", "てき", "monsters"),
            ("ja", "まもの", "monsters"),
            ("ja", "そざい", "monsters"),
            ("ja", "ほり", "minerals"),
            ("ja", "たんぽぽ", "specialties"),
            ("ru", "артефакты", "artifacts"),
            ("ru", "арты", "artifacts"),
            ("ru", "мора", "mora"),
            ("ru", "элитка", "mora"),
            ("ru", "враги", "monsters"),
            ("ru", "руда", "minerals"),
            ("ru", "одуванчик", "specialties"),
            ("vi", "mora", "mora"),
        ] {
            let res = fetch_community_catalog_with_endpoints(
                tmp.path(),
                &CommunityCatalogRequest {
                    source: "all".to_owned(),
                    category: "all".to_owned(),
                    map_id: Some(0),
                    lang: lang.to_owned(),
                    query: q.to_owned(),
                    ..Default::default()
                },
                &endpoints,
            )
            .expect("search query");
            assert!(
                res.packs.iter().any(|p| p.category == expected_cat),
                "query={q:?} lang={lang} expected category={expected_cat}, got={:?}",
                res.packs.iter().map(|p| (&p.category, &p.title)).collect::<Vec<_>>()
            );
        }

        // 4. Preview branch grouping & smart defaults (excludes recovery and low-efficiency, picks primary author)
        let prev_art = preview_community_pack_with_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("preview artifacts");
        assert_eq!(prev_art.total_segments, 2);
        assert_eq!(prev_art.default_selected_count, 1, "recovery file excluded by default");
        assert!(prev_art.branches.iter().any(|b| b.branch_id == "__recovery__" && !b.default_selected));

        let prev_mora = preview_community_pack_with_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_mora_elite400".to_owned(),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("preview mora");
        assert_eq!(prev_mora.default_selected_count, 1, "3-低效 excluded by default");

        let prev_dand = preview_community_pack_with_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "bettergi".to_owned(),
                pack_id: dand.pack_id.clone(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("preview dandelion authors");
        assert_eq!(prev_dand.branches.len(), 2);
        assert_eq!(prev_dand.default_selected_count, 2, "only Alice's 2-file author variant is default");

        // 5. Parallel download + progress tracking + zero raw Chinese in VI/EN sections/stops
        let progress_reg: DownloadProgressRegistry = Arc::new(Mutex::new(HashMap::new()));
        let dl_out = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                map_id: Some(2),
                lang: "vi".to_owned(),
                job_id: Some("job1".to_owned()),
                ..Default::default()
            },
            None,
            &endpoints,
            Some(&progress_reg),
        )
        .expect("localized bgi download");
        assert_eq!(dl_out.doc.sections.len(), 1);
        let sec = &dl_out.doc.sections[0];
        assert!(!contains_cjk(&sec.name), "section name leaked CJK: {}", sec.name);
        for stop in &sec.stops {
            assert!(!contains_cjk(&stop.name), "stop name leaked CJK: {}", stop.name);
            assert!(!contains_cjk(&stop.note), "stop note leaked CJK: {}", stop.note);
        }
        let prog = progress_reg.lock().unwrap().get("job1").cloned().unwrap();
        assert!(prog.finished);
        assert_eq!(prog.phase, "done");

        stop_mock(&base, handle);
    }

    #[test]
    fn wave3_community_routes_raii_finish_registry_cap_and_stop_chunk_break() {
        let tmp = TempTestDir::new("wave3_bounds");
        let reg: DownloadProgressRegistry = Arc::new(Mutex::new(HashMap::new()));

        // 1. Registry hard-caps at <= 64 and truncates long job_id / title
        for i in 0..80 {
            update_download_progress(
                Some(&reg),
                CommunityDownloadProgress {
                    job_id: format!("job_{i}_{}", "x".repeat(160)),
                    title: format!("title_{}", "y".repeat(300)),
                    done: 0,
                    total: 1,
                    phase: "downloading".to_owned(),
                    finished: i % 2 == 0,
                    error: None,
                },
            );
        }
        {
            let guard = reg.lock().unwrap();
            assert!(guard.len() <= MAX_PROGRESS_REGISTRY_ENTRIES);
            for (k, v) in guard.iter() {
                assert!(k.len() <= MAX_JOB_ID_BYTES);
                assert!(v.title.len() <= MAX_JOB_TITLE_BYTES);
            }
        }

        // 2. Early error inside download marks finished=true via RAII Drop
        let err = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab".to_owned(),
                pack_id: "../bad".to_owned(),
                job_id: Some("early_err_job".to_owned()),
                ..Default::default()
            },
            None,
            &CommunityEndpoints {
                allow_loopback: true,
                ..Default::default()
            },
            Some(&reg),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument(_)));
        let p = reg.lock().unwrap().get("early_err_job").cloned().unwrap();
        assert!(p.finished);
        assert_eq!(p.phase, "error");
        assert!(p.error.is_some());

        // 3. BetterGI chunked download stops fetching remaining chunks once MAX_ROUTE_NODES is reached
        let mut tree_entries = Vec::new();
        let mut big_positions = Vec::with_capacity(1_500);
        for k in 0..1_500 {
            big_positions.push(json!({
                "x": (k as f64) * 2.0,
                "y": 0.0,
                "type": "path",
                "move_mode": "walk"
            }));
        }
        let prefix = CURATED_BGI_PACKS[0].repo_prefix;
        let mut selected = Vec::new();
        for f_idx in 0..10 {
            let p = format!("{prefix}seg_{f_idx:02}.json");
            tree_entries.push(json!({ "type": "blob", "path": p }));
            selected.push(p);
        }
        let tree_body = json!({ "truncated": false, "tree": tree_entries });
        let big_script_val = json!({
            "info": { "name": "chunk_seg", "type": "collect", "author": "tester" },
            "positions": big_positions
        });
        let (base, req_count, handle) = spawn_mock_http(move |path, _body| {
            if path.contains("/git/trees/") {
                (200, tree_body.clone())
            } else {
                (200, big_script_val.clone())
            }
        });
        let ep = CommunityEndpoints {
            github_api_base: format!("{base}/ghapi"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
            ..Default::default()
        };
        let dl = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                map_id: Some(2),
                selected_paths: selected,
                job_id: Some("chunk_cap_job".to_owned()),
                ..Default::default()
            },
            None,
            &ep,
            Some(&reg),
        )
        .unwrap();
        let total_stops: usize = dl.doc.sections.iter().map(|s| s.stops.len()).sum();
        assert!(total_stops <= MAX_ROUTE_NODES);
        // Chunk 1 fetched 6 files (9,000 stops), chunk 2 (6 more) stopped early vs 10; total HTTP requests <= 1 tree + 12 (never exceeded 13)
        assert!(req_count.load(Ordering::Relaxed) <= 13);
        stop_mock(&base, handle);
    }

    #[test]
    fn enrich_route_guide_pins_matches_artifacts_combos_floors_and_skips_waypoints() {
        use gh_core::route_doc::{RouteSection, RouteSource, RouteStop};
        let tmp = TempTestDir::new("guide_enrich");
        let cache = tmp.path();

        // Write synthetic HoYoLAB point/list & label/tree for map 2
        let pts_json = json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 10001, "label_id": 114, "x_pos": 100.0, "y_pos": 200.0, "z_level": 0, "icon_sign": 1, "point_group": null },
                    { "id": 10002, "label_id": 160, "x_pos": 101.0, "y_pos": 200.0, "z_level": 0, "icon_sign": 1, "point_group": null },
                    { "id": 20001, "label_id": 301, "x_pos": 500.0, "y_pos": 600.0, "point_group": { "floor_id": 55 } },
                    { "id": 20002, "label_id": 301, "x_pos": 500.5, "y_pos": 600.5, "point_group": { "floor_id": 99 } },
                    { "id": 30001, "label_id": 302, "x_pos": 700.0, "y_pos": 800.0, "point_group": null },
                    { "id": 40001, "label_id": 303, "x_pos": 900.0, "y_pos": 900.0, "point_group": null },
                    { "id": 50001, "label_id": 55,  "x_pos": 1100.0, "y_pos": 1100.0, "point_group": null },
                    { "id": 50002, "label_id": 160, "x_pos": 1101.0, "y_pos": 1100.0, "point_group": null }
                ]
            }
        });
        let tree_zh = json!({
            "retcode": 0,
            "data": {
                "tree": [
                    {
                        "id": 10,
                        "name": "特产",
                        "children": [
                            { "id": 301, "name": "鬼兜虫" },
                            { "id": 302, "name": "海灵芝" },
                            { "id": 303, "name": "绯樱绣球" }
                        ]
                    },
                    {
                        "id": 50,
                        "name": "敌人",
                        "children": [
                            { "id": 55, "name": "丘丘人" }
                        ]
                    },
                    {
                        "id": 60,
                        "name": "材料",
                        "children": [
                            { "id": 160, "name": "甜甜花" }
                        ]
                    }
                ]
            }
        });
        let tree_en = json!({
            "retcode": 0,
            "data": {
                "tree": [
                    {
                        "id": 10,
                        "name": "Local Specialties",
                        "children": [
                            { "id": 301, "name": "Onikabuto" },
                            { "id": 302, "name": "Sea Ganoderma" },
                            { "id": 303, "name": "Sakura Bloom" }
                        ]
                    },
                    {
                        "id": 50,
                        "name": "Enemies",
                        "children": [
                            { "id": 55, "name": "Hilichurl" }
                        ]
                    },
                    {
                        "id": 60,
                        "name": "Inventory / Materials",
                        "children": [
                            { "id": 160, "name": "Sweet Flower" }
                        ]
                    }
                ]
            }
        });

        write_bytes_atomic(
            &cache.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&pts_json).unwrap().as_slice(),
        )
        .unwrap();
        write_bytes_atomic(
            &cache.join("crossmap_hoyo_tree_map2_v1.json"),
            serde_json::to_vec(&tree_en).unwrap().as_slice(),
        )
        .unwrap();

        let (base, hits, handle) = spawn_mock_http(move |path, _| {
            if path.contains("lang=zh-cn") {
                (200, tree_zh.clone())
            } else {
                (200, tree_en.clone())
            }
        });
        let endpoints = CommunityEndpoints {
            hoyolab_static_base: format!("{base}/hl"),
            allow_loopback: true,
            ..Default::default()
        };

        // 1. Artifact route: matches label 114 even though Sweet Flower (160) is also close; skips Waypoint and Teleport.
        let mut art_doc = RouteDocument {
            title: "Artifacts A".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_artifacts_a".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "3".to_owned(),
                        kind: RouteStopKind::Teleport,
                        lat: 200.0,
                        lng: 100.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:art:0".to_owned(),
                        kind: RouteStopKind::Waypoint,
                        lat: 200.0,
                        lng: 100.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:art:1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 205.0,
                        lng: 100.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:art:far".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 260.0,
                        lng: 100.0,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let n_art = enrich_route_doc_guide_pins_cached_only(cache, &mut art_doc, None, None, None);
        assert_eq!(n_art, 1);
        assert_eq!(art_doc.sections[0].stops[0].guide_pin_id, None, "teleport skipped");
        assert_eq!(art_doc.sections[0].stops[1].guide_pin_id, None, "waypoint skipped");
        assert_eq!(art_doc.sections[0].stops[2].guide_pin_id.as_deref(), Some("10001"));
        assert_eq!(art_doc.sections[0].stops[2].id, "bgi:art:1", "stop.id untouched");
        assert_eq!(art_doc.sections[0].stops[3].guide_pin_id, None, "too far (>20m)");

        // 2. BetterGI combo specialty folder "鬼兜虫+海灵芝": fetches label index via mock endpoint,
        // matches floor-filtered 20002 (floor 99), 30001 (Sea Ganoderma), and parent fallback 40001 (<=18m).
        let mut combo_doc = RouteDocument {
            title: "Combo".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_dir:repo/pathing/地方特产/稻妻/鬼兜虫+海灵芝/".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "bgi:c:0".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 600.0,
                        lng: 500.0,
                        floor_id: Some("99".to_owned()),
                        is_underground: true,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:c:1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 802.0,
                        lng: 700.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "bgi:c:2".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 905.0,
                        lng: 900.0,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let n_combo = enrich_route_doc_guide_pins_with_endpoints(
            cache,
            &mut combo_doc,
            None,
            None,
            None,
            true,
            None,
            &endpoints,
        );
        assert_eq!(n_combo, 3);
        assert_eq!(combo_doc.sections[0].stops[0].guide_pin_id.as_deref(), Some("20002"));
        assert_eq!(combo_doc.sections[0].stops[1].guide_pin_id.as_deref(), Some("30001"));
        assert_eq!(combo_doc.sections[0].stops[2].guide_pin_id.as_deref(), Some("40001"));
        assert!(hits.load(Ordering::Relaxed) >= 1);

        // 3. Curated Mora pack matches Enemies (55 -> 50001) and never Sweet Flower (160 -> 50002).
        let mut mora_doc = RouteDocument {
            title: "Mora".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_mora_elite400".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![RouteStop {
                    id: "bgi:m:0".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 1102.0,
                    lng: 1101.0,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let n_mora = enrich_route_doc_guide_pins_cached_only(cache, &mut mora_doc, None, None, None);
        assert_eq!(n_mora, 1);
        assert_eq!(mora_doc.sections[0].stops[0].guide_pin_id.as_deref(), Some("50001"));

        // 4. HoYoLAB custom stops: matches custom stop via route labels, falls back to catalog when
        // no official stop is present (within 12m), and skips stops with existing img_url or numeric IDs.
        let mut hoyo_doc = RouteDocument {
            title: "HoYo Custom".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "hoyolab".to_owned(),
                path_id: Some("share_123".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![
                    RouteStop {
                        id: "30001".to_owned(),
                        kind: RouteStopKind::Collectible,
                        label_id: 302,
                        lat: 800.0,
                        lng: 700.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "custom_1".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 804.0,
                        lng: 700.0,
                        ..Default::default()
                    },
                    RouteStop {
                        id: "custom_has_img".to_owned(),
                        kind: RouteStopKind::Collectible,
                        lat: 801.0,
                        lng: 700.0,
                        img_url: "https://example.com/existing.png".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let n_hoyo = enrich_route_doc_guide_pins_cached_only(cache, &mut hoyo_doc, None, None, None);
        assert_eq!(n_hoyo, 1);
        assert_eq!(hoyo_doc.sections[0].stops[0].guide_pin_id, None, "numeric id skipped");
        assert_eq!(hoyo_doc.sections[0].stops[1].guide_pin_id.as_deref(), Some("30001"));
        assert_eq!(hoyo_doc.sections[0].stops[2].guide_pin_id, None, "existing img_url skipped");

        let mut hoyo_all_custom = RouteDocument {
            title: "HoYo All Custom".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "hoyolab".to_owned(),
                path_id: Some("share_456".to_owned()),
                ..Default::default()
            },
            sections: vec![RouteSection {
                index: 0,
                name: "S1".to_owned(),
                stops: vec![RouteStop {
                    id: "custom_only_1".to_owned(),
                    kind: RouteStopKind::Collectible,
                    lat: 905.0,
                    lng: 900.0,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let n_hoyo_all =
            enrich_route_doc_guide_pins_cached_only(cache, &mut hoyo_all_custom, None, None, None);
        assert_eq!(n_hoyo_all, 1);
        assert_eq!(
            hoyo_all_custom.sections[0].stops[0].guide_pin_id.as_deref(),
            Some("40001")
        );

        stop_mock(&base, handle);
    }

    #[test]
    fn enrich_route_guide_pins_uses_bipartite_one_to_one_before_reusing_cluster_pin() {
        use gh_core::route_doc::{RouteSection, RouteSource, RouteStop};
        let dir = TempTestDir::new("gh_route_guide_bipartite_test");
        let cache = dir.path();

        let pts_json = json!({
            "retcode": 0,
            "data": {
                "point_list": [
                    { "id": 5292, "label_id": 114, "x_pos": -2251.9, "y_pos": 1276.5 },
                    { "id": 5294, "label_id": 114, "x_pos": -2235.4, "y_pos": 1273.9 },
                    { "id": 5270, "label_id": 114, "x_pos": -1515.3, "y_pos": 1257.0 }
                ]
            }
        });
        let tree_en = json!({
            "retcode": 0,
            "data": { "tree": [{ "id": 10, "name": "Experience", "children": [{ "id": 114, "name": "Artifact" }] }] }
        });
        write_bytes_atomic(
            &cache.join("crossmap_hoyo_pts_map2_v1.json"),
            serde_json::to_vec(&pts_json).unwrap().as_slice(),
        )
        .unwrap();
        write_bytes_atomic(
            &cache.join("crossmap_hoyo_tree_map2_v1.json"),
            serde_json::to_vec(&tree_en).unwrap().as_slice(),
        )
        .unwrap();

        let mut doc = RouteDocument {
            title: "Artifacts Bipartite".to_owned(),
            map_id: 2,
            source: RouteSource {
                provider: "bettergi".to_owned(),
                path_id: Some("bgi_artifacts_a".to_owned()),
                ..Default::default()
            },
            sections: vec![
                // Case A (like S4): both stops sit closest to 5292 (9.0m & 10.2m), while 5294 is 9.6m from stop 0.
                // Greedy would assign BOTH to 5292; 1-to-1 bipartite must pair stop 0 -> 5294 and stop 1 -> 5292.
                RouteSection {
                    index: 0,
                    name: "S4".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "bgi:s4:0".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1279.2,
                            lng: -2243.3,
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s4:1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1284.8,
                            lng: -2257.8,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                // Case B (like S1): 3 clustered stops near 1 single HoYoLAB pin -> Pass 3 still assigns 5270 to all 3.
                RouteSection {
                    index: 1,
                    name: "S1".to_owned(),
                    stops: vec![
                        RouteStop {
                            id: "bgi:s1:0".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1262.5,
                            lng: -1520.8,
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s1:1".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1264.0,
                            lng: -1520.9,
                            ..Default::default()
                        },
                        RouteStop {
                            id: "bgi:s1:2".to_owned(),
                            kind: RouteStopKind::Collectible,
                            lat: 1264.0,
                            lng: -1520.9,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let matched = enrich_route_doc_guide_pins_cached_only(cache, &mut doc, None, None, None);
        assert_eq!(matched, 5);
        assert_eq!(doc.sections[0].stops[0].guide_pin_id.as_deref(), Some("5294"));
        assert_eq!(doc.sections[0].stops[1].guide_pin_id.as_deref(), Some("5292"));
        assert_eq!(doc.sections[1].stops[0].guide_pin_id.as_deref(), Some("5270"));
        assert_eq!(doc.sections[1].stops[1].guide_pin_id.as_deref(), Some("5270"));
        assert_eq!(doc.sections[1].stops[2].guide_pin_id.as_deref(), Some("5270"));
    }

    #[test]
    fn bettergi_pack_download_deduplicates_stacked_targets_and_cleans_movement_notes() {
        let tmp = TempTestDir::new("bgi_dedup_dl");
        let (base, _hits, handle) = spawn_mock_http(|target, _| {
            if target.contains("/git/trees/main") {
                return (
                    200,
                    json!({
                        "truncated": false,
                        "tree": [
                            { "type": "blob", "path": "repo/js/AutoArtifacts_A_B_Extra/assets/狗粮A线@Yang-z/seg1.json" }
                        ]
                    }),
                );
            }
            if target.ends_with("/seg1.json") {
                return (
                    200,
                    json!({
                        "info": { "name": "Seg1", "author": "Yang-z", "map_name": "Teyvat" },
                        "positions": [
                            { "x": -100.0, "y": 200.0, "type": "teleport" },
                            { "x": -120.0, "y": 220.0, "type": "path", "move_mode": "dash", "action": "combat_script", "action_params": "keypress(VK_SPACE),wait(0.5),click" },
                            { "x": -140.0, "y": 240.0, "type": "target", "move_mode": "walk", "action": "combat_script", "action_params": "wait(0.2),keypress(x)" },
                            { "x": -140.15, "y": 240.10, "type": "target", "move_mode": "walk" },
                            { "x": -160.0, "y": 260.0, "type": "target", "move_mode": "walk" }
                        ]
                    }),
                );
            }
            (404, json!({"error": "not found"}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        let out = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_a".to_owned(),
                map_id: Some(2),
                lang: "en".to_owned(),
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("bgi download");

        assert_eq!(out.doc.sections.len(), 1);
        let sec = &out.doc.sections[0];
        assert_eq!(sec.collectible_count(), 2);
        let cols: Vec<_> = sec
            .stops
            .iter()
            .filter(|s| s.kind == RouteStopKind::Collectible)
            .collect();
        assert_eq!(cols[0].name, "Artifact Spot #1");
        assert_eq!(cols[1].name, "Artifact Spot #2");
        assert_eq!(cols[0].note, "Walk");
        assert!(!cols[0].note.contains("Combat"));

        stop_mock(&base, handle);
    }

    #[test]
    fn hoyolab_guide_index_streaming_matches_from_json_across_payload_shapes() {
        let label_tree = json!({
            "retcode": 0,
            "data": {
                "tree": [
                    {
                        "id": 10,
                        "name": "Local Specialties",
                        "children": [
                            { "id": 101, "name": "Silk Flower" },
                            { "id": 102, "name": "Glaze Lily", "children": [{ "id": 103, "name": "Sub" }] }
                        ]
                    }
                ]
            }
        });

        let points_arr = json!([
            { "id": 5001, "label_id": 101, "x_pos": 100.5, "y_pos": -200.25, "point_group": { "floor_id": 88 } },
            { "id": "5002", "label_id": "103", "x_pos": "120.0", "y_pos": "-210.0", "ext_attrs_map": { "floor_id": "77" } },
            { "id": 0, "label_id": 101, "x_pos": 1.0, "y_pos": 2.0 },
            { "id": 5003, "label_id": 102, "x_pos": 350.0, "y_pos": 450.0 }
        ]);
        let wrapped_env = json!({
            "retcode": 0,
            "data": { "point_list": points_arr }
        });

        for payload in [&points_arr, &wrapped_env] {
            let bytes = serde_json::to_vec(payload).unwrap();
            let streamed: crate::hoyo_pts_stream::StreamedHoyoPoints =
                serde_json::from_slice(&bytes).expect("stream parse");
            let pts = streamed.point_list.as_deref().expect("point_list present");
            let idx_stream = HoyolabGuidePointIndex::from_streamed_points(pts, Some(&label_tree))
                .expect("stream index");
            let idx_dom = HoyolabGuidePointIndex::from_json(payload, Some(&label_tree))
                .expect("dom index");

            assert_eq!(idx_stream.pins.len(), idx_dom.pins.len());
            assert_eq!(idx_stream.pins.len(), 3);
            for (s, d) in idx_stream.pins.iter().zip(idx_dom.pins.iter()) {
                assert_eq!((s.id, s.label_id, s.floor_id), (d.id, d.label_id, d.floor_id));
                assert!((s.lat - d.lat).abs() < 1e-9);
                assert!((s.lng - d.lng).abs() < 1e-9);
            }
            assert_eq!(idx_stream.parent_children, idx_dom.parent_children);

            let cx = (100.5f64 / GUIDE_GRID_CELL_M).floor() as i32;
            let cy = (-200.25f64 / GUIDE_GRID_CELL_M).floor() as i32;
            let s_slice: Vec<u32> = idx_stream.cell_slice(cx, cy).iter().map(|e| e.1).collect();
            let d_slice: Vec<u32> = idx_dom.cell_slice(cx, cy).iter().map(|e| e.1).collect();
            assert_eq!(s_slice, d_slice);
        }
    }

    #[test]
    fn is_download_cached_fast_prefix_and_large_payload_fallback() {
        let tmp = TempTestDir::new("dl_cached_prefix");
        let fname = download_cache_filename("bgi", "pack_x", 2, "en", &[]);
        let path = safe_cache_path(tmp.path(), &fname).unwrap();

        // 1. Fast-prefix hit (`cached_at_secs` in first 256 bytes).
        let now = now_secs();
        let fast_json = format!(r#"{{"cached_at_secs": {now}, "payload": {{"ok": true}}}}"#);
        fs::write(&path, fast_json.as_bytes()).unwrap();
        assert!(is_download_cached(tmp.path(), "bgi", "pack_x", 2, "en"));

        // 2. Fallback hit (`payload` with >300 bytes precedes `cached_at_secs`, outside 256-byte prefix).
        let pad = "a".repeat(320);
        let late_json = format!(
            r#"{{"payload": {{"pad": "{pad}"}}, "cached_at_secs": {now}}}"#
        );
        assert!(parse_cached_at_secs_prefix(&late_json.as_bytes()[..256]).is_none());
        fs::write(&path, late_json.as_bytes()).unwrap();
        assert!(is_download_cached(tmp.path(), "bgi", "pack_x", 2, "en"));

        // 3. Expired cache returns false via both paths.
        let expired_ts = now.saturating_sub(CACHE_TTL_SECS + 60);
        let expired_json = format!(
            r#"{{"cached_at_secs": {expired_ts}, "payload": {{"ok": true}}}}"#
        );
        fs::write(&path, expired_json.as_bytes()).unwrap();
        assert!(!is_download_cached(tmp.path(), "bgi", "pack_x", 2, "en"));
    }

    #[test]
    fn oculi_catalog_preview_download_exclude_and_all_marked_guard() {
        let tmp = TempTestDir::new("oculi_full");
        let (base, _hits, handle) = spawn_mock_http(|target, _| {
            if target.contains("/v1/map/label/tree") {
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "tree": [{
                                "id": 1,
                                "name": "Special Items",
                                "children": [
                                    { "id": 508, "name": "Hydroculus", "icon": "https://upload-os-bbs.hoyolab.com/hydro.png" }
                                ]
                            }]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/point/list") && target.contains("map_id=34") {
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "point_list": [
                                { "id": 9001, "label_id": 508, "x_pos": 10.0, "y_pos": 20.0 },
                                { "id": 9002, "label_id": 508, "x_pos": 30.0, "y_pos": 40.0 },
                                { "id": 9003, "label_id": 508, "x_pos": 50.0, "y_pos": 60.0, "point_group": { "group_id": 1, "floor_id": 222 } },
                                { "id": 9004, "label_id": 5, "x_pos": 70.0, "y_pos": 80.0 }
                            ]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/get_recommend_path") {
                return (200, json!({ "retcode": 0, "data": { "list": [] } }));
            }
            if target.contains("/git/trees/main") {
                return (200, json!({ "truncated": false, "tree": [] }));
            }
            (404, json!({}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        // 1. All 16 Oculi packs listed under category=oculi
        let all_oculi = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "all".to_owned(),
                category: "oculi".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("all oculi");
        assert_eq!(all_oculi.packs.len(), 16);
        assert_eq!(all_oculi.total_count, 16);
        assert!(!all_oculi.has_more);
        assert!(all_oculi.packs.iter().all(|p| p.source == "hoyolab_oculi" && p.has_branches));

        // Sub-map filtering picks exact Oculi packs
        for (mid, expected_id) in [
            (34, "oculi_hydroculus_bygone"),
            (36, "oculi_pyroculus_mountain"),
            (40, "oculi_lunoculus_nodkrai"),
            (9, "oculi_lumenspar"),
            (7, "oculi_key_sigils"),
        ] {
            let sub = fetch_community_catalog_with_endpoints(
                tmp.path(),
                &CommunityCatalogRequest {
                    source: "all".to_owned(),
                    category: "oculi".to_owned(),
                    map_id: Some(mid),
                    lang: "en".to_owned(),
                    ..Default::default()
                },
                &endpoints,
            )
            .expect("submap oculi");
            assert_eq!(sub.packs.len(), 1, "map={mid}");
            assert_eq!(sub.packs[0].pack_id, expected_id);
        }

        // Explicit source=hoyolab excludes Oculi for backward compatibility
        let hl_only = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "hoyolab".to_owned(),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("hoyolab only");
        assert!(hl_only.packs.is_empty());

        // 2. Preview splits Surface and Underground cleanly
        let prev = preview_community_pack_with_db_and_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "hoyolab_oculi".to_owned(),
                pack_id: "oculi_hydroculus_bygone".to_owned(),
                map_id: Some(34),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            None,
            &endpoints,
        )
        .expect("oculi preview");
        assert_eq!(prev.branches.len(), 2);
        assert_eq!(prev.branches[0].branch_id, "surface");
        assert_eq!(prev.branches[0].segments[0].spot_count_hint, 2);
        assert_eq!(prev.branches[1].branch_id, "underground");
        assert_eq!(prev.branches[1].segments[0].rel_path, "ug:222");

        // 3. Filtered download excludes marked pin & keeps non-repeatable numeric HoYoLAB IDs
        let dl_filtered = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab_oculi".to_owned(),
                pack_id: "oculi_hydroculus_bygone".to_owned(),
                map_id: Some(34),
                lang: "vi".to_owned(),
                exclude_pin_ids: vec![9001],
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("filtered oculi download");
        assert_eq!(dl_filtered.total_pins_before_exclude, 3);
        assert_eq!(dl_filtered.excluded_pin_count, 1);
        assert_eq!(dl_filtered.doc.total_collectibles(), 2);
        assert_eq!(dl_filtered.doc.source.provider, "hoyolab");
        assert!(!gh_core::route_doc::is_repeatable_farm_doc(&dl_filtered.doc));
        let stop_ids: HashSet<String> = dl_filtered
            .doc
            .sections
            .iter()
            .flat_map(|s| s.stops.iter())
            .filter(|s| s.kind == RouteStopKind::Collectible)
            .map(|s| s.id.clone())
            .collect();
        assert!(stop_ids.contains("9002") && stop_ids.contains("9003") && !stop_ids.contains("9001"));
        assert!(
            !is_download_cached(tmp.path(), "hoyolab_oculi", "oculi_hydroculus_bygone", 34, "vi"),
            "excluded-only download must not write disk cache"
        );

        // 4. Full download afterwards must NOT be poisoned by the excluded download above
        let dl_full = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab_oculi".to_owned(),
                pack_id: "oculi_hydroculus_bygone".to_owned(),
                map_id: Some(34),
                lang: "en".to_owned(),
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("full oculi download");
        assert_eq!(dl_full.doc.total_collectibles(), 3);
        assert!(
            is_download_cached(tmp.path(), "hoyolab_oculi", "oculi_hydroculus_bygone", 34, "en"),
            "full oculi download must populate disk cache"
        );
        let cat_cached = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "all".to_owned(),
                category: "oculi".to_owned(),
                map_id: Some(34),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("cached catalog check");
        assert!(cat_cached.packs[0].cached, "catalog must report cached=true after full download");

        // 5. selected_paths restricts to Underground only
        let dl_ug = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab_oculi".to_owned(),
                pack_id: "oculi_hydroculus_bygone".to_owned(),
                map_id: Some(34),
                lang: "en".to_owned(),
                selected_paths: vec!["ug:222".to_owned()],
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .expect("ug only");
        assert_eq!(dl_ug.doc.total_collectibles(), 1);

        // 6. All pins excluded returns ALL_OCULI_MARKED
        let err = download_community_route_with_endpoints(
            tmp.path(),
            &CommunityDownloadRequest {
                source: "hoyolab_oculi".to_owned(),
                pack_id: "oculi_hydroculus_bygone".to_owned(),
                map_id: Some(34),
                lang: "en".to_owned(),
                exclude_pin_ids: vec![9001, 9002, 9003],
                ..Default::default()
            },
            None,
            &endpoints,
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("ALL_OCULI_MARKED"), "got {err}");

        stop_mock(&base, handle);
    }

    #[test]
    fn bgi_new_categories_js_packs_multimap_and_branch_defaults() {
        let tmp = TempTestDir::new("bgi_new_packs");
        let (base, _hits, handle) = spawn_mock_http(|target, _| {
            if target.contains("/git/trees/main") {
                return (
                    200,
                    json!({
                        "truncated": false,
                        "tree": [
                            { "type": "blob", "path": "repo/pathing/食材与炼金/薄荷/01-蒙德-薄荷.json" },
                            { "type": "blob", "path": "repo/pathing/食材与炼金/提瓦特食材一条龙/01-璃月.json" },
                            { "type": "blob", "path": "repo/pathing/其他/木材伐木点/[稻妻] 梦见木.json" },
                            { "type": "blob", "path": "repo/pathing/其他/提瓦特钓鱼指南/01-枫丹.json" },
                            { "type": "blob", "path": "repo/pathing/其他/成就/01-成就.json" },
                            { "type": "blob", "path": "repo/pathing/矿物/水晶块/层岩巨渊·地下矿区/01.json" },
                            { "type": "blob", "path": "repo/pathing/矿物/水晶块/璃月/01.json" },
                            { "type": "blob", "path": "repo/js/AAA-Artifacts-Bulk-Supply/assets/ArtifactsPath/普通98点1号线/执行/01.json" },
                            { "type": "blob", "path": "repo/js/AAA-Artifacts-Bulk-Supply/assets/ArtifactsPath/普通98点2号线/执行/02.json" },
                            { "type": "blob", "path": "repo/js/AutoHoeingOneDragon/pathing/0-传奇/01.json" },
                            { "type": "blob", "path": "repo/js/AutoHoeingOneDragon/pathing/0-汐酱/02.json" },
                            { "type": "blob", "path": "repo/js/AutoHoeingOneDragon/pathing/1-莫酱/03.json" },
                            { "type": "blob", "path": "repo/js/AbundantOre/assets/矿物/紫晶块/渊下宫/01.json" },
                            { "type": "blob", "path": "repo/js/LinneaMining/paths/挪德卡莱/01.json" },
                            { "type": "blob", "path": "repo/js/AutoWoodcutting-Pathing/assets/AutoPath/01.json" },
                            { "type": "blob", "path": "repo/js/AutoFishingTeyvat/assets/pathing/01.json" }
                        ]
                    }),
                );
            }
            if target.contains("/v1/map/label/tree") {
                let is_zh = target.contains("lang=zh-cn");
                let mint = if is_zh { "薄荷" } else { "Mint" };
                let crystal = if is_zh { "水晶块" } else { "Crystal Chunk" };
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "tree": [
                                { "id": 1, "name": "Items", "children": [
                                    { "id": 10, "name": mint },
                                    { "id": 11, "name": crystal }
                                ]}
                            ]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/get_recommend_path") {
                return (200, json!({ "retcode": 0, "data": { "list": [] } }));
            }
            (404, json!({}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        // 1. Default All loads BetterGI tree packs + curated packs
        let all_cat = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "all".to_owned(),
                category: "all".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("all cat");
        assert!(all_cat.packs.iter().any(|p| p.pack_id == "bgi_artifacts_aaa"));
        assert!(all_cat.packs.iter().any(|p| p.pack_id == "bgi_mora_onedragon"));
        assert!(all_cat.packs.iter().any(|p| p.pack_id == "bgi_minerals_abundant"));
        assert!(all_cat.packs.iter().any(|p| p.pack_id == "bgi_wood_teyvat"));
        assert!(all_cat.packs.iter().any(|p| p.pack_id == "bgi_fishing_teyvat"));
        assert!(all_cat.packs.iter().any(|p| p.category == "ingredients"));
        assert!(all_cat.packs.iter().any(|p| p.category == "other"));

        // 2. Multi-map filtering surfaces AbundantOre on Enkanomiya (map 7) and Crystal Chunk on Chasm (map 9)
        let enka = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "minerals".to_owned(),
                map_id: Some(7),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("enka minerals");
        assert!(enka.packs.iter().any(|p| p.pack_id == "bgi_minerals_abundant"));

        let chasm = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "minerals".to_owned(),
                map_id: Some(9),
                lang: "en".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("chasm minerals");
        assert!(chasm.packs.iter().any(|p| p.orig_title == "水晶块"));

        // 3. Branch defaults isolate Line 1 vs Line 2 and Xi vs Mo
        let prev_aaa = preview_community_pack_with_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_artifacts_aaa".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("prev aaa");
        assert_eq!(prev_aaa.default_selected_count, 1);
        assert!(prev_aaa.branches.iter().any(|b| b.branch_id == "普通98点1号线" && b.default_selected));
        assert!(prev_aaa.branches.iter().any(|b| b.branch_id == "普通98点2号线" && !b.default_selected));

        let prev_dragon = preview_community_pack_with_endpoints(
            tmp.path(),
            &CommunityPreviewRequest {
                source: "bettergi".to_owned(),
                pack_id: "bgi_mora_onedragon".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("prev one dragon");
        assert_eq!(prev_dragon.default_selected_count, 2);
        assert!(prev_dragon.branches.iter().any(|b| b.branch_id == "1-莫酱" && !b.default_selected));

        stop_mock(&base, handle);
    }

    #[test]
    fn hoyolab_title_repair_character_search_hint_and_pagination() {
        let tmp = TempTestDir::new("search_page");
        let mut fake_specs = Vec::new();
        for i in 0..70 {
            fake_specs.push(json!({
                "type": "blob",
                "path": format!("repo/pathing/地方特产/枫丹/测试特产_{i:02}/01.json")
            }));
        }
        fake_specs.push(json!({
            "type": "blob",
            "path": "repo/pathing/地方特产/枫丹/湖光铃兰/01.json"
        }));
        fake_specs.push(json!({
            "type": "blob",
            "path": "repo/pathing/敌人与魔物/骗骗花/01.json"
        }));

        let (base, _hits, handle) = spawn_mock_http(move |target, _| {
            if target.contains("/git/trees/main") {
                return (200, json!({ "truncated": false, "tree": fake_specs.clone() }));
            }
            if target.contains("/v1/map/label/tree") {
                let is_vi = target.contains("lang=vi-vn");
                let is_zh = target.contains("lang=zh-cn");
                let name_jade = if is_zh { "清水玉" } else if is_vi { "Ngọc Thanh Thủy" } else { "Clearwater Jade" };
                let name_lily = if is_zh { "湖光铃兰" } else if is_vi { "Lily Ánh Sáng Hồ Nước" } else { "Lakelight Lily" };
                let name_whop = if is_zh { "骗骗花" } else if is_vi { "Hoa Lừa Dối" } else { "Whopperflower" };
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "tree": [
                                { "id": 1, "name": "Items", "children": [
                                    { "id": 501, "name": name_jade, "icon": "https://upload-os-bbs.hoyolab.com/jade.png" },
                                    { "id": 502, "name": name_lily, "icon": "https://upload-os-bbs.hoyolab.com/lily.png" },
                                    { "id": 503, "name": name_whop, "icon": "https://upload-os-bbs.hoyolab.com/whop.png" }
                                ]}
                            ]
                        }
                    }),
                );
            }
            if target.contains("/v2/map/get_recommend_path") {
                return (
                    200,
                    json!({
                        "retcode": 0,
                        "data": {
                            "list": [
                                {
                                    "path_id": "p_jade",
                                    "path_name": " Tuyến đường Hái",
                                    "content": "Ngọc Thanh Thủy * 71",
                                    "point_cnt_without_trans": 67,
                                    "url": "https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=sjade&share_type=path"
                                }
                            ]
                        }
                    }),
                );
            }
            (404, json!({}))
        });

        let endpoints = CommunityEndpoints {
            hoyolab_api_base: format!("{base}/hl"),
            hoyolab_static_base: format!("{base}/hl"),
            github_api_base: format!("{base}/gh"),
            github_raw_base: format!("{base}/raw"),
            github_web_base: format!("{base}/web"),
            allow_loopback: true,
        };

        // 1. Broken HoYoLAB title repaired & icon attached & cross-lang searchable
        let jade_res = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "hoyolab".to_owned(),
                query: "Clearwater Jade".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("jade search");
        assert_eq!(jade_res.packs.len(), 1);
        assert!(jade_res.packs[0].title.starts_with("Ngọc Thanh Thủy"), "got {}", jade_res.packs[0].title);
        assert_eq!(jade_res.packs[0].icon_url, "https://upload-os-bbs.hoyolab.com/jade.png");

        // 2. Character search returns hint & matches specialty + enemy drops
        let furina_res = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "all".to_owned(),
                category: "all".to_owned(),
                query: "furina".to_owned(),
                lang: "vi".to_owned(),
                ..Default::default()
            },
            &endpoints,
        )
        .expect("furina search");
        assert!(
            furina_res.search_hint.as_deref().unwrap_or("").contains("Furina"),
            "missing hint: {:?}",
            furina_res.search_hint
        );
        assert!(furina_res.packs.iter().any(|p| p.orig_title == "湖光铃兰"));
        assert!(furina_res.packs.iter().any(|p| p.orig_title == "骗骗花"));

        // 3. Pagination slices cleanly and reports total_count / has_more
        let page1 = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "specialties".to_owned(),
                lang: "vi".to_owned(),
                offset: 0,
                limit: 30,
                ..Default::default()
            },
            &endpoints,
        )
        .expect("page1");
        assert_eq!(page1.total_count, 71);
        assert_eq!(page1.packs.len(), 30);
        assert!(page1.has_more);

        let page3 = fetch_community_catalog_with_endpoints(
            tmp.path(),
            &CommunityCatalogRequest {
                source: "bettergi".to_owned(),
                category: "specialties".to_owned(),
                lang: "vi".to_owned(),
                offset: 60,
                limit: 30,
                ..Default::default()
            },
            &endpoints,
        )
        .expect("page3");
        assert_eq!(page3.total_count, 71);
        assert_eq!(page3.packs.len(), 11);
        assert!(!page3.has_more);

        stop_mock(&base, handle);
    }

    #[test]
    fn sanitize_hoyolab_route_url_rejects_non_hoyolab_origins() {
        assert_eq!(
            sanitize_hoyolab_route_url(
                "https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=zh-cn&bbs_theme=dark#/map/2?share_id=ok_1&lang=zh-cn&share_type=path"
            ),
            "https://act.hoyolab.com/ys/app/interactive-map/index.html?bbs_theme=dark#/map/2?share_id=ok_1&share_type=path"
        );
        for bad in [
            "http://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "https://evil.com@act.hoyolab.com/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "https://act.hoyolab.com@evil.com/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "https://act.hoyolab.com:443/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "https://act.hoyolab.com:8443/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "https://act.hoyolab.com.evil.com/ys/app/interactive-map/index.html#/map/2?share_id=1",
            "javascript:alert(1)",
        ] {
            assert_eq!(sanitize_hoyolab_route_url(bad), "", "must sanitize away {bad}");
        }
    }
}
