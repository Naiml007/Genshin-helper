//! Elevation / UIPI / borderless-launch helpers. Linux has no UIPI and the game is launched by
//! the user's launcher (Heroic, Steam), so these report "nothing to do".

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UipiStatus {
    pub self_elevated: bool,
    pub game_elevated: Option<bool>,
    pub uipi_blocked: bool,
    pub needs_elevation: bool,
    pub mismatch: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderlessLaunchResult {
    pub ok: bool,
    pub dry_run: bool,
    pub exe_path: Option<String>,
    pub cmd: Vec<String>,
    pub pid: Option<u32>,
    pub error: Option<String>,
}

fn self_euid_is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(str::to_owned))
        .and_then(|l| l.split_whitespace().nth(2).map(|u| u == "0"))
        .unwrap_or(false)
}

pub fn is_process_elevated() -> bool {
    self_euid_is_root()
}

pub fn check_uipi_status(_game_hwnd: Option<isize>) -> UipiStatus {
    UipiStatus {
        self_elevated: is_process_elevated(),
        game_elevated: None,
        uipi_blocked: false,
        needs_elevation: false,
        mismatch: false,
        reason: String::new(),
    }
}

/// State of the Windows Scheduled Task `<LogonTrigger>` (always unsupported on Linux).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub reason: Option<String>,
}

impl AutostartStatus {
    pub fn unsupported(reason: &str) -> Self {
        Self {
            supported: false,
            enabled: false,
            reason: Some(reason.to_owned()),
        }
    }
}

pub fn query_autostart_status(_is_installed: bool) -> AutostartStatus {
    AutostartStatus::unsupported("unsupported_os")
}

pub fn set_autostart_enabled(_is_installed: bool, _enable: bool) -> Result<AutostartStatus, String> {
    Ok(AutostartStatus::unsupported("unsupported_os"))
}

/// Never relaunch elevated on Linux: the app must run as the desktop user.
pub fn relaunch_current_exe_elevated(_extra_args: &[&str]) -> bool {
    false
}

pub fn enable_redirection_trust_policy() -> bool {
    true
}

pub fn launch_genshin_borderless(
    _width: Option<u32>,
    _height: Option<u32>,
    _exe_path: Option<&str>,
    dry_run: bool,
) -> BorderlessLaunchResult {
    BorderlessLaunchResult {
        ok: false,
        dry_run,
        exe_path: None,
        cmd: Vec::new(),
        pid: None,
        error: Some("Launch the game from your launcher (Heroic, Steam) on Linux.".to_owned()),
    }
}

/// Capture exclusion is unnecessary: the X11 backend captures only the game window.
pub fn refresh_exclude_from_capture(_hwnd: isize, _exclude: bool) -> bool {
    true
}

pub fn get_window_display_affinity(_hwnd: isize) -> Option<u32> {
    None
}

const MAX_GENERAL_DATA_BYTES: usize = 512 * 1024;
const MAX_INPUT_DATA_BYTES: usize = 64 * 1024;
const MAX_OVERRIDE_CONTROLLER_ENTRIES: usize = 64;
const MAX_OVERRIDE_XML_BYTES: usize = 64 * 1024;
const MAX_ACTION_ELEMENT_MAPS: usize = 256;
const REWIRED_ACTION_ID_MAP: i32 = 2;
const GENSHIN_DEFAULT_GAMMA: f32 = 2.2;
const GENSHIN_GAMMA_MIN: f32 = 0.5;
const GENSHIN_GAMMA_MAX: f32 = 4.0;
const GENSHIN_GAMMA_NON_DEFAULT_EPS: f32 = 0.08;

/// Non-PII technical display & keybind preferences mirroring `gh-win32::game_settings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenshinDisplayPrefs {
    pub device_language_type: Option<i32>,
    /// `0` = Follow-View (minimap rotates with camera), `1` = Lock-North.
    pub minimap_config: Option<i32>,
    /// Game brightness gamma (`2.2` is Genshin's default).
    pub gamma_value: Option<f32>,
    /// Optional Win32 virtual-key code if a custom map-open keybind override is present.
    pub map_open_vk: Option<u32>,
}

