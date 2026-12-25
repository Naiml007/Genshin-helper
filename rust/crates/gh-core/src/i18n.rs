//! Multilingual VI/EN/JA/RU/ZH-HANS localization translator with embedded `locales/{vi,en,ja,ru,zh-hans}.json`.
//! Ported from `src/i18n.py`.

use crate::traits::LocaleProvider;
use std::collections::{BTreeMap, HashMap};
use std::sync::{OnceLock, RwLock};

const VI_JSON: &str = include_str!("../../../../assets/locales/vi.json");
const EN_JSON: &str = include_str!("../../../../assets/locales/en.json");
const JA_JSON: &str = include_str!("../../../../assets/locales/ja.json");
const RU_JSON: &str = include_str!("../../../../assets/locales/ru.json");
const ZH_HANS_JSON: &str = include_str!("../../../../assets/locales/zh-hans.json");

pub const SUPPORTED_LANGUAGES: [&str; 5] = ["vi", "en", "ja", "ru", "zh-hans"];
pub const DEFAULT_LANGUAGE: &str = "en";

static GLOBAL_TRANSLATOR: OnceLock<Translator> = OnceLock::new();

/// True for Simplified Chinese tags (`zh`, `zh-CN`, `zh-SG`, `zh-Hans`, `zh-Hans-CN`, `chs`, ...).
/// Traditional Chinese (`zh-TW`, `zh-HK`, `zh-MO`, `zh-Hant`, ...) is a different language and
/// never matches.
pub fn is_simplified_chinese_tag(raw: &str) -> bool {
    let tag = raw.trim().to_ascii_lowercase().replace('_', "-");
    matches!(tag.as_str(), "zh" | "chs" | "chinese" | "chinesesimplified")
        || ["zh-hans", "zh-chs", "zh-cn", "zh-sg", "zh-my"]
            .iter()
            .any(|p| tag.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')))
}

/// Normalizes explicit tags (`"vi"`, `"VI-VN"`, `"vietnamese"`, `"en_US"`, `"english"`, `"ja"`, `"ja-JP"`, `"japanese"`, `"ru"`, `"ru-RU"`, `"russian"`, `"zh-Hans"`, `"zh-CN"`) -> `Some("vi"|"en"|"ja"|"ru"|"zh-hans")`.
/// Returns `None` for `None`, `""`, `"auto"`, `"system"`, `"default"`, or unknown tags.
pub fn normalize_lang_code(raw: Option<&str>) -> Option<&'static str> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }

    // Strip encoding/modifier suffixes like `.UTF-8` or `@euro`
    let base = raw
        .split(['.', '@'])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");

    if matches!(base.as_str(), "" | "auto" | "system" | "default") {
        return None;
    }

    if base == "vi" || base.starts_with("vi-") || base.starts_with("vietnamese") {
        return Some("vi");
    }
    if base == "en" || base.starts_with("en-") || base.starts_with("english") {
        return Some("en");
    }
    if base == "ja" || base.starts_with("ja-") || base == "jp" || base.starts_with("japanese") {
        return Some("ja");
    }
    if base == "ru" || base.starts_with("ru-") || base.starts_with("russian") {
        return Some("ru");
    }
    if is_simplified_chinese_tag(&base) {
        return Some("zh-hans");
    }
    None
}

/// Resolves language with priority:
/// explicit (`"vi"`/`"en"`) > `provider.system_language_tag()` > env (`LC_ALL`, `LC_MESSAGES`, `LANG`) > `"en"`.
pub fn resolve_language(
    setting: Option<&str>,
    provider: Option<&dyn LocaleProvider>,
) -> &'static str {
    if let Some(explicit) = normalize_lang_code(setting) {
        return explicit;
    }

    if let Some(prov) = provider {
        let tag = prov.system_language_tag();
        if let Some(detected) = normalize_lang_code(Some(&tag)) {
            return detected;
        }
    }

    for env_key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(env_key)
            && let Some(detected) = normalize_lang_code(Some(&val))
        {
            return detected;
        }
    }

    DEFAULT_LANGUAGE
}

