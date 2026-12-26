//! Word-boundary-safe character -> ascension material search aliases for the Route Center.
//!
//! Lets users type a character name in VI, EN, JA, or RU (e.g. `Furina`, `Mavuika`, `雷電`,
//! `нёвиллет`, `lôi thần`) and immediately surface matching local specialty and enemy-drop
//! farming routes, alongside a localized hint explaining why those packs matched.

pub(crate) struct CharacterMatEntry {
    pub display_name: &'static str,
    /// Normalized lowercase ASCII/VI-folded, Hiragana (for JA), or Cyrillic (`ё` -> `е`) aliases.
    pub aliases: &'static [&'static str],
    /// Normalized substring/token terms matched against a pack's searchable haystack
    /// (first term(s) = local specialty, trailing term(s) = enemy drop family).
    pub material_terms: &'static [&'static str],
    pub hint_vi: &'static str,
    pub hint_en: &'static str,
    pub hint_ja: &'static str,
    pub hint_ru: &'static str,
    pub name_zh: &'static str,
    pub hint_zh: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CharacterSearchMatch {
    pub display_name: &'static str,
    pub material_terms: &'static [&'static str],
    pub hint_label: String,
}

/// Returns the score bonus for matching a character's material term list:
/// `60` for the primary local specialty (index 0 or 1), `45` for secondary/enemy materials.
pub(crate) fn score_character_material_match(norm_haystack: &str, terms: &[&str]) -> i32 {
    for (idx, &term) in terms.iter().enumerate() {
        if !term.is_empty() && norm_haystack.contains(term) {
            return if idx < 2 { 60 } else { 45 };
        }
    }
    0
}

fn has_cjk_or_kana(s: &str) -> bool {
    s.chars().any(|c| c >= '\u{3040}')
}

/// Matches a normalized query string (`normalize_search_text`) against playable Genshin characters.
///
/// Uses strict word-boundary matching for ASCII/Latin/Cyrillic aliases so short names like `ei`,
/// `ifa`, or `jean` never false-match unrelated words such as `before`, `heart`, or `craft`.
pub(crate) fn match_character_query(
    norm_query: &str,
    short_lang: &str,
) -> Option<CharacterSearchMatch> {
    let q = norm_query.trim();
    if q.is_empty() {
        return None;
    }
    let padded = format!(" {q} ");
    let compact_q = if has_cjk_or_kana(q) {
        q.replace(' ', "")
    } else {
        String::new()
    };

    // Prefer the longest matching alias so multi-word names win over shorter prefixes.
    let mut best: Option<(usize, &CharacterMatEntry)> = None;
    for entry in CHARACTER_MAT_ENTRIES {
        for &alias in entry.aliases {
            if alias.is_empty() {
                continue;
            }
            let matched = if has_cjk_or_kana(alias) {
                let char_len = alias.chars().count();
                if char_len >= 2 {
                    q == alias
                        || padded.contains(&format!(" {alias} "))
                        || (!compact_q.is_empty() && compact_q.contains(alias))
                } else {
                    q == alias
                }
            } else {
                padded.contains(&format!(" {alias} "))
            };
            if matched {
                let weight = alias.chars().count();
                if best.is_none_or(|(bw, _)| weight > bw) {
                    best = Some((weight, entry));
                }
            }
        }
    }

    let (_, entry) = best?;
    let hint_text = match short_lang {
        "vi" => entry.hint_vi,
        "ja" => entry.hint_ja,
        "ru" => entry.hint_ru,
        "zh-hans" => entry.hint_zh,
        _ => entry.hint_en,
    };
    let shown_name = if short_lang == "zh-hans" { entry.name_zh } else { entry.display_name };
    Some(CharacterSearchMatch {
        display_name: entry.display_name,
        material_terms: entry.material_terms,
        hint_label: format!("{shown_name} → {hint_text}"),
    })
}