impl GenshinDisplayPrefs {
    pub fn bcp47_ocr_tag(&self) -> Option<&'static str> {
        match self.device_language_type? {
            1 => Some("en-US"),
            2 => Some("zh-CN"),
            3 => Some("zh-TW"),
            4 => Some("fr-FR"),
            5 => Some("de-DE"),
            6 => Some("es-ES"),
            7 => Some("pt-PT"),
            8 => Some("ru-RU"),
            9 => Some("ja-JP"),
            10 => Some("ko-KR"),
            11 => Some("th-TH"),
            12 => Some("vi-VN"),
            13 => Some("id-ID"),
            14 => Some("tr-TR"),
            15 => Some("it-IT"),
            _ => None,
        }
    }

    pub fn minimap_is_follow_view(&self) -> Option<bool> {
        match self.minimap_config {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        }
    }

    pub fn gamma_is_non_default(&self) -> bool {
        self.gamma_value.is_some_and(|g| {
            g.is_finite() && (g - GENSHIN_DEFAULT_GAMMA).abs() > GENSHIN_GAMMA_NON_DEFAULT_EPS
        })
    }
}

fn validate_gamma_f64(v: f64) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    let f = v as f32;
    if f.is_finite() && (GENSHIN_GAMMA_MIN..=GENSHIN_GAMMA_MAX).contains(&f) {
        Some(f)
    } else {
        None
    }
}

#[derive(Default)]
struct SafeGammaField(Option<f32>);

impl<'de> Deserialize<'de> for SafeGammaField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct GammaVisitor;

        impl<'de> serde::de::Visitor<'de> for GammaVisitor {
            type Value = SafeGammaField;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a finite gamma number or numeric string in [0.5, 4.0]")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(SafeGammaField(None))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(SafeGammaField(None))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v as f64)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(SafeGammaField(validate_gamma_f64(v as f64)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                let parsed = v.trim().parse::<f64>().ok().and_then(validate_gamma_f64);
                Ok(SafeGammaField(parsed))
            }
        }

        deserializer.deserialize_any(GammaVisitor)
    }
}

#[derive(Deserialize)]
struct RawGeneralDataAllowlist {
    #[serde(rename = "deviceLanguageType", default)]
    device_language_type: Option<i32>,
    #[serde(rename = "miniMapConfig", default)]
    minimap_config: Option<i32>,
    #[serde(rename = "gammaValue", default)]
    gamma_value: SafeGammaField,
    #[serde(rename = "inputData", default)]
    input_data: Option<String>,
    #[serde(rename = "_overrideControllerMapKeyList", default)]
    override_controller_keys: Option<Vec<String>>,
    #[serde(rename = "_overrideControllerMapValueList", default)]
    override_controller_values: Option<Vec<String>>,
}

fn extract_xml_tag_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim())
}

fn rewired_keyboard_element_id_to_vk(elem_id: i32) -> Option<u32> {
    match elem_id {
        1..=26 => Some(0x40 + elem_id as u32),
        27..=36 => Some(0x30 + (elem_id - 27) as u32),
        37..=46 => Some(0x60 + (elem_id - 37) as u32),
        54 => Some(0x20),
        55 => Some(0x08),
        56 => Some(0x09),
        58 => Some(0x0D),
        60 => Some(0x1B),
        66 => Some(0xDE),
        71 => Some(0xBC),
        72 => Some(0xBD),
        73 => Some(0xBE),
        74 => Some(0xBF),
        76 => Some(0xBA),
        78 => Some(0xBB),
        82 => Some(0xDB),
        83 => Some(0xDC),
        84 => Some(0xDD),
        87 => Some(0xC0),
        88 => Some(0x2E),
        89 => Some(0x26),
        90 => Some(0x28),
        91 => Some(0x27),
        92 => Some(0x25),
        93 => Some(0x2D),
        94 => Some(0x24),
        95 => Some(0x23),
        96 => Some(0x21),
        97 => Some(0x22),
        98..=109 => Some(0x70 + (elem_id - 98) as u32),
        _ => None,
    }
}

