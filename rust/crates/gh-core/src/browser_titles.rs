//! Browser window titles that identify interactive map tabs, shared by the Windows and Linux
//! window finders (Quick-Switch `Alt+Q`, map-browser foreground checks).

pub const BROWSER_KEYWORDS: [&str; 12] = [
    "hoyolab",
    "interactive map",
    "interactive world map",
    "bản đồ tương tác",
    "テイワットマップ",
    "genshin helper",
    "appsample",
    "yuanshen",
    "原神地图",
    MIYOUSHE_MAP_TITLE,
    "mapgenie",
    "gamedot",
];

/// Tail of every Miyoushe (miHoYo's Chinese site) map tab title, e.g. `提瓦特大地图 - 观测枢`. The spaces
/// matter: miHoYo's wiki titles its pages `...-观测枢-原神wiki` and is not a map.
const MIYOUSHE_MAP_TITLE: &str = " - 观测枢";

/// Title keywords specific to an individual interactive map provider (used so Quick-Switch
/// `Alt+Q` focuses the exact browser window hosting the active map provider when multiple
/// browsers with different map sources are open simultaneously).
pub fn provider_browser_keywords(provider: &str) -> &'static [&'static str] {
    match provider.trim().to_ascii_lowercase().as_str() {
        "hoyolab" => &[
            "hoyolab",
            "bản đồ tương tác",
            "teyvat interactive map",
            "テイワットマップ",
            "interactive map",
        ],
        "miyoushe" => &[MIYOUSHE_MAP_TITLE],
        "appsample" => &["appsample", "genshin impact interactive world map"],
        "kongying" => &["yuanshen", "原神地图", "空荧"],
        "mapgenie" => &["mapgenie"],
        "gamedot" => &["gamedot"],
        _ => &[],
    }
}