const CHARACTER_MAT_ENTRIES: &[CharacterMatEntry] = &[
    // --- Fontaine ---
    CharacterMatEntry {
        display_name: "Furina",
        aliases: &["furina", "focalors", "ふりーな", "芙宁娜", "фурина"],
        material_terms: &["lakelight lily", "湖光铃兰", "whopperflower", "骗骗花"],
        hint_vi: "Lily Ánh Sáng Hồ Nước · Hoa Lừa Dối",
        hint_en: "Lakelight Lily · Whopperflower",
        hint_ja: "湖光の鈴蘭 · トリックフラワー",
        hint_ru: "Лилия озёрного света · Попрыгунья",
        name_zh: "芙宁娜",
        hint_zh: "湖光铃兰 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Neuvillette",
        aliases: &["neuvillette", "neuvi", "neuv", "ぬゔぃれっと", "那维莱特", "невиллет"],
        material_terms: &["lumitoile", "幽光星星", "fontemer", "原海异种"],
        hint_vi: "Ánh Sao U Quang · Dị Chủng Biển Sâu",
        hint_en: "Lumitoile · Fontemer Aberrant",
        hint_ja: "幽光スター · 原海アベラント",
        hint_ru: "Люмитуар · Инородцы Фонтмера",
        name_zh: "那维莱特",
        hint_zh: "幽光星星 · 原海异种",
    },
    CharacterMatEntry {
        display_name: "Arlecchino",
        aliases: &["arlecchino", "arle", "knave", "father", "あるれっきーの", "阿蕾奇诺", "арлекино"],
        material_terms: &["rainbow rose", "虹彩蔷薇", "fatui", "愚人众"],
        hint_vi: "Tường Vi Cầu Vồng · Quân Tiên Phong Fatui",
        hint_en: "Rainbow Rose · Fatui Insignia",
        hint_ja: "レインボーローズ · ファデュイ",
        hint_ru: "Радужная роза · Фатуи",
        name_zh: "阿蕾奇诺",
        hint_zh: "虹彩蔷薇 · 愚人众",
    },
    CharacterMatEntry {
        display_name: "Clorinde",
        aliases: &["clorinde", "くろりんで", "克洛琳德", "клоринда"],
        material_terms: &["lumitoile", "幽光星星", "fontemer", "原海异种"],
        hint_vi: "Ánh Sao U Quang · Dị Chủng Biển Sâu",
        hint_en: "Lumitoile · Fontemer Aberrant",
        hint_ja: "ルミトワール · 原海アベラント",
        hint_ru: "Люмитуар · Инородцы Фонтмера",
        name_zh: "克洛琳德",
        hint_zh: "幽光星星 · 原海异种",
    },
    CharacterMatEntry {
        display_name: "Navia",
        aliases: &["navia", "なゔぃあ", "娜维娅", "навия"],
        material_terms: &["spring of the first dewdrop", "初露之源", "fontemer", "原海异种"],
        hint_vi: "Giọt Sương Ban Sớm · Dị Chủng Biển Sâu",
        hint_en: "Spring of the First Dewdrop · Fontemer Aberrant",
        hint_ja: "初露の源 · 原海アベラント",
        hint_ru: "Источник первой росы · Инородцы Фонтмера",
        name_zh: "娜维娅",
        hint_zh: "初露之源 · 原海异种",
    },
    CharacterMatEntry {
        display_name: "Wriothesley",
        aliases: &["wriothesley", "wrio", "りおせすり", "莱欧斯利", "ризли"],
        material_terms: &["subdetection unit", "子探测单元", "clockwork meka", "发条机关"],
        hint_vi: "Đơn Vị Thăm Dò Phụ Trợ · Robot Dây Cót",
        hint_en: "Subdetection Unit · Clockwork Meka",
        hint_ja: "探測ユニット · マシナリー",
        hint_ru: "Субдетекторный модуль · Мек",
        name_zh: "莱欧斯利",
        hint_zh: "子探测单元 · 发条机关",
    },
    CharacterMatEntry {
        display_name: "Lyney",
        aliases: &["lyney", "りにー", "林尼", "лини"],
        material_terms: &["rainbow rose", "虹彩蔷薇", "fatui", "愚人众"],
        hint_vi: "Tường Vi Cầu Vồng · Quân Tiên Phong Fatui",
        hint_en: "Rainbow Rose · Fatui Insignia",
        hint_ja: "レインボーローズ · ファデュイ",
        hint_ru: "Радужная роза · Фатуи",
        name_zh: "林尼",
        hint_zh: "虹彩蔷薇 · 愚人众",
    },
    CharacterMatEntry {
        display_name: "Sigewinne",
        aliases: &["sigewinne", "しぐうぃん", "希格雯", "сиджвин"],
        material_terms: &["romaritime flower", "海露花", "fontemer", "原海异种"],
        hint_vi: "Hoa Romaritime · Dị Chủng Biển Sâu",
        hint_en: "Romaritime Flower · Fontemer Aberrant",
        hint_ja: "海露花 · 原海アベラント",
        hint_ru: "Ромарин · Инородцы Фонтмера",
        name_zh: "希格雯",
        hint_zh: "海露花 · 原海异种",
    },
    CharacterMatEntry {
        display_name: "Emilie",
        aliases: &["emilie", "えみりえ", "艾梅莉埃", "эмилия"],
        material_terms: &["lakelight lily", "湖光铃兰", "clockwork meka", "发条机关"],
        hint_vi: "Lily Ánh Sáng Hồ Nước · Robot Dây Cót",
        hint_en: "Lakelight Lily · Clockwork Meka",
        hint_ja: "湖光の鈴蘭 · マシナリー",
        hint_ru: "Лилия озёрного света · Мек",
        name_zh: "艾梅莉埃",
        hint_zh: "湖光铃兰 · 发条机关",
    },
    CharacterMatEntry {
        display_name: "Escoffier",
        aliases: &["escoffier", "えすこふぃえ", "爱可菲", "эскофье"],
        material_terms: &["beryl conch", "苍晶螺", "clockwork meka", "发条机关"],
        hint_vi: "Ốc Beryl · Robot Dây Cót",
        hint_en: "Beryl Conch · Clockwork Meka",
        hint_ja: "蒼晶螺 · マシナリー",
        hint_ru: "Берилловая ракушка · Мек",
        name_zh: "爱可菲",
        hint_zh: "苍晶螺 · 发条机关",
    },
    CharacterMatEntry {
        display_name: "Charlotte",
        aliases: &["charlotte", "しゃるろっと", "夏洛蒂", "шарлотта"],
        material_terms: &["beryl conch", "苍晶螺", "clockwork meka", "发条机关"],
        hint_vi: "Ốc Beryl · Robot Dây Cót",
        hint_en: "Beryl Conch · Clockwork Meka",
        hint_ja: "蒼晶螺 · マシナリー",
        hint_ru: "Берилловая ракушка · Мек",
        name_zh: "夏洛蒂",
        hint_zh: "苍晶螺 · 发条机关",
    },
    CharacterMatEntry {
        display_name: "Chevreuse",
        aliases: &["chevreuse", "chev", "しゅゔるーず", "夏沃蕾", "шеврез"],
        material_terms: &["lumidouce bell", "柔灯铃", "clockwork meka", "发条机关"],
        hint_vi: "Hoa Lumidouce · Robot Dây Cót",
        hint_en: "Lumidouce Bell · Clockwork Meka",
        hint_ja: "ルミドゥースベル · マシナリー",
        hint_ru: "Ландыш · Мек",
        name_zh: "夏沃蕾",
        hint_zh: "柔灯铃 · 发条机关",
    },
    // --- Natlan ---
    CharacterMatEntry {
        display_name: "Mavuika",
        aliases: &["mavuika", "hoa than", "まーゔぃか", "玛薇卡", "мавуика"],
        material_terms: &["withering purpurbloom", "枯叶紫英", "tribal warrior", "部族龙形武士"],
        hint_vi: "Hoa Tím Héo Úa · Chiến Sĩ Bộ Lạc",
        hint_en: "Withering Purpurbloom · Tribal Warriors",
        hint_ja: "枯れ紫英 · 部族竜戦士",
        hint_ru: "Иссушённый пурпурноцвет · Воины племён",
        name_zh: "玛薇卡",
        hint_zh: "枯叶紫英 · 部族龙形武士",
    },
    CharacterMatEntry {
        display_name: "Citlali",
        aliases: &["citlali", "しとらり", "茜特菈莉", "ситлали"],
        material_terms: &["quenepa berry", "青蜜莓", "saurian", "纳塔龙众"],
        hint_vi: "Quả Quenepa · Rồng Natlan",
        hint_en: "Quenepa Berry · Natlan Saurians",
        hint_ja: "ケネパベリー · ナタの竜",
        hint_ru: "Ягода квенепа · Заврианы Натлана",
        name_zh: "茜特菈莉",
        hint_zh: "青蜜莓 · 纳塔龙众",
    },
    CharacterMatEntry {
        display_name: "Xilonen",
        aliases: &["xilonen", "しろねん", "希诺宁", "шилонен"],
        material_terms: &["brilliant chrysanthemum", "灼灼彩菊", "tribal warrior", "部族龙形武士"],
        hint_vi: "Cúc Rực Rỡ · Chiến Sĩ Bộ Lạc",
        hint_en: "Brilliant Chrysanthemum · Tribal Warriors",
        hint_ja: "シャクギク · 部族竜戦士",
        hint_ru: "Сверкающая хризантема · Воины племён",
        name_zh: "希诺宁",
        hint_zh: "灼灼彩菊 · 部族龙形武士",
    },
    CharacterMatEntry {
        display_name: "Kinich",
        aliases: &["kinich", "きにーち", "基尼奇", "кинич"],
        material_terms: &["saurian claw succulent", "肉龙掌", "saurian", "纳塔龙众"],
        hint_vi: "Sen Đá Saurian · Rồng Natlan",
        hint_en: "Saurian Claw Succulent · Natlan Saurians",
        hint_ja: "サウリアンの爪 · ナタの竜",
        hint_ru: "Суккулент когтя завриана · Заврианы",
        name_zh: "基尼奇",
        hint_zh: "肉龙掌 · 纳塔龙众",
    },
    CharacterMatEntry {
        display_name: "Mualani",
        aliases: &["mualani", "むあらに", "玛拉妮", "муалани"],
        material_terms: &["sprayfeather gill", "浪沫羽鳃", "tribal warrior", "部族龙形武士"],
        hint_vi: "Mang Bọt Biển · Chiến Sĩ Bộ Lạc",
        hint_en: "Sprayfeather Gill · Tribal Warriors",
        hint_ja: "波しぶきのエラ · 部族竜戦士",
        hint_ru: "Брызговое перо · Воины племён",
        name_zh: "玛拉妮",
        hint_zh: "浪沫羽鳃 · 部族龙形武士",
    },
    CharacterMatEntry {
        display_name: "Chasca",
        aliases: &["chasca", "ちゃすか", "恰斯卡", "часка"],
        material_terms: &["withering purpurbloom", "枯叶紫英", "saurian", "纳塔龙众"],
        hint_vi: "Hoa Tím Héo Úa · Rồng Natlan",
        hint_en: "Withering Purpurbloom · Natlan Saurians",
        hint_ja: "枯れ紫英 · ナタの竜",
        hint_ru: "Иссушённый пурпурноцвет · Заврианы",
        name_zh: "恰斯卡",
        hint_zh: "枯叶紫英 · 纳塔龙众",
    },
    CharacterMatEntry {
        display_name: "Varesa",
        aliases: &["varesa", "ゔぁれさ", "瓦雷莎", "вареса"],
        material_terms: &["skysplit gembloom", "云岩裂叶", "saurian", "纳塔龙众"],
        hint_vi: "Hoa Ngọc Lan Skysplit · Rồng Natlan",
        hint_en: "Skysplit Gembloom · Natlan Saurians",
        hint_ja: "雲岩の裂け葉 · ナタの竜",
        hint_ru: "Небесный самоцвет · Заврианы",
        name_zh: "瓦雷莎",
        hint_zh: "云岩裂叶 · 纳塔龙众",
    },
    CharacterMatEntry {
        display_name: "Ororon",
        aliases: &["ororon", "おろろん", "欧洛伦", "оророн"],
        material_terms: &["glowing hornshroom", "微光角菌", "saurian", "纳塔龙众"],
        hint_vi: "Nấm Sừng Phát Sáng · Rồng Natlan",
        hint_en: "Glowing Hornshroom · Natlan Saurians",
        hint_ja: "光る角茸 · ナタの竜",
        hint_ru: "Светящийся рогогриб · Заврианы",
        name_zh: "欧洛伦",
        hint_zh: "微光角菌 · 纳塔龙众",
    },
    CharacterMatEntry {
        display_name: "Iansan",
        aliases: &["iansan", "いあんさ", "伊安珊", "иансан"],
        material_terms: &["dracolite", "琉鳞石", "tribal warrior", "部族龙形武士"],
        hint_vi: "Dracolite · Chiến Sĩ Bộ Lạc",
        hint_en: "Dracolite · Tribal Warriors",
        hint_ja: "ドラコライト · 部族竜戦士",
        hint_ru: "Драколит · Воины племён",
        name_zh: "伊安珊",
        hint_zh: "琉鳞石 · 部族龙形武士",
    },
    CharacterMatEntry {
        display_name: "Kachina",
        aliases: &["kachina", "かちーな", "卡齐娜", "качина"],
        material_terms: &["quenepa berry", "青蜜莓", "tribal warrior", "部族龙形武士"],
        hint_vi: "Quả Quenepa · Chiến Sĩ Bộ Lạc",
        hint_en: "Quenepa Berry · Tribal Warriors",
        hint_ja: "ケネパベリー · 部族竜戦士",
        hint_ru: "Ягода квенепа · Воины племён",
        name_zh: "卡齐娜",
        hint_zh: "青蜜莓 · 部族龙形武士",
    },
    CharacterMatEntry {
        display_name: "Ifa",
        aliases: &["ifa", "いふぁ", "伊法", "ифа"],
        material_terms: &["saurian claw succulent", "肉龙掌", "saurian", "纳塔龙众"],
        hint_vi: "Sen Đá Saurian · Rồng Natlan",
        hint_en: "Saurian Claw Succulent · Natlan Saurians",
        hint_ja: "サウリアンの爪 · ナタの竜",
        hint_ru: "Суккулент когтя завриана · Заврианы",
        name_zh: "伊法",
        hint_zh: "肉龙掌 · 纳塔龙众",
    },
    // --- Sumeru ---
    CharacterMatEntry {
        display_name: "Nahida",
        aliases: &["nahida", "thao than", "なひーだ", "纳西妲", "нахида"],
        material_terms: &["kalpalata lotus", "劫波莲", "fungi", "蕈兽"],
        hint_vi: "Sen Kalpalata · Nấm Quỷ",
        hint_en: "Kalpalata Lotus · Fungi",
        hint_ja: "カルパラタ蓮 · キノコン",
        hint_ru: "Лотос кальпалата · Плесенники",
        name_zh: "纳西妲",
        hint_zh: "劫波莲 · 蕈兽",
    },
    CharacterMatEntry {
        display_name: "Alhaitham",
        aliases: &["alhaitham", "haitham", "あるはいぜん", "艾尔海森", "аль хайтам", "альхайтам"],
        material_terms: &["sand grease pupa", "沙脂蛹", "eremite", "镀金旅团"],
        hint_vi: "Nhộng Cát · Eremite",
        hint_en: "Sand Grease Pupa · Eremites",
        hint_ja: "砂脂の蛹 · エルマイト旅団",
        hint_ru: "Личинка песчаного жировика · Пустынники",
        name_zh: "艾尔海森",
        hint_zh: "沙脂蛹 · 镀金旅团",
    },
    CharacterMatEntry {
        display_name: "Nilou",
        aliases: &["nilou", "にぃろう", "妮露", "нилу"],
        material_terms: &["padisarah", "帕蒂沙兰", "fungi", "蕈兽"],
        hint_vi: "Hoa Padisarah · Nấm Quỷ",
        hint_en: "Padisarah · Fungi",
        hint_ja: "パティサラ · キノコン",
        hint_ru: "Падисара · Плесенники",
        name_zh: "妮露",
        hint_zh: "帕蒂沙兰 · 蕈兽",
    },
    CharacterMatEntry {
        display_name: "Cyno",
        aliases: &["cyno", "せの", "赛诺", "сайно"],
        material_terms: &["scarab", "圣金虫", "samachurl", "丘丘萨满"],
        hint_vi: "Bọ Thánh Kim · Pháp Sư Hilichurl",
        hint_en: "Scarab · Samachurl Scrolls",
        hint_ja: "スカラベ · ヒルチャールシャーマン",
        hint_ru: "Скарабей · Шамачурлы",
        name_zh: "赛诺",
        hint_zh: "圣金虫 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Tighnari",
        aliases: &["tighnari", "てぃなり", "提纳里", "тигнари"],
        material_terms: &["nilotpala lotus", "月莲", "fungi", "蕈兽"],
        hint_vi: "Sen Nilotpala · Nấm Quỷ",
        hint_en: "Nilotpala Lotus · Fungi",
        hint_ja: "サウマラタ蓮 · キノコン",
        hint_ru: "Лотос нилотпала · Плесенники",
        name_zh: "提纳里",
        hint_zh: "月莲 · 蕈兽",
    },
    CharacterMatEntry {
        display_name: "Wanderer",
        aliases: &["wanderer", "scaramouche", "scara", "kunikuzushi", "ほうろうしゃ", "流浪者", "散兵", "странник"],
        material_terms: &["rukkhashava", "树王圣体菇", "nobushi", "野伏众"],
        hint_vi: "Nấm Thánh Rukkhashava · Nobushi",
        hint_en: "Rukkhashava Mushrooms · Handguard (Nobushi)",
        hint_ja: "ルッカデヴァータダケ · 野伏衆",
        hint_ru: "Грибы руккхашава · Нобуси (гарды)",
        name_zh: "流浪者",
        hint_zh: "树王圣体菇 · 野伏众",
    },
    CharacterMatEntry {
        display_name: "Dehya",
        aliases: &["dehya", "でぃしあ", "迪希雅", "дэхья"],
        material_terms: &["sand grease pupa", "沙脂蛹", "eremite", "镀金旅团"],
        hint_vi: "Nhộng Cát · Eremite",
        hint_en: "Sand Grease Pupa · Eremites",
        hint_ja: "砂脂の蛹 · エルマイト旅団",
        hint_ru: "Личинка песчаного жировика · Пустынники",
        name_zh: "迪希雅",
        hint_zh: "沙脂蛹 · 镀金旅团",
    },
    CharacterMatEntry {
        display_name: "Faruzan",
        aliases: &["faruzan", "ふぁるざん", "珐露珊", "фарузан"],
        material_terms: &["henna berry", "赤念果", "eremite", "镀金旅团"],
        hint_vi: "Quả Xích Niệm · Eremite",
        hint_en: "Henna Berry · Eremites",
        hint_ja: "赤念の実 · エルマイト旅団",
        hint_ru: "Плод хенны · Пустынники",
        name_zh: "珐露珊",
        hint_zh: "赤念果 · 镀金旅团",
    },
    CharacterMatEntry {
        display_name: "Layla",
        aliases: &["layla", "れいら", "莱依拉", "лайла"],
        material_terms: &["nilotpala lotus", "月莲", "samachurl", "丘丘萨满"],
        hint_vi: "Sen Nilotpala · Pháp Sư Hilichurl",
        hint_en: "Nilotpala Lotus · Samachurl Scrolls",
        hint_ja: "サウマラタ蓮 · ヒルチャールシャーマン",
        hint_ru: "Лотос нилотпала · Шамачурлы",
        name_zh: "莱依拉",
        hint_zh: "月莲 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Sethos",
        aliases: &["sethos", "せとす", "赛索斯", "сетос"],
        material_terms: &["trishiraite", "万相石", "eremite", "镀金旅团"],
        hint_vi: "Trishiraite · Eremite",
        hint_en: "Trishiraite · Eremites",
        hint_ja: "万相石 · エルマイト旅団",
        hint_ru: "Тришираит · Пустынники",
        name_zh: "赛索斯",
        hint_zh: "万相石 · 镀金旅团",
    },
    // --- Inazuma ---
    CharacterMatEntry {
        display_name: "Raiden Shogun",
        aliases: &["raiden", "shogun", "ei", "loi than", "らいでん", "雷電", "雷电", "雷电将军", "райдэн", "сегун"],
        material_terms: &["amakumo fruit", "天云草实", "nobushi", "野伏众"],
        hint_vi: "Quả Amakumo · Nobushi (Tsuba)",
        hint_en: "Amakumo Fruit · Handguard (Nobushi)",
        hint_ja: "天雲草の実 · 野伏衆 (鍔)",
        hint_ru: "Плод облачной травы · Нобуси (гарды)",
        name_zh: "雷电将军",
        hint_zh: "天云草实 · 野伏众",
    },
    CharacterMatEntry {
        display_name: "Kazuha",
        aliases: &["kazuha", "かずは", "枫原万叶", "万叶", "кадзуха"],
        material_terms: &["sea ganoderma", "海灵芝", "treasure hoarder", "盗宝团"],
        hint_vi: "Hải Linh Chi · Đạo Bảo Đoàn",
        hint_en: "Sea Ganoderma · Treasure Hoarders",
        hint_ja: "ウミレイシ · 宝盗団",
        hint_ru: "Морской гриб · Похитители сокровищ",
        name_zh: "枫原万叶",
        hint_zh: "海灵芝 · 盗宝团",
    },
    CharacterMatEntry {
        display_name: "Ayaka",
        aliases: &["ayaka", "あやか", "神里绫华", "绫华", "аяка"],
        material_terms: &["sakura bloom", "绯樱绣球", "nobushi", "野伏众"],
        hint_vi: "Tú Cầu Anh Đào · Nobushi (Tsuba)",
        hint_en: "Sakura Bloom · Handguard (Nobushi)",
        hint_ja: "緋櫻毬 · 野伏衆 (鍔)",
        hint_ru: "Цвет сакуры · Нобуси (гарды)",
        name_zh: "神里绫华",
        hint_zh: "绯樱绣球 · 野伏众",
    },
    CharacterMatEntry {
        display_name: "Ayato",
        aliases: &["ayato", "あやと", "神里绫人", "绫人", "аято"],
        material_terms: &["sakura bloom", "绯樱绣球", "nobushi", "野伏众"],
        hint_vi: "Tú Cầu Anh Đào · Nobushi (Tsuba)",
        hint_en: "Sakura Bloom · Handguard (Nobushi)",
        hint_ja: "緋櫻毬 · 野伏衆 (鍔)",
        hint_ru: "Цвет сакуры · Нобуси (гарды)",
        name_zh: "神里绫人",
        hint_zh: "绯樱绣球 · 野伏众",
    },
    CharacterMatEntry {
        display_name: "Yae Miko",
        aliases: &["yae", "miko", "yae miko", "やえ", "八重神子", "яэ мико"],
        material_terms: &["sea ganoderma", "海灵芝", "nobushi", "野伏众"],
        hint_vi: "Hải Linh Chi · Nobushi (Tsuba)",
        hint_en: "Sea Ganoderma · Handguard (Nobushi)",
        hint_ja: "ウミレイシ · 野伏衆 (鍔)",
        hint_ru: "Морской гриб · Нобуси (гарды)",
        name_zh: "八重神子",
        hint_zh: "海灵芝 · 野伏众",
    },
    CharacterMatEntry {
        display_name: "Kokomi",
        aliases: &["kokomi", "ここみ", "珊瑚宫心海", "心海", "кокоми"],
        material_terms: &["sango pearl", "珊瑚真珠", "specter", "飘浮灵"],
        hint_vi: "Trân Châu San Hô · Bóng Ma (Specter)",
        hint_en: "Sango Pearl · Specters",
        hint_ja: "珊瑚真珠 · フライム",
        hint_ru: "Жемчужина санго · Призраки",
        name_zh: "珊瑚宫心海",
        hint_zh: "珊瑚真珠 · 飘浮灵",
    },
    CharacterMatEntry {
        display_name: "Yoimiya",
        aliases: &["yoimiya", "よいみや", "宵宫", "еимия"],
        material_terms: &["naku weed", "鸣草", "samachurl", "丘丘萨满"],
        hint_vi: "Cỏ Naku · Pháp Sư Hilichurl",
        hint_en: "Naku Weed · Samachurl Scrolls",
        hint_ja: "鳴草 · ヒルチャールシャーマン",
        hint_ru: "Трава наку · Шамачурлы",
        name_zh: "宵宫",
        hint_zh: "鸣草 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Itto",
        aliases: &["itto", "arataki itto", "いっと", "荒泷一斗", "итто"],
        material_terms: &["onikabuto", "鬼兜虫", "slime", "史莱姆"],
        hint_vi: "Onikabuto · Slime",
        hint_en: "Onikabuto · Slimes",
        hint_ja: "オニカブトムシ · スライム",
        hint_ru: "Оникабуто · Слаймы",
        name_zh: "荒泷一斗",
        hint_zh: "鬼兜虫 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Kuki Shinobu",
        aliases: &["kuki", "shinobu", "しのぶ", "久岐忍", "синобу", "куки"],
        material_terms: &["naku weed", "鸣草", "specter", "飘浮灵"],
        hint_vi: "Cỏ Naku · Bóng Ma (Specter)",
        hint_en: "Naku Weed · Specters",
        hint_ja: "鳴草 · フライム",
        hint_ru: "Трава наку · Призраки",
        name_zh: "久岐忍",
        hint_zh: "鸣草 · 飘浮灵",
    },
    CharacterMatEntry {
        display_name: "Chiori",
        aliases: &["chiori", "ちおり", "千织", "тиори"],
        material_terms: &["dendrobium", "血斛", "specter", "飘浮灵"],
        hint_vi: "Hoa Lan Máu · Bóng Ma (Specter)",
        hint_en: "Dendrobium · Specters",
        hint_ja: "血斛 · フライム",
        hint_ru: "Кровоцвет · Призраки",
        name_zh: "千织",
        hint_zh: "血斛 · 飘浮灵",
    },
    CharacterMatEntry {
        display_name: "Kirara",
        aliases: &["kirara", "きらら", "绮良良", "кирара"],
        material_terms: &["amakumo fruit", "天云草实", "specter", "飘浮灵"],
        hint_vi: "Quả Amakumo · Bóng Ma (Specter)",
        hint_en: "Amakumo Fruit · Specters",
        hint_ja: "天雲草の実 · フライム",
        hint_ru: "Плод облачной травы · Призраки",
        name_zh: "绮良良",
        hint_zh: "天云草实 · 飘浮灵",
    },
    CharacterMatEntry {
        display_name: "Mizuki",
        aliases: &["mizuki", "yumemizuki", "みずき", "梦见月瑞希", "мидзуки"],
        material_terms: &["sea ganoderma", "海灵芝", "nobushi", "野伏众"],
        hint_vi: "Hải Linh Chi · Nobushi (Tsuba)",
        hint_en: "Sea Ganoderma · Handguard (Nobushi)",
        hint_ja: "ウミレイシ · 野伏衆 (鍔)",
        hint_ru: "Морской гриб · Нобуси (гарды)",
        name_zh: "梦见月瑞希",
        hint_zh: "海灵芝 · 野伏众",
    },
    // --- Liyue ---
    CharacterMatEntry {
        display_name: "Zhongli",
        aliases: &["zhongli", "morax", "nham than", "しょうり", "鍾離", "钟离", "чжун ли"],
        material_terms: &["cor lapis", "石珀", "slime", "史莱姆"],
        hint_vi: "Thạch Phách · Slime",
        hint_en: "Cor Lapis · Slimes",
        hint_ja: "石珀 · スライム",
        hint_ru: "Кор ляпис · Слаймы",
        name_zh: "钟离",
        hint_zh: "石珀 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Hu Tao",
        aliases: &["hu tao", "hutao", "ふーたお", "胡桃", "ху тао"],
        material_terms: &["silk flower", "霓裳花", "whopperflower", "骗骗花"],
        hint_vi: "Hoa Nghê Thường · Hoa Lừa Dối",
        hint_en: "Silk Flower · Whopperflower",
        hint_ja: "霓裳花 · トリックフラワー",
        hint_ru: "Шелковица · Попрыгунья",
        name_zh: "胡桃",
        hint_zh: "霓裳花 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Yelan",
        aliases: &["yelan", "いえらん", "夜兰", "е лань", "елань"],
        material_terms: &["starconch", "星螺", "fatui", "愚人众"],
        hint_vi: "Ốc Sao · Fatui",
        hint_en: "Starconch · Fatui Insignia",
        hint_ja: "星螺 · ファデュイ",
        hint_ru: "Звёздная ракушка · Фатуи",
        name_zh: "夜兰",
        hint_zh: "星螺 · 愚人众",
    },
    CharacterMatEntry {
        display_name: "Xiao",
        aliases: &["xiao", "しょう", "魈", "сяо"],
        material_terms: &["qingxin", "清心", "slime", "史莱姆"],
        hint_vi: "Thanh Tâm · Slime",
        hint_en: "Qingxin · Slimes",
        hint_ja: "清心 · スライム",
        hint_ru: "Цинсинь · Слаймы",
        name_zh: "魈",
        hint_zh: "清心 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Ganyu",
        aliases: &["ganyu", "かんう", "甘雨", "гань юй"],
        material_terms: &["qingxin", "清心", "whopperflower", "骗骗花"],
        hint_vi: "Thanh Tâm · Hoa Lừa Dối",
        hint_en: "Qingxin · Whopperflower",
        hint_ja: "清心 · トリックフラワー",
        hint_ru: "Цинсинь · Попрыгунья",
        name_zh: "甘雨",
        hint_zh: "清心 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Shenhe",
        aliases: &["shenhe", "しんかく", "申鹤", "шэнь хэ"],
        material_terms: &["qingxin", "清心", "whopperflower", "骗骗花"],
        hint_vi: "Thanh Tâm · Hoa Lừa Dối",
        hint_en: "Qingxin · Whopperflower",
        hint_ja: "清心 · トリックフラワー",
        hint_ru: "Цинсинь · Попрыгунья",
        name_zh: "申鹤",
        hint_zh: "清心 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Xianyun",
        aliases: &["xianyun", "cloud retainer", "かんうん", "闲云", "сянь юнь"],
        material_terms: &["clearwater jade", "清水玉", "samachurl", "丘丘萨满"],
        hint_vi: "Ngọc Thanh Thủy · Pháp Sư Hilichurl",
        hint_en: "Clearwater Jade · Samachurl Scrolls",
        hint_ja: "清水玉 · ヒルチャールシャーマン",
        hint_ru: "Нефрит чистой воды · Шамачурлы",
        name_zh: "闲云",
        hint_zh: "清水玉 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Baizhu",
        aliases: &["baizhu", "びゃくじゅつ", "白术", "бай чжу"],
        material_terms: &["violetgrass", "琉璃袋", "fungi", "蕈兽"],
        hint_vi: "Túi Lưu Ly · Nấm Quỷ",
        hint_en: "Violetgrass · Fungi",
        hint_ja: "琉璃袋 · キノコン",
        hint_ru: "Стеклянный колокольчик · Плесенники",
        name_zh: "白术",
        hint_zh: "琉璃袋 · 蕈兽",
    },
    CharacterMatEntry {
        display_name: "Gaming",
        aliases: &["gaming", "がみん", "嘉明", "га мин"],
        material_terms: &["starconch", "星螺", "slime", "史莱姆"],
        hint_vi: "Ốc Sao · Slime",
        hint_en: "Starconch · Slimes",
        hint_ja: "星螺 · スライム",
        hint_ru: "Звёздная ракушка · Слаймы",
        name_zh: "嘉明",
        hint_zh: "星螺 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Lan Yan",
        aliases: &["lan yan", "lanyan", "らんやん", "蓝砚", "лань янь"],
        material_terms: &["clearwater jade", "清水玉", "whopperflower", "骗骗花"],
        hint_vi: "Ngọc Thanh Thủy · Hoa Lừa Dối",
        hint_en: "Clearwater Jade · Whopperflower",
        hint_ja: "清水玉 · トリックフラワー",
        hint_ru: "Нефрит чистой воды · Попрыгунья",
        name_zh: "蓝砚",
        hint_zh: "清水玉 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Xingqiu",
        aliases: &["xingqiu", "xq", "ゆくあき", "行秋", "син цю"],
        material_terms: &["silk flower", "霓裳花", "hilichurl", "丘丘人"],
        hint_vi: "Hoa Nghê Thường · Mặt Nạ Hilichurl",
        hint_en: "Silk Flower · Hilichurl Masks",
        hint_ja: "霓裳花 · ヒルチャール",
        hint_ru: "Шелковица · Маски хиличурлов",
        name_zh: "行秋",
        hint_zh: "霓裳花 · 丘丘人",
    },
    CharacterMatEntry {
        display_name: "Xiangling",
        aliases: &["xiangling", "xl", "しゃんりん", "香菱", "сян лин"],
        material_terms: &["jueyun chili", "绝云椒椒", "slime", "史莱姆"],
        hint_vi: "Ớt Tuyệt Vân · Slime",
        hint_en: "Jueyun Chili · Slimes",
        hint_ja: "絶雲の唐辛子 · スライム",
        hint_ru: "Заоблачный перчик · Слаймы",
        name_zh: "香菱",
        hint_zh: "绝云椒椒 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Yaoyao",
        aliases: &["yaoyao", "ようよう", "瑶瑶", "яо яо"],
        material_terms: &["jueyun chili", "绝云椒椒", "slime", "史莱姆"],
        hint_vi: "Ớt Tuyệt Vân · Slime",
        hint_en: "Jueyun Chili · Slimes",
        hint_ja: "絶雲の唐辛子 · スライム",
        hint_ru: "Заоблачный перчик · Слаймы",
        name_zh: "瑶瑶",
        hint_zh: "绝云椒椒 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Tartaglia",
        aliases: &["tartaglia", "childe", "たるたりや", "达达利亚", "公子", "тарталья", "чайльд"],
        material_terms: &["starconch", "星螺", "fatui", "愚人众"],
        hint_vi: "Ốc Sao · Fatui",
        hint_en: "Starconch · Fatui Insignia",
        hint_ja: "星螺 · ファデュイ",
        hint_ru: "Звёздная ракушка · Фатуи",
        name_zh: "达达利亚",
        hint_zh: "星螺 · 愚人众",
    },
    // --- Mondstadt ---
    CharacterMatEntry {
        display_name: "Venti",
        aliases: &["venti", "phong than", "うぇんてぃ", "温迪", "венти"],
        material_terms: &["cecilia", "塞西莉亚花", "slime", "史莱姆"],
        hint_vi: "Hoa Cecilia · Slime",
        hint_en: "Cecilia · Slimes",
        hint_ja: "セシリアの花 · スライム",
        hint_ru: "Сесилия · Слаймы",
        name_zh: "温迪",
        hint_zh: "塞西莉亚花 · 史莱姆",
    },
    CharacterMatEntry {
        display_name: "Bennett",
        aliases: &["bennett", "benny", "べねっと", "班尼特", "беннет"],
        material_terms: &["windwheel aster", "风车菊", "treasure hoarder", "盗宝团"],
        hint_vi: "Cúc Cánh Quạt · Đạo Bảo Đoàn",
        hint_en: "Windwheel Aster · Treasure Hoarders",
        hint_ja: "風車アスター · 宝盗団",
        hint_ru: "Ветряная астра · Похитители сокровищ",
        name_zh: "班尼特",
        hint_zh: "风车菊 · 盗宝团",
    },
    CharacterMatEntry {
        display_name: "Eula",
        aliases: &["eula", "えうるあ", "优菈", "эола"],
        material_terms: &["dandelion seed", "蒲公英籽", "hilichurl", "丘丘人"],
        hint_vi: "Hạt Bồ Công Anh · Mặt Nạ Hilichurl",
        hint_en: "Dandelion Seed · Hilichurl Masks",
        hint_ja: "蒲公英の種 · ヒルチャール",
        hint_ru: "Семена одуванчика · Хиличурлы",
        name_zh: "优菈",
        hint_zh: "蒲公英籽 · 丘丘人",
    },
    CharacterMatEntry {
        display_name: "Jean",
        aliases: &["jean", "じん", "琴", "джинн"],
        material_terms: &["dandelion seed", "蒲公英籽", "hilichurl", "丘丘人"],
        hint_vi: "Hạt Bồ Công Anh · Mặt Nạ Hilichurl",
        hint_en: "Dandelion Seed · Hilichurl Masks",
        hint_ja: "蒲公英の種 · ヒルチャール",
        hint_ru: "Семена одуванчика · Хиличурлы",
        name_zh: "琴",
        hint_zh: "蒲公英籽 · 丘丘人",
    },
    CharacterMatEntry {
        display_name: "Klee",
        aliases: &["klee", "くれー", "可莉", "кли"],
        material_terms: &["philanemo mushroom", "慕风蘑菇", "samachurl", "丘丘萨满"],
        hint_vi: "Nấm Rơm Gió · Pháp Sư Hilichurl",
        hint_en: "Philanemo Mushroom · Samachurl Scrolls",
        hint_ja: "慕風のマッシュルーム · ヒルチャールシャーマン",
        hint_ru: "Гриб филанемо · Шамачурлы",
        name_zh: "可莉",
        hint_zh: "慕风蘑菇 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Mona",
        aliases: &["mona", "もな", "莫娜", "мона"],
        material_terms: &["philanemo mushroom", "慕风蘑菇", "whopperflower", "骗骗花"],
        hint_vi: "Nấm Rơm Gió · Hoa Lừa Dối",
        hint_en: "Philanemo Mushroom · Whopperflower",
        hint_ja: "慕風のマッシュルーム · トリックフラワー",
        hint_ru: "Гриб филанемо · Попрыгунья",
        name_zh: "莫娜",
        hint_zh: "慕风蘑菇 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Diluc",
        aliases: &["diluc", "でぃるっく", "迪卢克", "дилюк"],
        material_terms: &["small lamp grass", "小灯草", "fatui", "愚人众"],
        hint_vi: "Tiểu Đăng Thảo · Fatui",
        hint_en: "Small Lamp Grass · Fatui Insignia",
        hint_ja: "イグサ · ファデュイ",
        hint_ru: "Ламповая трава · Фатуи",
        name_zh: "迪卢克",
        hint_zh: "小灯草 · 愚人众",
    },
    CharacterMatEntry {
        display_name: "Albedo",
        aliases: &["albedo", "あるべど", "阿贝多", "альбедо"],
        material_terms: &["cecilia", "塞西莉亚花", "samachurl", "丘丘萨满"],
        hint_vi: "Hoa Cecilia · Pháp Sư Hilichurl",
        hint_en: "Cecilia · Samachurl Scrolls",
        hint_ja: "セシリアの花 · ヒルチャールシャーマン",
        hint_ru: "Сесилия · Шамачурлы",
        name_zh: "阿贝多",
        hint_zh: "塞西莉亚花 · 丘丘萨满",
    },
    CharacterMatEntry {
        display_name: "Fischl",
        aliases: &["fischl", "ふぃっしゅる", "菲谢尔", "фишль"],
        material_terms: &["small lamp grass", "小灯草", "hilichurl shooter", "丘丘人射手"],
        hint_vi: "Tiểu Đăng Thảo · Xạ Thủ Hilichurl",
        hint_en: "Small Lamp Grass · Hilichurl Arrowheads",
        hint_ja: "イグサ · ヒルチャール・射手",
        hint_ru: "Ламповая трава · Хиличурлы-стрелки",
        name_zh: "菲谢尔",
        hint_zh: "小灯草 · 丘丘人射手",
    },
    CharacterMatEntry {
        display_name: "Sucrose",
        aliases: &["sucrose", "すくろーす", "砂糖", "сахароза"],
        material_terms: &["windwheel aster", "风车菊", "whopperflower", "骗骗花"],
        hint_vi: "Cúc Cánh Quạt · Hoa Lừa Dối",
        hint_en: "Windwheel Aster · Whopperflower",
        hint_ja: "風車アスター · トリックフラワー",
        hint_ru: "Ветряная астра · Попрыгунья",
        name_zh: "砂糖",
        hint_zh: "风车菊 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Noelle",
        aliases: &["noelle", "のえる", "诺艾尔", "ноэлль"],
        material_terms: &["valberry", "落落莓", "hilichurl", "丘丘人"],
        hint_vi: "Quả Dâu Đỏ · Mặt Nạ Hilichurl",
        hint_en: "Valberry · Hilichurl Masks",
        hint_ja: "ヴァルベリー · ヒルチャール",
        hint_ru: "Валяшка · Хиличурлы",
        name_zh: "诺艾尔",
        hint_zh: "落落莓 · 丘丘人",
    },
    CharacterMatEntry {
        display_name: "Rosaria",
        aliases: &["rosaria", "ろさりあ", "罗莎莉亚", "розария"],
        material_terms: &["valberry", "落落莓", "fatui", "愚人众"],
        hint_vi: "Quả Dâu Đỏ · Fatui",
        hint_en: "Valberry · Fatui Insignia",
        hint_ja: "ヴァルベリー · ファデュイ",
        hint_ru: "Валяшка · Фатуи",
        name_zh: "罗莎莉亚",
        hint_zh: "落落莓 · 愚人众",
    },
    CharacterMatEntry {
        display_name: "Diona",
        aliases: &["diona", "でぃおな", "迪奥娜", "диона"],
        material_terms: &["calla lily", "嘟嘟莲", "hilichurl shooter", "丘丘人射手"],
        hint_vi: "Hoa Calla Lily · Xạ Thủ Hilichurl",
        hint_en: "Calla Lily · Hilichurl Arrowheads",
        hint_ja: "ドドリアン · ヒルチャール・射手",
        hint_ru: "Лилия калла · Хиличурлы-стрелки",
        name_zh: "迪奥娜",
        hint_zh: "嘟嘟莲 · 丘丘人射手",
    },
    CharacterMatEntry {
        display_name: "Keqing",
        aliases: &["keqing", "こくせい", "刻晴", "кэ цин"],
        material_terms: &["cor lapis", "石珀", "whopperflower", "骗骗花"],
        hint_vi: "Thạch Phách · Hoa Lừa Dối",
        hint_en: "Cor Lapis · Whopperflower",
        hint_ja: "石珀 · トリックフラワー",
        hint_ru: "Кор ляпис · Попрыгунья",
        name_zh: "刻晴",
        hint_zh: "石珀 · 骗骗花",
    },
    CharacterMatEntry {
        display_name: "Qiqi",
        aliases: &["qiqi", "なな", "七七", "ци ци"],
        material_terms: &["violetgrass", "琉璃袋", "samachurl", "丘丘萨满"],
        hint_vi: "Túi Lưu Ly · Pháp Sư Hilichurl",
        hint_en: "Violetgrass · Samachurl Scrolls",
        hint_ja: "琉璃袋 · ヒルチャールシャーマン",
        hint_ru: "Стеклянный колокольчик · Шамачурлы",
        name_zh: "七七",
        hint_zh: "琉璃袋 · 丘丘萨满",
    },
    // --- Nod-Krai / Snezhnaya ---
    CharacterMatEntry {
        display_name: "Lauma",
        aliases: &["lauma", "らうま", "菈乌玛", "лаума"],
        material_terms: &["moonfall silver", "月落银", "frostlamp", "霜盏花"],
        hint_vi: "Moonfall Silver · Hoa Frostlamp",
        hint_en: "Moonfall Silver · Frostlamp Flower",
        hint_ja: "月落銀 · 霜灯花",
        hint_ru: "Лунное серебро · Морозный фонарь",
        name_zh: "菈乌玛",
        hint_zh: "月落银 · 霜盏花",
    },
    CharacterMatEntry {
        display_name: "Flins",
        aliases: &["flins", "ふりんず", "菲林斯", "флинс"],
        material_terms: &["frostlamp flower", "霜盏花", "wild hunt", "荒野狂猎"],
        hint_vi: "Hoa Frostlamp · Hoang Dã Cuồng Liệp",
        hint_en: "Frostlamp Flower · Wild Hunt",
        hint_ja: "霜灯花 · 荒野の狂猟",
        hint_ru: "Морозный фонарь · Дикая Охота",
        name_zh: "菲林斯",
        hint_zh: "霜盏花 · 荒野狂猎",
    },
    CharacterMatEntry {
        display_name: "Ineffa",
        aliases: &["ineffa", "いねっふぁ", "伊涅芙", "инеффа"],
        material_terms: &["portable bearing", "便携轴承", "landcruiser", "巡陆艇"],
        hint_vi: "Vòng Bi Di Động · Tuần Lục Đĩnh",
        hint_en: "Portable Bearing · Landcruiser",
        hint_ja: "携帯ベアリング · 巡陸艇",
        hint_ru: "Портативный подшипник · Сухопутный крейсер",
        name_zh: "伊涅芙",
        hint_zh: "便携轴承 · 巡陆艇",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_characters_across_four_languages() {
        let m_furina = match_character_query("furina", "vi").expect("furina vi");
        assert_eq!(m_furina.display_name, "Furina");
        assert!(m_furina.material_terms.contains(&"lakelight lily"));
        assert!(m_furina.hint_label.contains("Furina"));

        let m_mavuika = match_character_query("mavuika", "en").expect("mavuika en");
        assert_eq!(m_mavuika.display_name, "Mavuika");
        assert!(m_mavuika.material_terms.contains(&"withering purpurbloom"));

        let m_raiden_ja = match_character_query("雷電", "ja").expect("raiden ja");
        assert_eq!(m_raiden_ja.display_name, "Raiden Shogun");
        assert!(m_raiden_ja.material_terms.contains(&"amakumo fruit"));

        let m_neuvi_ru = match_character_query("невиллет", "ru").expect("neuvillette ru");
        assert_eq!(m_neuvi_ru.display_name, "Neuvillette");
        assert!(m_neuvi_ru.material_terms.contains(&"lumitoile"));

        let m_raiden_vi = match_character_query("loi than", "vi").expect("raiden vi");
        assert_eq!(m_raiden_vi.display_name, "Raiden Shogun");

        assert_eq!(match_character_query("сегун", "ru").expect("shogun ru").display_name, "Raiden Shogun");
        assert_eq!(match_character_query("еимия", "ru").expect("yoimiya ru").display_name, "Yoimiya");
        assert_eq!(match_character_query("雷电", "en").expect("raiden zh-cn").display_name, "Raiden Shogun");
        assert_eq!(match_character_query("鍾離", "ja").expect("zhongli ja").display_name, "Zhongli");
    }

    #[test]
    fn rejects_short_substring_false_positives() {
        for q in ["before", "heart", "craft", "море", "ore", "seibutsu", "their", "artifact", "either"] {
            assert!(
                match_character_query(q, "en").is_none(),
                "normal word {q:?} must not false-match a character alias"
            );
        }
    }

    #[test]
    fn specialty_scores_higher_than_enemy_drop() {
        let m = match_character_query("furina", "en").unwrap();
        assert_eq!(
            score_character_material_match("lakelight lily harvest", m.material_terms),
            60
        );
        assert_eq!(
            score_character_material_match("whopperflower farming", m.material_terms),
            45
        );
        assert_eq!(
            score_character_material_match("iron chunk ore", m.material_terms),
            0
        );
    }
}