#[derive(Debug)]
struct TranslatorState {
    bundles: HashMap<String, HashMap<String, String>>,
    language: String,
}

#[derive(Debug)]
pub struct Translator {
    state: RwLock<TranslatorState>,
}

impl Translator {
    pub fn embedded(setting: Option<&str>, provider: Option<&dyn LocaleProvider>) -> Self {
        let mut bundles = HashMap::new();
        for (lang, raw_json) in [("vi", VI_JSON), ("en", EN_JSON), ("ja", JA_JSON), ("ru", RU_JSON), ("zh-hans", ZH_HANS_JSON)] {
            let parsed: HashMap<String, String> = serde_json::from_str(raw_json)
                .unwrap_or_else(|e| panic!("embedded {lang}.json must be valid JSON: {e}"));
            bundles.insert(lang.to_owned(), parsed);
        }
        Self::from_bundles(bundles, setting, provider)
    }

    pub fn from_bundles(
        bundles: HashMap<String, HashMap<String, String>>,
        setting: Option<&str>,
        provider: Option<&dyn LocaleProvider>,
    ) -> Self {
        let lang = resolve_language(setting, provider).to_owned();
        Self {
            state: RwLock::new(TranslatorState {
                bundles,
                language: lang,
            }),
        }
    }

    pub fn get_language(&self) -> String {
        self.state
            .read()
            .expect("translator lock poisoned")
            .language
            .clone()
    }

    pub fn set_language(
        &self,
        setting: Option<&str>,
        provider: Option<&dyn LocaleProvider>,
    ) -> String {
        let resolved = resolve_language(setting, provider).to_owned();
        let mut guard = self.state.write().expect("translator lock poisoned");
        guard.language = resolved.clone();
        resolved
    }

    pub fn get_locale_dict(&self, lang: &str) -> BTreeMap<String, String> {
        let resolved = normalize_lang_code(Some(lang)).unwrap_or(DEFAULT_LANGUAGE);
        let guard = self.state.read().expect("translator lock poisoned");
        let mut out = BTreeMap::new();
        if let Some(bundle) = guard.bundles.get(resolved) {
            for (k, v) in bundle {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    pub fn t(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.t_lang(key, None, args)
    }

    pub fn t_lang(&self, key: &str, lang: Option<&str>, args: &[(&str, &str)]) -> String {
        let guard = self.state.read().expect("translator lock poisoned");
        let target_lang = match lang {
            Some(l) => resolve_language(Some(l), None),
            None => guard.language.as_str(),
        };

        let template = lookup_non_empty(&guard.bundles, target_lang, key)
            .or_else(|| lookup_non_empty(&guard.bundles, DEFAULT_LANGUAGE, key))
            .unwrap_or(key);

        format_safe(template, args)
    }
}

fn lookup_non_empty<'a>(
    bundles: &'a HashMap<String, HashMap<String, String>>,
    lang: &str,
    key: &str,
) -> Option<&'a str> {
    let val = bundles.get(lang)?.get(key)?;
    if val.trim().is_empty() {
        None
    } else {
        Some(val.as_str())
    }
}

/// Safe Python `format_map(_SafeFormatDict(**params))` equivalent:
/// missing `{name}` stays `"{name}"`, `{{`/`}}` unescape, malformed braces return `template`.
fn format_safe(template: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() {
        return template.to_owned();
    }

    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    if inner == '{' {
                        return template.to_owned();
                    }
                    name.push(inner);
                }
                if !closed || name.is_empty() {
                    return template.to_owned();
                }
                if let Some((_, val)) = args.iter().find(|(k, _)| *k == name) {
                    out.push_str(val);
                } else {
                    out.push('{');
                    out.push_str(&name);
                    out.push('}');
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return template.to_owned();
                }
            }
            other => out.push(other),
        }
    }
    out
}

pub fn global() -> &'static Translator {
    GLOBAL_TRANSLATOR.get_or_init(|| Translator::embedded(None, None))
}

pub fn get_language() -> String {
    global().get_language()
}