fn parse_rewired_keyboard_map_open_vk(xml: &str) -> Option<u32> {
    let mut rest = xml;
    for _ in 0..MAX_ACTION_ELEMENT_MAPS {
        let start = rest.find("<ActionElementMap")?;
        rest = &rest[start + "<ActionElementMap".len()..];
        let end = rest.find("</ActionElementMap>")?;
        let block = &rest[..end];
        rest = &rest[end + "</ActionElementMap>".len()..];

        let action_id = extract_xml_tag_value(block, "actionId")
            .and_then(|s| s.parse::<i32>().ok());
        if action_id != Some(REWIRED_ACTION_ID_MAP) {
            continue;
        }
        if let Some(elem_id) = extract_xml_tag_value(block, "elementIdentifierId")
            .and_then(|s| s.parse::<i32>().ok())
            && let Some(vk) = rewired_keyboard_element_id_to_vk(elem_id)
        {
            return Some(vk);
        }
    }
    None
}

fn extract_map_open_vk_from_controller_overrides(
    keys: Option<&[String]>,
    values: Option<&[String]>,
) -> Option<u32> {
    let (keys, values) = (keys?, values?);
    if keys.len() != values.len() {
        return None;
    }
    let mut fallback_vk: Option<u32> = None;
    for (key, xml) in keys
        .iter()
        .zip(values.iter())
        .take(MAX_OVERRIDE_CONTROLLER_ENTRIES)
    {
        if !key.starts_with("OverrideControllerMap__")
            || xml.len() > MAX_OVERRIDE_XML_BYTES
            || !xml.contains("<KeyboardMap")
        {
            continue;
        }
        let Some(vk) = parse_rewired_keyboard_map_open_vk(xml) else {
            continue;
        };
        let is_primary = extract_xml_tag_value(xml, "enabled")
            .is_none_or(|v| !v.eq_ignore_ascii_case("false"))
            && extract_xml_tag_value(xml, "categoryId") == Some("0")
            && extract_xml_tag_value(xml, "layoutId") == Some("0");
        if is_primary {
            return Some(vk);
        }
        if fallback_vk.is_none() {
            fallback_vk = Some(vk);
        }
    }
    fallback_vk
}

fn extract_map_open_vk_from_input_data(input_data: Option<&str>) -> Option<u32> {
    let raw = input_data?;
    if raw.is_empty() || raw.len() > MAX_INPUT_DATA_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    #[derive(Deserialize)]
    struct RawInputDataAllowlist {
        #[serde(rename = "mapOpenVk", alias = "map_open_vk", default)]
        map_open_vk: Option<u32>,
    }
    let parsed: RawInputDataAllowlist = serde_json::from_str(raw).ok()?;
    parsed.map_open_vk.filter(|&vk| (0x08..=0xFE).contains(&vk))
}

/// Strictly parses allowlisted non-PII technical preferences from raw `GENERAL_DATA*` bytes.
pub fn parse_genshin_display_prefs_json(raw: &[u8]) -> Option<GenshinDisplayPrefs> {
    if raw.is_empty() || raw.len() > MAX_GENERAL_DATA_BYTES {
        return None;
    }
    let last_non_nul = raw.iter().rposition(|&b| b != 0)?;
    let text = std::str::from_utf8(&raw[..=last_non_nul]).ok()?;
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let parsed: RawGeneralDataAllowlist = serde_json::from_str(text).ok()?;
    let map_open_vk = extract_map_open_vk_from_controller_overrides(
        parsed.override_controller_keys.as_deref(),
        parsed.override_controller_values.as_deref(),
    )
    .or_else(|| extract_map_open_vk_from_input_data(parsed.input_data.as_deref()));

    Some(GenshinDisplayPrefs {
        device_language_type: parsed.device_language_type,
        minimap_config: parsed.minimap_config,
        gamma_value: parsed.gamma_value.0,
        map_open_vk,
    })
}

/// Windows registry PlayerPrefs are unavailable on Linux.
pub fn read_genshin_display_prefs() -> Option<GenshinDisplayPrefs> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_genshin_display_prefs_parity_and_pii_filtering() {
        let raw = concat!(
            r#"{"curAccountName":"nope","targetUID":"123","deviceLanguageType":1,"miniMapConfig":1,"gammaValue":"2.2"}"#,
            "\0"
        );
        let prefs = parse_genshin_display_prefs_json(raw.as_bytes()).expect("valid payload");
        assert_eq!(prefs.bcp47_ocr_tag(), Some("en-US"));
        assert_eq!(prefs.minimap_is_follow_view(), Some(false));
        assert!(!prefs.gamma_is_non_default());
        assert!(!format!("{prefs:?}").contains("nope"));
        assert_eq!(read_genshin_display_prefs(), None);
    }
}