pub fn set_language(setting: Option<&str>, provider: Option<&dyn LocaleProvider>) -> String {
    global().set_language(setting, provider)
}

pub fn get_locale_dict(lang: &str) -> BTreeMap<String, String> {
    global().get_locale_dict(lang)
}

pub fn t(key: &str, args: &[(&str, &str)]) -> String {
    global().t(key, args)
}

pub fn t_lang(key: &str, lang: Option<&str>, args: &[(&str, &str)]) -> String {
    global().t_lang(key, lang, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    struct MockLocale(&'static str);
    impl LocaleProvider for MockLocale {
        fn system_language_tag(&self) -> String {
            self.0.to_owned()
        }
    }

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut chars = s.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '{' {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    continue;
                }
                let mut name = String::new();
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                    name.push(inner);
                }
                if !name.is_empty() {
                    out.insert(name);
                }
            }
        }
        out
    }

    #[test]
    fn embedded_vi_and_en_bundles_have_exact_key_and_placeholder_parity() {
        let tr = Translator::embedded(Some("en"), None);
        let en = tr.get_locale_dict("en");
        let en_keys: BTreeSet<_> = en.keys().collect();
        assert!(en.len() >= 99);

        for lang in SUPPORTED_LANGUAGES {
            let dict = tr.get_locale_dict(lang);
            assert_eq!(dict.len(), en.len(), "key count mismatch for {lang}");
            let keys: BTreeSet<_> = dict.keys().collect();
            assert_eq!(keys, en_keys, "key set mismatch for {lang}");

            for (k, v) in &dict {
                assert!(!v.trim().is_empty(), "empty {lang} value for {k}");
                assert_eq!(
                    extract_placeholders(v),
                    extract_placeholders(&en[k]),
                    "placeholder mismatch for {lang}:{k}"
                );
            }
        }

        for required in [
            "tray.tooltip.connected",
            "hud.state.arrived",
            "hud.state.floor_mismatch",
            "hud.state.lost",
            "hud.idle.connect_map",
            "hud.idle.enable_filters",
            "diag.default_reason",
            "toast.synced.title",
            "toast.route.loaded_detail",
            "toast.map_update.updated_detail",
            "uipi.warning.title",
            "borderless.already_running",
            "hdr.warning.title",
        ] {
            assert!(
                en.keys().any(|k| k == required || k.starts_with(required)),
                "missing domain key/prefix: {required}"
            );
        }
    }

    #[test]
    fn resolve_language_priority_with_locale_provider() {
        let vi_prov = MockLocale("vi-VN");
        let en_prov = MockLocale("en_US.UTF-8");
        let ja_prov = MockLocale("ja-JP");
        let ru_prov = MockLocale("ru-RU");
        let fr_prov = MockLocale("fr-FR");

        assert_eq!(resolve_language(Some("vi"), Some(&en_prov)), "vi");
        assert_eq!(resolve_language(Some("ENGLISH"), Some(&vi_prov)), "en");
        assert_eq!(resolve_language(Some("ja-JP"), Some(&en_prov)), "ja");
        assert_eq!(resolve_language(Some("japanese"), Some(&vi_prov)), "ja");
        assert_eq!(resolve_language(Some("ru-RU"), Some(&en_prov)), "ru");
        assert_eq!(resolve_language(Some("russian"), Some(&vi_prov)), "ru");
        assert_eq!(resolve_language(Some("auto"), Some(&vi_prov)), "vi");
        assert_eq!(resolve_language(Some("auto"), Some(&ja_prov)), "ja");
        assert_eq!(resolve_language(Some("auto"), Some(&ru_prov)), "ru");
        assert_eq!(resolve_language(Some("system"), Some(&en_prov)), "en");
        assert_eq!(resolve_language(None, Some(&vi_prov)), "vi");
        assert_eq!(resolve_language(None, Some(&ja_prov)), "ja");
        assert_eq!(resolve_language(None, Some(&ru_prov)), "ru");
        assert_eq!(resolve_language(Some("auto"), Some(&fr_prov)), "en");
        for tag in ["zh", "zh-CN", "zh_CN.UTF-8", "zh-SG", "zh-Hans", "zh-Hans-CN", "ZH-HANS"] {
            assert_eq!(normalize_lang_code(Some(tag)), Some("zh-hans"), "{tag}");
        }
        // Traditional Chinese is not Simplified Chinese.
        for tag in ["zh-TW", "zh-HK", "zh-MO", "zh-Hant", "zh-Hant-TW", "zh_TW.UTF-8"] {
            assert_eq!(normalize_lang_code(Some(tag)), None, "{tag}");
        }
        assert_eq!(resolve_language(Some("auto"), Some(&MockLocale("zh-CN"))), "zh-hans");
    }

    #[test]
    fn translator_fallback_and_safe_format_dict() {
        let mut bundles = HashMap::new();
        let mut vi = HashMap::new();
        vi.insert("empty_val".to_owned(), "".to_owned());
        vi.insert("ws_val".to_owned(), "   \t\n  ".to_owned());
        vi.insert("both_empty".to_owned(), "   ".to_owned());
        vi.insert("greet".to_owned(), "Xin chào {name}, map {map}!".to_owned());

        let mut en = HashMap::new();
        en.insert("empty_val".to_owned(), "Fallback EN".to_owned());
        en.insert("ws_val".to_owned(), "Whitespace EN".to_owned());
        en.insert("both_empty".to_owned(), "".to_owned());
        en.insert("en_only".to_owned(), "Only English".to_owned());

        bundles.insert("vi".to_owned(), vi);
        bundles.insert("en".to_owned(), en);

        let tr = Translator::from_bundles(bundles, Some("vi"), None);
        assert_eq!(tr.t("empty_val", &[]), "Fallback EN");
        assert_eq!(tr.t("ws_val", &[]), "Whitespace EN");
        assert_eq!(tr.t("both_empty", &[]), "both_empty");
        assert_eq!(tr.t("en_only", &[]), "Only English");
        assert_eq!(tr.t("missing.key", &[]), "missing.key");
        assert_eq!(
            tr.t("greet", &[("name", "Traveler")]),
            "Xin chào Traveler, map {map}!"
        );
    }

    #[test]
    fn real_bundle_interpolation_matches_python_suite() {
        let tr = Translator::embedded(Some("en"), None);
        let floor_msg = tr.t_lang(
            "hud.state.floor_mismatch",
            Some("vi"),
            &[("player_floor", "G"), ("target_floor", "B2")],
        );
        assert!(floor_msg.contains("G") && floor_msg.contains("B2"));

        let route_msg = tr.t_lang(
            "toast.route.loaded_detail",
            Some("en"),
            &[("sections", "7")],
        );
        assert!(route_msg.contains("(7 sections)"));

        let map_msg = tr.t_lang(
            "toast.map_update.updated_detail",
            Some("vi"),
            &[("count", "12")],
        );
        assert!(map_msg.contains("12") && !map_msg.contains("{count}"));
    }

    #[test]
    fn get_locale_dict_falls_back_to_default_en_for_auto_and_unknown_without_env_leakage() {
        let tr = Translator::embedded(Some("vi"), None);
        let en = tr.get_locale_dict("en");
        assert_eq!(normalize_lang_code(Some("auto")), None);
        assert_eq!(normalize_lang_code(Some("unknown")), None);
        assert_eq!(tr.get_locale_dict("auto"), en);
        assert_eq!(tr.get_locale_dict("system"), en);
        assert_eq!(tr.get_locale_dict("unknown"), en);
        assert_eq!(tr.get_locale_dict(""), en);
        assert_eq!(tr.get_locale_dict("VI-VN"), tr.get_locale_dict("vi"));
        assert_eq!(tr.get_locale_dict("ja-JP"), tr.get_locale_dict("ja"));
        assert_eq!(tr.get_locale_dict("ru-RU"), tr.get_locale_dict("ru"));
        assert_eq!(tr.get_locale_dict("zh-CN"), tr.get_locale_dict("zh-hans"));
        assert_ne!(tr.get_locale_dict("zh-hans"), en);
    }
}
