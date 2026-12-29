//! Hotkey conflict analyzer, `RegisterHotKey` probe, and `NvidiaOverlayAdapter`
//! implementing `gh_core::traits::ConflictAdvisor` (`src/hotkey_conflicts.py`).

use gh_core::atomic_io::{
    create_dir_all_no_reparse, read_to_string_no_follow_bounded, write_json_atomic,
};
use gh_core::paths::AppPaths;
use gh_core::traits::ConflictAdvisor;
use gh_core::{CoreError, CoreResult};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, INVALID_HANDLE_VALUE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY, REG_VALUE_TYPE, RegCloseKey,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HOT_KEY_MODIFIERS, MOD_ALT as WIN_MOD_ALT, MOD_CONTROL as WIN_MOD_CONTROL,
    MOD_NOREPEAT as WIN_MOD_NOREPEAT, MOD_SHIFT as WIN_MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows::core::{HRESULT, PCWSTR};

pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_NOREPEAT: u32 = 0x4000;

const MAX_SHARE_OR_BACKUP_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_NVSPCAPS_REG_BINARY_BYTES: u32 = 64;

pub const ERROR_HOTKEY_ALREADY_REGISTERED_CODE: u32 = 1409;
const PROBE_HOTKEY_ID: i32 = 0x7A4F;

/// Verbatim 11 modifier VKs (`src/hotkey_conflicts.py:33-37`).
pub const MODIFIER_VKS: [u32; 11] = [
    0x10, 0x11, 0x12, // VK_SHIFT, VK_CONTROL, VK_MENU
    0xA0, 0xA1, // VK_LSHIFT, VK_RSHIFT
    0xA2, 0xA3, // VK_LCONTROL, VK_RCONTROL
    0xA4, 0xA5, // VK_LMENU, VK_RMENU
    0x5B, 0x5C, // VK_LWIN, VK_RWIN
];

/// Verbatim 21 mouse button aliases (`src/hotkey_conflicts.py:39-61`).
pub const MOUSE_BUTTON_MAP: [(&str, &str); 21] = [
    ("mouse4", "mouse4"),
    ("mouse_4", "mouse4"),
    ("xbutton1", "mouse4"),
    ("xbtn1", "mouse4"),
    ("mouse_back", "mouse4"),
    ("btn4", "mouse4"),
    ("mouse5", "mouse5"),
    ("mouse_5", "mouse5"),
    ("xbutton2", "mouse5"),
    ("xbtn2", "mouse5"),
    ("mouse_forward", "mouse5"),
    ("btn5", "mouse5"),
    ("middle", "middle"),
    ("mouse_middle", "middle"),
    ("mbutton", "middle"),
    ("wheel", "middle"),
    ("wheel_click", "middle"),
    ("btn3", "middle"),
    ("right", "right"),
    ("mouse_right", "right"),
    ("rbutton", "right"),
];

pub fn lookup_mouse_alias(token: &str) -> Option<&'static str> {
    MOUSE_BUTTON_MAP
        .iter()
        .find(|&&(alias, _)| alias == token)
        .map(|&(_, canonical)| canonical)
}

/// Verbatim `KEY_TO_VK` mapping (`src/hotkey_conflicts.py:63-130`).
/// Note: `"right"` is intentionally absent (mapped as mouse right-click); use `"arrowright"` -> `0x27`.
pub fn key_to_vk(key: &str) -> Option<u32> {
    let vk = match key {
        "space" => 0x20,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "backspace" => 0x08,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" | "arrowup" => 0x26,
        "down" | "arrowdown" => 0x28,
        "left" | "arrowleft" => 0x25,
        "arrowright" => 0x27,
        "capslock" => 0x14,
        "pause" => 0x13,
        "printscreen" | "prtsc" => 0x2C,
        "`" | "grave" | "tilde" | "backquote" => 0xC0,
        "-" | "minus" => 0xBD,
        "=" | "equal" | "plus" => 0xBB,
        "[" | "bracketleft" => 0xDB,
        "]" | "bracketright" => 0xDD,
        "\\" | "backslash" => 0xDC,
        ";" | "semicolon" => 0xBA,
        "'" | "quote" => 0xDE,
        "," | "comma" => 0xBC,
        "." | "period" => 0xBE,
        "/" | "slash" => 0xBF,
        "numpadmultiply" => 0x6A,
        "numpadadd" => 0x6B,
        "numpadsubtract" => 0x6D,
        "numpaddecimal" => 0x6E,
        "numpaddivide" => 0x6F,
        _ => {
            if key.len() == 1 {
                let b = key.as_bytes()[0];
                if b.is_ascii_lowercase() {
                    return Some((b - b'a' + 0x41) as u32);
                }
                if b.is_ascii_digit() {
                    return Some((b - b'0' + 0x30) as u32);
                }
            }
            if let Some(rest) = key.strip_prefix("numpad")
                && rest.len() == 1
            {
                let b = rest.as_bytes()[0];
                if b.is_ascii_digit() {
                    return Some((b - b'0' + 0x60) as u32);
                }
            }
            if let Some(rest) = key.strip_prefix('f')
                && !rest.is_empty()
                && !rest.starts_with('0')
                && rest.bytes().all(|b| b.is_ascii_digit())
                && let Ok(n) = rest.parse::<u32>()
                && (1..=24).contains(&n)
            {
                return Some(0x70 + (n - 1));
            }
            return None;
        }
    };
    Some(vk)
}

/// Verbatim `VK_TO_KEY` inverse mapping (`src/hotkey_conflicts.py:131-173`).
pub fn vk_to_key(vk: u32) -> Option<&'static str> {
    match vk {
        0x20 => Some("space"),
        0x09 => Some("tab"),
        0x0D => Some("enter"),
        0x1B => Some("esc"),
        0x08 => Some("backspace"),
        0x2D => Some("insert"),
        0x2E => Some("delete"),
        0x24 => Some("home"),
        0x23 => Some("end"),
        0x21 => Some("pageup"),
        0x22 => Some("pagedown"),
        0x26 => Some("up"),
        0x28 => Some("down"),
        0x25 => Some("left"),
        0x27 => Some("arrowright"),
        0x14 => Some("capslock"),
        0x13 => Some("pause"),
        0x2C => Some("printscreen"),
        0xC0 => Some("`"),
        0xBD => Some("-"),
        0xBB => Some("="),
        0xDB => Some("["),
        0xDD => Some("]"),
        0xDC => Some("\\"),
        0xBA => Some(";"),
        0xDE => Some("'"),
        0xBC => Some(","),
        0xBE => Some("."),
        0xBF => Some("/"),
        0x6A => Some("numpadmultiply"),
        0x6B => Some("numpadadd"),
        0x6D => Some("numpadsubtract"),
        0x6E => Some("numpaddecimal"),
        0x6F => Some("numpaddivide"),
        0x41..=0x5A => {
            const LETTERS: [&str; 26] = [
                "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
                "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
            ];
            Some(LETTERS[(vk - 0x41) as usize])
        }
        0x30..=0x39 => {
            const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
            Some(DIGITS[(vk - 0x30) as usize])
        }
        0x60..=0x69 => {
            const NUMPADS: [&str; 10] = [
                "numpad0", "numpad1", "numpad2", "numpad3", "numpad4", "numpad5", "numpad6",
                "numpad7", "numpad8", "numpad9",
            ];
            Some(NUMPADS[(vk - 0x60) as usize])
        }
        0x70..=0x87 => {
            const FKEYS: [&str; 24] = [
                "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13",
                "f14", "f15", "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23", "f24",
            ];
            Some(FKEYS[(vk - 0x70) as usize])
        }
        _ => None,
    }
}

/// Returns `true` when the calling thread's active Windows keyboard layout has primary
/// language ID `0x11` (Japanese JIS 106/109).
pub fn is_japanese_keyboard_layout_active() -> bool {
    // SAFETY: `GetKeyboardLayout(0)` queries the current thread's active `HKL`.
    let hkl = unsafe { GetKeyboardLayout(0) };
    ((hkl.0 as usize) & 0x03FF) == 0x11
}

/// 23 Genshin Impact keys triggered even with Alt/Ctrl/Shift held (`src/hotkey_conflicts.py:335-358`,
/// plus F6 for Miliastra Wonderland). Default hotkeys may use them: trigger-key suppression keeps
/// the game from seeing the key while it is in front.
pub const GENSHIN_ALWAYS_TRIGGERED_KEYS: [(&str, &str, &str, &str, &str, &str); 23] = [
    ("g", "Giáo trình / Hướng dẫn", "Tutorials / Archive", "チュートリアル / 図鑑", "Обучение / Архив", "教程/图鉴"),
    ("m", "Bản đồ (Map)", "World Map", "マップ", "Карта мира", "地图"),
    ("j", "Nhật ký Nhiệm vụ", "Quest Menu", "任務", "Меню заданий", "任务"),
    ("b", "Túi đồ", "Inventory", "バッグ", "Инвентарь", "背包"),
    ("c", "Nhân vật", "Character Menu", "キャラクター", "Персонажи", "角色"),
    ("l", "Thiết lập Đội hình", "Party Setup", "チーム編成", "Настройка отряда", "队伍配置"),
    ("o", "Bạn bè / Co-op", "Friends / Co-op", "フレンド / マルチプレイ", "Друзья / Кооп", "好友/多人游戏"),
    ("p", "Thoát Khiêu chiến / Bí cảnh", "Leave Challenge / Domain", "挑戦・秘境から退出", "Выйти из испытания / подземелья", "退出挑战/秘境"),
    ("u", "Sổ Thám Hiểm / Bí Cảnh", "Adventurer Handbook / Domain", "冒険の証 / 秘境", "Лицензия искателя / Подземелье", "冒险之证/秘境"),
    ("y", "Thông báo / Thư", "Notices / Mail", "お知らせ / メール", "Уведомления / Почта", "通知/邮件"),
    ("v", "Điều hướng Nhiệm vụ", "Navigate Objective", "目標追跡", "Навигация к цели", "任务追踪"),
    ("z", "Đạo cụ nhỏ (Gadget)", "Quick Gadget", "便利アイテム", "Быстрый инструмент", "小道具"),
    ("f1", "Bằng Chứng Mạo Hiểm", "Adventurer Handbook", "冒険の証", "Справочник искателя приключений", "冒险之证"),
    ("f2", "Chế độ Nhiều Người Chơi", "Co-Op Mode", "マルチプレイ", "Совместный режим", "多人游戏"),
    ("f3", "Cầu Nguyện (Wish)", "Wish Menu", "祈願", "Молитвы", "祈愿"),
    ("f4", "Nhật Ký Hành Trình", "Battle Pass", "紀行", "Боевой пропуск", "纪行"),
    ("f5", "Sự Kiện", "Events Overview", "イベント", "События", "活动"),
    ("f6", "Thiên Tinh Kỳ Vực", "Miliastra Wonderland", "幻境 (Miliastra Wonderland)", "Астральный предел (Miliastra Wonderland)", "千星奇域"),
    ("1", "Đổi nhân vật #1 (Alt+1 = Kỹ năng Nộ)", "Party Slot 1 (Alt+1 = Burst)", "キャラ切替 #1 (Alt+1 = 元素爆発)", "Персонаж 1 (Alt+1 = Взрыв стихии)", "切换角色 1（Alt+1 = 元素爆发）"),
    ("2", "Đổi nhân vật #2 (Alt+2 = Kỹ năng Nộ)", "Party Slot 2 (Alt+2 = Burst)", "キャラ切替 #2 (Alt+2 = 元素爆発)", "Персонаж 2 (Alt+2 = Взрыв стихии)", "切换角色 2（Alt+2 = 元素爆发）"),
    ("3", "Đổi nhân vật #3 (Alt+3 = Kỹ năng Nộ)", "Party Slot 3 (Alt+3 = Burst)", "キャラ切替 #3 (Alt+3 = 元素爆発)", "Персонаж 3 (Alt+3 = Взрыв стихии)", "切换角色 3（Alt+3 = 元素爆发）"),
    ("4", "Đổi nhân vật #4 (Alt+4 = Kỹ năng Nộ)", "Party Slot 4 (Alt+4 = Burst)", "キャラ切替 #4 (Alt+4 = 元素爆発)", "Персонаж 4 (Alt+4 = Взрыв стихии)", "切换角色 4（Alt+4 = 元素爆发）"),
    ("5", "Đổi nhân vật #5 (Alt+5 = Kỹ năng Nộ)", "Party Slot 5 (Alt+5 = Burst)", "キャラ切替 #5 (Alt+5 = 元素爆発)", "Персонаж 5 (Alt+5 = Взрыв стихии)", "切换角色 5（Alt+5 = 元素爆发）"),
];

/// Verbatim 13 Genshin Impact combat/movement keys (`src/hotkey_conflicts.py:361-375`).
pub const GENSHIN_COMBAT_KEYS: [(&str, &str, &str, &str, &str, &str); 13] = [
    ("w", "Di chuyển Tiến", "Move Forward", "前進", "Движение вперёд", "向前移动"),
    ("a", "Di chuyển Trái", "Move Left", "左移動", "Движение влево", "向左移动"),
    ("s", "Di chuyển Lùi", "Move Backward", "後退", "Движение назад", "向后移动"),
    ("d", "Di chuyển Phải", "Move Right", "右移動", "Движение вправо", "向右移动"),
    ("e", "Kỹ năng Nguyên Tố", "Elemental Skill", "元素スキル", "Элементальный навык", "元素战技"),
    ("q", "Kỹ năng Nộ", "Elemental Burst", "元素爆発", "Взрыв стихии", "元素爆发"),
    ("r", "Ngắm bắn", "Aim Mode", "照準モード", "Прицеливание", "瞄准模式"),
    ("f", "Tương tác / Nhặt đồ", "Interact / Pick Up", "会話 / 拾う", "Взаимодействие / Подбор", "交互/拾取"),
    ("t", "Tương tác Đặc biệt", "Special Interaction", "特殊インタラクト", "Особое взаимодействие", "特殊交互"),
    ("x", "Thả cánh bay", "Drop / Cancel Glide", "滑翔解除", "Отмена полёта", "取消滑翔"),
    ("space", "Nhảy / Bung cánh", "Jump / Glide", "ジャンプ / 滑翔", "Прыжок / Планёр", "跳跃/滑翔"),
    ("tab", "Bánh xe Phím tắt", "Shortcut Wheel", "ショートカットホイール", "Колесо быстрого доступа", "快捷轮盘"),
    ("esc", "Menu Paimon", "Paimon Menu", "パイモンメニュー", "Меню Паймон", "派蒙菜单"),
];

/// Safe suggestion candidates prioritized for left-hand `Alt`-only ergonomics (zero `Shift` Sprint / `Ctrl` Walk).
pub const SAFE_SUGGESTION_POOL: [&str; 22] = [
    "alt+f",
    "alt+t",
    "alt+e",
    "alt+h",
    "alt+x",
    "alt+`",
    "alt+f7",
    "alt+f8",
    "alt+k",
    "alt+n",
    "alt+i",
    "alt+backspace",
    "alt+[",
    "alt+]",
    "f7",
    "f8",
    "f9",
    "f10",
    "alt+f11",
    "alt+f12",
    "mouse4",
    "mouse5",
];

/// Verbatim 13 NVIDIA Overlay shortcut metadata rows (`src/hotkey_conflicts.py:459-473`).
pub const NVIDIA_SHORTCUT_META: [(&str, &str, &str, &str, &str, &str, &str); 13] = [
    ("OpenIGO", "GFEOverlayHKeyV2", "Mở NVIDIA Overlay", "Open NVIDIA Overlay", "NVIDIA オーバーレイを開く", "Открыть оверлей NVIDIA", "打开 NVIDIA 浮窗"),
    ("Screenshot", "ScreenshotHKey", "Chụp ảnh (NVIDIA)", "NVIDIA Screenshot", "スクリーンショット (NVIDIA)", "Снимок экрана (NVIDIA)", "截图 (NVIDIA)"),
    ("PMOCOverlay", "PMOCOverlayHKey", "Bảng thông số FPS (NVIDIA)", "NVIDIA Statistics Overlay", "FPS統計オーバーレイ (NVIDIA)", "Статистика FPS (NVIDIA)", "性能统计浮窗 (NVIDIA)"),
    ("OpenFreestyle", "FSUIHKeyV1", "Bộ lọc game Freestyle", "NVIDIA Game Filter", "ゲームフィルター (Freestyle)", "Игровой фильтр Freestyle", "游戏滤镜 (Freestyle)"),
    ("RecordToggle", "ManualHKey", "Bật/Tắt quay màn hình (NVIDIA)", "Toggle Video Recording", "録画の開始/停止 (NVIDIA)", "Запись видео (NVIDIA)", "开始/停止录像 (NVIDIA)"),
    ("OpenAnsel", "AnselUIHKey", "Chế độ ảnh Ansel", "NVIDIA Photo Mode", "フォトモード (Ansel)", "Фоторежим Ansel (NVIDIA)", "照片模式 (Ansel)"),
    ("DVRSave", "DVRHKey", "Lưu Instant Replay", "Save Instant Replay", "インスタントリプレイを保存", "Сохранить мгновенный повтор", "保存即时重放"),
    ("DVRToggle", "IRToggleHKey", "Bật/Tắt Instant Replay", "Toggle Instant Replay", "インスタントリプレイ切替", "Вкл/выкл мгновенный повтор", "开启/关闭即时重放"),
    ("MicToggle", "MicToggleHKey", "Bật/Tắt Micro (NVIDIA)", "Toggle Microphone (NVIDIA)", "マイクのオン/オフ (NVIDIA)", "Вкл/выкл микрофон (NVIDIA)", "开启/关闭麦克风 (NVIDIA)"),
    ("PMOCOverlayCycle", "PMOCOverlayCycleHKey", "Đổi chế độ thông số", "Cycle Statistics View", "統計表示切替", "Сменить режим статистики", "切换统计信息视图"),
    ("ChatUIToggle", "ChatUIToggleHKey", "Khung Chat Broadcast", "Broadcast Chat UI", "配信チャットUI切替", "Чат трансляции (NVIDIA)", "直播聊天界面 (NVIDIA)"),
    ("ChatPTT", "ChatPTTHKey", "Nhấn để nói (NVIDIA)", "Push-To-Talk (NVIDIA)", "プッシュ・トゥ・トーク (NVIDIA)", "Рация (NVIDIA)", "按键通话 (NVIDIA)"),
    ("FreestylePresentCycle", "FSPresetHKey", "Đổi Preset Freestyle", "Cycle Filter Preset", "フィルタープリセット切替", "Сменить пресет Freestyle", "切换滤镜预设"),
];

/// Known third-party overlay default shortcut entry (`src/hotkey_conflicts.py:475-481`).
#[derive(Debug, Clone, Copy)]
pub struct KnownOverlayDefault {
    pub app_id: &'static str,
    pub app_name: &'static str,
    pub default_hotkey: &'static str,
    pub processes: &'static [&'static str],
    pub desc_vi: &'static str,
    pub desc_en: &'static str,
    pub desc_ja: &'static str,
    pub desc_ru: &'static str,
    pub desc_zh: &'static str,
}

/// Verbatim 5 known overlay default hotkeys (`src/hotkey_conflicts.py:475-481`).
pub const KNOWN_OVERLAY_DEFAULTS: [KnownOverlayDefault; 5] = [
    KnownOverlayDefault {
        app_id: "amd_adrenalin",
        app_name: "AMD Software Overlay",
        default_hotkey: "alt+r",
        processes: &["amddow.exe", "radeonsoftware.exe"],
        desc_vi: "Bật/Tắt Overlay AMD",
        desc_en: "Toggle AMD Overlay",
        desc_ja: "AMD オーバーレイ切替",
        desc_ru: "Вкл/выкл оверлей AMD",
        desc_zh: "开关 AMD 浮窗",
    },
    KnownOverlayDefault {
        app_id: "amd_adrenalin",
        app_name: "AMD Sidebar Overlay",
        default_hotkey: "alt+z",
        processes: &["amddow.exe", "radeonsoftware.exe"],
        desc_vi: "Mở thanh bên AMD",
        desc_en: "Open AMD Sidebar",
        desc_ja: "AMD サイドバーを開く",
        desc_ru: "Открыть панель AMD",
        desc_zh: "打开 AMD 侧边栏",
    },
    KnownOverlayDefault {
        app_id: "amd_adrenalin",
        app_name: "AMD Performance Metrics",
        default_hotkey: "ctrl+shift+o",
        processes: &["amddow.exe", "radeonsoftware.exe"],
        desc_vi: "Bảng thông số AMD",
        desc_en: "AMD Metrics Overlay",
        desc_ja: "AMD パフォーマンス指標",
        desc_ru: "Показатели производительности AMD",
        desc_zh: "AMD 性能指标",
    },
    KnownOverlayDefault {
        app_id: "discord",
        app_name: "Discord Overlay",
        default_hotkey: "shift+`",
        processes: &["discord.exe"],
        desc_vi: "Mở Discord Game Overlay",
        desc_en: "Toggle Discord Overlay",
        desc_ja: "Discord オーバーレイ切替",
        desc_ru: "Вкл/выкл оверлей Discord",
        desc_zh: "开关 Discord 浮窗",
    },
    KnownOverlayDefault {
        app_id: "steam",
        app_name: "Steam Overlay",
        default_hotkey: "shift+tab",
        processes: &["steam.exe", "gameoverlayui.exe"],
        desc_vi: "Mở Steam Overlay",
        desc_en: "Open Steam Overlay",
        desc_ja: "Steam オーバーレイを開く",
        desc_ru: "Открыть оверлей Steam",
        desc_zh: "打开 Steam 浮窗",
    },
];

const NVSPCAPS_SUBKEY: &str = r"Software\NVIDIA Corporation\Global\ShadowPlay\NVSPCAPS";

// ---------- Pure Hotkey Parsing, Normalization & VK Conversion ----------

/// Parses a hotkey string into `(is_mouse, mouse_btn, modifiers, main_key)`.
pub fn parse_hotkey_parts(
    hotkey_str: &str,
) -> (bool, Option<&'static str>, BTreeSet<&'static str>, String) {
    let raw = hotkey_str.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return (false, None, BTreeSet::new(), String::new());
    }
    let mut modifiers = BTreeSet::new();
    let mut main_key = String::new();
    let mut is_mouse = false;
    let mut mouse_btn: Option<&'static str> = None;

    for tok in raw
        .split(['+', '-'])
        .flat_map(|p| p.split_whitespace())
        .filter(|p| !p.is_empty())
    {
        match tok {
            "ctrl" | "control" => {
                modifiers.insert("ctrl");
            }
            "alt" | "menu" => {
                modifiers.insert("alt");
            }
            "shift" => {
                modifiers.insert("shift");
            }
            other => {
                if let Some(btn) = lookup_mouse_alias(other) {
                    is_mouse = true;
                    mouse_btn = Some(btn);
                    main_key = btn.to_owned();
                } else {
                    main_key = other.to_owned();
                }
            }
        }
    }

    (is_mouse, mouse_btn, modifiers, main_key)
}

/// Returns canonical modifier order `ctrl+alt+shift+<key>`.
pub fn normalize_hotkey(hotkey_str: &str) -> String {
    let (is_mouse, mouse_btn, modifiers, main_key) = parse_hotkey_parts(hotkey_str);
    let mut parts: Vec<String> = Vec::with_capacity(4);
    for mod_name in ["ctrl", "alt", "shift"] {
        if modifiers.contains(mod_name) {
            parts.push(mod_name.to_owned());
        }
    }
    let key = match (is_mouse, mouse_btn) {
        (true, Some(btn)) => btn,
        _ => main_key.as_str(),
    };
    if !key.is_empty() {
        parts.push(key.to_owned());
    }
    parts.join("+")
}

pub fn is_mouse_hotkey(hotkey_str: &str) -> bool {
    parse_hotkey_parts(hotkey_str).0
}

fn title_case_ascii(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    out.extend(first.to_uppercase());
    for ch in chars {
        out.extend(ch.to_lowercase());
    }
    out
}

/// Formats a human-readable hotkey label matching `src/hotkey_conflicts.py:258-278`
/// (`"Mouse 4"`, `"Mouse 5"`, `"Middle"`, `"Right"`, `"Space"`).
pub fn format_display_name(hotkey_str: &str) -> String {
    let (is_mouse, mouse_btn, modifiers, main_key) = parse_hotkey_parts(hotkey_str);
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if modifiers.contains("ctrl") {
        parts.push("Ctrl".to_owned());
    }
    if modifiers.contains("alt") {
        parts.push("Alt".to_owned());
    }
    if modifiers.contains("shift") {
        parts.push("Shift".to_owned());
    }
    if is_mouse {
        let label = match mouse_btn.unwrap_or("") {
            "mouse4" => "Mouse 4".to_owned(),
            "mouse5" => "Mouse 5".to_owned(),
            "middle" => "Middle".to_owned(),
            "right" => "Right".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        parts.push(label);
    } else if !main_key.is_empty() {
        let formatted = if main_key.len() <= 4 {
            main_key.to_ascii_uppercase()
        } else {
            title_case_ascii(&main_key)
        };
        parts.push(formatted);
    }
    if parts.is_empty() {
        hotkey_str.to_ascii_uppercase()
    } else {
        parts.join(" + ")
    }
}

/// Converts a keyboard hotkey into `(vk_code, modifiers)` or `None` if mouse/unknown.
pub fn hotkey_to_vk_combo(hotkey_str: &str) -> Option<(u32, BTreeSet<&'static str>)> {
    let (is_mouse, _, modifiers, main_key) = parse_hotkey_parts(hotkey_str);
    if is_mouse || main_key.is_empty() {
        return None;
    }
    let vk = key_to_vk(&main_key).or_else(|| {
        if main_key.len() == 1 && main_key.is_ascii() {
            Some(main_key.as_bytes()[0].to_ascii_uppercase() as u32)
        } else {
            None
        }
    })?;
    if MODIFIER_VKS.contains(&vk) {
        return None;
    }
    Some((vk, modifiers))
}

/// Converts a keyboard hotkey into ordered VK list (`[17?, 18?, 16?, main_vk]`).
pub fn hotkey_to_vk_sequence(hotkey_str: &str) -> Option<Vec<u32>> {
    let (vk, mods) = hotkey_to_vk_combo(hotkey_str)?;
    let mut seq = Vec::with_capacity(4);
    if mods.contains("ctrl") {
        seq.push(VK_CONTROL);
    }
    if mods.contains("alt") {
        seq.push(VK_MENU);
    }
    if mods.contains("shift") {
        seq.push(VK_SHIFT);
    }
    seq.push(vk);
    Some(seq)
}

/// Converts a Windows VK list (e.g. `[18, 90]`) into canonical hotkey string (`"alt+z"`).
pub fn vk_sequence_to_hotkey(vks: &[u32]) -> String {
    let mut mods = BTreeSet::new();
    let mut main_key = "";
    for &vk in vks {
        match vk {
            VK_CONTROL | 0xA2 | 0xA3 => {
                mods.insert("ctrl");
            }
            VK_MENU | 0xA4 | 0xA5 => {
                mods.insert("alt");
            }
            VK_SHIFT | 0xA0 | 0xA1 => {
                mods.insert("shift");
            }
            other => {
                if let Some(k) = vk_to_key(other) {
                    main_key = k;
                }
            }
        }
    }
    let mut parts: Vec<&str> = ["ctrl", "alt", "shift"]
        .into_iter()
        .filter(|m| mods.contains(m))
        .collect();
    if !main_key.is_empty() {
        parts.push(main_key);
    }
    parts.join("+")
}

// ---------- Win32 Probes (`RegisterHotKey` + Toolhelp32) ----------

/// Probes whether `hotkey_str` is currently registered system-wide via `RegisterHotKey`.
pub fn probe_system_hotkey_registered(hotkey_str: &str) -> bool {
    let Some((vk, mods)) = hotkey_to_vk_combo(hotkey_str) else {
        return false;
    };
    let mut flags = WIN_MOD_NOREPEAT;
    if mods.contains("alt") {
        flags |= WIN_MOD_ALT;
    }
    if mods.contains("ctrl") {
        flags |= WIN_MOD_CONTROL;
    }
    if mods.contains("shift") {
        flags |= WIN_MOD_SHIFT;
    }

    // SAFETY: Probing global hotkey availability on a temporary ID and immediately unregistering.
    match unsafe { RegisterHotKey(None, PROBE_HOTKEY_ID, HOT_KEY_MODIFIERS(flags.0), vk) } {
        Ok(()) => {
            unsafe {
                let _ = UnregisterHotKey(None, PROBE_HOTKEY_ID);
            }
            false
        }
        Err(err) => {
            // SAFETY: Checking Win32 last error for `ERROR_HOTKEY_ALREADY_REGISTERED`.
            let last = unsafe { GetLastError() };
            err.code() == HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0)
                || last == ERROR_HOTKEY_ALREADY_REGISTERED
        }
    }
}

/// Enumerates running process executable basenames (lowercased) via `CreateToolhelp32Snapshot`.
pub fn get_running_process_names() -> HashSet<String> {
    let mut out = HashSet::new();
    // SAFETY: Snapshot of current system processes, always closed before returning.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    if snap == INVALID_HANDLE_VALUE || snap.is_invalid() {
        return out;
    }

    let mut pe = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `pe.dwSize` initialized to `size_of::<PROCESSENTRY32W>()`.
    if unsafe { Process32FirstW(snap, &mut pe).is_ok() } {
        loop {
            let end = pe
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(pe.szExeFile.len());
            let name = String::from_utf16_lossy(&pe.szExeFile[..end])
                .trim()
                .to_ascii_lowercase();
            if !name.is_empty() {
                out.insert(name);
            }
            // SAFETY: Advancing process snapshot iteration.
            if unsafe { Process32NextW(snap, &mut pe).is_err() } {
                break;
            }
        }
    }

    // SAFETY: Closing Toolhelp32 snapshot handle.
    unsafe {
        let _ = CloseHandle(snap);
    }
    out
}

// ---------- NvidiaOverlayAdapter ----------

struct HkeyGuard(HKEY);

impl Drop for HkeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Closing opened HKCU registry handle.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
            self.0 = HKEY::default();
        }
    }
}

#[derive(Debug, Clone)]
pub struct NvidiaShortcut {
    pub app_id: String,
    pub app_name: String,
    pub shortcut_id: String,
    pub reg_prefix: String,
    pub hotkey: String,
    pub display_name: String,
    pub vks: Vec<u32>,
    pub desc_vi: String,
    pub desc_en: String,
    pub desc_ja: String,
    pub desc_ru: String,
    pub desc_zh: String,
}

/// Reads, safely remaps (with automatic atomic backup), and restores NVIDIA Overlay shortcuts
/// in `ShareSettings.json` and `HKCU\...\NVSPCAPS`.
#[derive(Debug, Clone)]
pub struct NvidiaOverlayAdapter {
    pub share_settings_path: PathBuf,
    pub backup_path: PathBuf,
    pub write_registry: bool,
}

impl Default for NvidiaOverlayAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl NvidiaOverlayAdapter {
    pub fn new() -> Self {
        let local_app = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let share_settings_path = local_app
            .join("NVIDIA Corporation")
            .join("NVIDIA Overlay")
            .join("ShareSettings.json");
        let backup_path = AppPaths::resolve().external_hotkey_backups_path();
        Self {
            share_settings_path,
            backup_path,
            write_registry: true,
        }
    }

    /// Isolated constructor for unit tests (`write_registry = false` prevents touching HKCU).
    pub fn with_paths(
        share_settings_path: impl Into<PathBuf>,
        backup_path: impl Into<PathBuf>,
        write_registry: bool,
    ) -> Self {
        Self {
            share_settings_path: share_settings_path.into(),
            backup_path: backup_path.into(),
            write_registry,
        }
    }

    fn read_share_json(&self) -> Option<Map<String, Value>> {
        let text = read_to_string_no_follow_bounded(
            &self.share_settings_path,
            MAX_SHARE_OR_BACKUP_JSON_BYTES,
        )
        .ok()?;
        let val: Value = serde_json::from_str(&text).ok()?;
        val.as_object().cloned()
    }

    fn read_registry_vk(&self, reg_prefix: &str) -> Option<Vec<u32>> {
        if !self.write_registry || reg_prefix.is_empty() {
            return None;
        }
        let subkey_w: Vec<u16> = NVSPCAPS_SUBKEY
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut hkey = HKEY::default();
        // SAFETY: Opening HKCU `NVSPCAPS` read-only.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
            .is_err()
        } {
            return None;
        }
        let _guard = HkeyGuard(hkey);

        let count_bytes = Self::query_reg_binary(hkey, &format!("{reg_prefix}Count"))?;
        if count_bytes.len() < 4 {
            return None;
        }
        let count = u32::from_le_bytes(count_bytes[..4].try_into().ok()?);
        if count == 0 {
            return Some(Vec::new());
        }
        let mut vks = Vec::new();
        for idx in 0..count.min(6) {
            let bytes = Self::query_reg_binary(hkey, &format!("{reg_prefix}{idx}"))?;
            if bytes.len() >= 4 {
                vks.push(u32::from_le_bytes(bytes[..4].try_into().ok()?));
            }
        }
        Some(vks)
    }

    fn query_reg_binary(hkey: HKEY, name: &str) -> Option<Vec<u8>> {
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        // SAFETY: Querying size of `REG_BINARY` value.
        if unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut ty),
                None,
                Some(&mut len),
            )
            .is_err()
        } || ty != REG_BINARY
            || len == 0
            || len > MAX_NVSPCAPS_REG_BINARY_BYTES
        {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let mut actual = len;
        // SAFETY: `buf` is `actual` bytes.
        if unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut actual),
            )
            .is_err()
        } {
            return None;
        }
        buf.truncate(actual as usize);
        Some(buf)
    }

    fn write_registry_vk(&self, reg_prefix: &str, vks: &[u32]) -> bool {
        if !self.write_registry
            || reg_prefix.is_empty()
            || crate::virtual_desktop::active().is_some()
        {
            return false;
        }
        let subkey_w: Vec<u16> = NVSPCAPS_SUBKEY
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut hkey = HKEY::default();
        // SAFETY: Opening HKCU `NVSPCAPS` for read/write only when `self.write_registry` is true.
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_READ | KEY_WRITE,
                &mut hkey,
            )
            .is_err()
        } {
            return false;
        }
        let _guard = HkeyGuard(hkey);

        let count_name: Vec<u16> = format!("{reg_prefix}Count")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let count_le = (vks.len() as u32).to_le_bytes();
        // SAFETY: Writing 4-byte LE `REG_BINARY` count.
        if unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(count_name.as_ptr()),
                Some(0),
                REG_BINARY,
                Some(&count_le),
            )
            .is_err()
        } {
            return false;
        }

        for (idx, &vk) in vks.iter().enumerate() {
            let val_name: Vec<u16> = format!("{reg_prefix}{idx}")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let vk_le = vk.to_le_bytes();
            // SAFETY: Writing 4-byte LE `REG_BINARY` VK entry.
            if unsafe {
                RegSetValueExW(
                    hkey,
                    PCWSTR(val_name.as_ptr()),
                    Some(0),
                    REG_BINARY,
                    Some(&vk_le),
                )
                .is_err()
            } {
                return false;
            }
        }

        for extra_idx in vks.len()..8 {
            let val_name: Vec<u16> = format!("{reg_prefix}{extra_idx}")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: Best-effort cleanup of stale trailing VK entries.
            unsafe {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            }
        }
        true
    }

    pub fn read_shortcuts(&self) -> Vec<NvidiaShortcut> {
        let mut by_id: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        if let Some(data) = self.read_share_json()
            && let Some(raw_sc) = data
                .get("settings")
                .and_then(|s| s.get("shortcuts"))
                .and_then(|sc| sc.as_object())
        {
            for (sid, val) in raw_sc {
                if let Some(arr) = val.as_array() {
                    let vks: Vec<u32> = arr
                        .iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                        .collect();
                    if !vks.is_empty() {
                        by_id.insert(sid.clone(), vks);
                    }
                }
            }
        }

        if self.write_registry {
            for &(sid, reg_prefix, _, _, _, _, _) in &NVIDIA_SHORTCUT_META {
                if !by_id.contains_key(sid)
                    && let Some(reg_vks) = self.read_registry_vk(reg_prefix)
                    && !reg_vks.is_empty()
                {
                    by_id.insert(sid.to_owned(), reg_vks);
                }
            }
        }

        let mut items = Vec::new();
        for (sid, vks) in by_id {
            let hk = vk_sequence_to_hotkey(&vks);
            if hk.is_empty() {
                continue;
            }
            let (reg_prefix, desc_vi, desc_en, desc_ja, desc_ru, desc_zh) = NVIDIA_SHORTCUT_META
                .iter()
                .find(|&&(id, _, _, _, _, _, _)| id == sid)
                .map(|&(_, rp, vi, en, ja, ru, zh)| (rp, vi, en, ja, ru, zh))
                .unwrap_or(("", sid.as_str(), sid.as_str(), sid.as_str(), sid.as_str(), sid.as_str()));
            items.push(NvidiaShortcut {
                app_id: "nvidia_overlay".to_owned(),
                app_name: "NVIDIA Overlay".to_owned(),
                shortcut_id: sid.clone(),
                reg_prefix: reg_prefix.to_owned(),
                display_name: format_display_name(&hk),
                hotkey: hk,
                vks,
                desc_vi: desc_vi.to_owned(),
                desc_en: desc_en.to_owned(),
                desc_ja: desc_ja.to_owned(),
                desc_ru: desc_ru.to_owned(),
                desc_zh: desc_zh.to_owned(),
            });
        }
        items
    }

    fn load_backups(&self) -> Map<String, Value> {
        if let Ok(text) =
            read_to_string_no_follow_bounded(&self.backup_path, MAX_SHARE_OR_BACKUP_JSON_BYTES)
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&text)
            && obj.get("items").is_some_and(|v| v.is_object())
        {
            return obj;
        }
        let mut root = Map::new();
        root.insert("version".to_owned(), json!(1));
        root.insert("items".to_owned(), Value::Object(Map::new()));
        root
    }

    fn save_backups(&self, store: &Map<String, Value>) -> CoreResult<()> {
        if let Some(parent) = Path::new(&self.backup_path).parent()
            && !parent.as_os_str().is_empty()
        {
            create_dir_all_no_reparse(parent)?;
        }
        write_json_atomic(&self.backup_path, store)
    }

    pub fn list_backups(&self) -> Vec<Value> {
        let store = self.load_backups();
        let Some(items) = store.get("items").and_then(|v| v.as_object()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (key, entry_val) in items {
            let Some(entry) = entry_val.as_object() else {
                continue;
            };
            let orig_hk = entry
                .get("original_hotkey")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let new_hk = entry
                .get("current_hotkey")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let shortcut_id = entry
                .get("shortcut_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            out.push(json!({
                "key": key,
                "app_id": entry.get("app_id").and_then(|v| v.as_str()).unwrap_or("nvidia_overlay"),
                "app_name": entry.get("app_name").and_then(|v| v.as_str()).unwrap_or("NVIDIA Overlay"),
                "shortcut_id": shortcut_id,
                "desc_vi": entry.get("desc_vi").and_then(|v| v.as_str()).unwrap_or(shortcut_id),
                "desc_en": entry.get("desc_en").and_then(|v| v.as_str()).unwrap_or(shortcut_id),
                "desc_ja": entry.get("desc_ja").and_then(|v| v.as_str()).unwrap_or(shortcut_id),
                "desc_ru": entry.get("desc_ru").and_then(|v| v.as_str()).unwrap_or(shortcut_id),
                "desc_zh": entry.get("desc_zh").and_then(|v| v.as_str()).unwrap_or(shortcut_id),
                "original_hotkey": orig_hk,
                "original_display": format_display_name(orig_hk),
                "current_hotkey": new_hk,
                "current_display": format_display_name(new_hk),
            }));
        }
        out
    }

    pub fn remap_shortcut(&self, shortcut_id: &str, new_hotkey: &str) -> Value {
        let Some(vks) = hotkey_to_vk_sequence(new_hotkey) else {
            return json!({
                "ok": false,
                "error": format!("Unsupported keyboard hotkey: {new_hotkey:?}"),
            });
        };
        let norm_new = normalize_hotkey(new_hotkey);

        let mut data = self.read_share_json();
        if data.is_none() && !self.write_registry {
            return json!({
                "ok": false,
                "error": "NVIDIA Overlay ShareSettings.json not found.",
            });
        }

        let (reg_prefix, desc_vi, desc_en, desc_ja, desc_ru, desc_zh) = NVIDIA_SHORTCUT_META
            .iter()
            .find(|&&(id, _, _, _, _, _, _)| id == shortcut_id)
            .map(|&(_, rp, vi, en, ja, ru, zh)| (rp, vi, en, ja, ru, zh))
            .unwrap_or(("", shortcut_id, shortcut_id, shortcut_id, shortcut_id, shortcut_id));

        let mut old_vks: Option<Vec<u32>> = data.as_ref().and_then(|root| {
            root.get("settings")
                .and_then(|s| s.get("shortcuts"))
                .and_then(|sc| sc.get(shortcut_id))
                .and_then(|arr| arr.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                        .collect()
                })
        });
        if old_vks.is_none() && !reg_prefix.is_empty() && self.write_registry {
            old_vks = self.read_registry_vk(reg_prefix);
        }
        let Some(old_vks) = old_vks.filter(|v| !v.is_empty()) else {
            return json!({
                "ok": false,
                "error": format!("NVIDIA shortcut {shortcut_id:?} not found."),
            });
        };

        let mut backup_store = self.load_backups();
        let backup_key = format!("nvidia_overlay:{shortcut_id}");
        let items = backup_store
            .entry("items")
            .or_insert_with(|| Value::Object(Map::new()));
        if !items.is_object() {
            *items = Value::Object(Map::new());
        }
        let items_obj = items.as_object_mut().expect("items is object");

        let original_hotkey = if let Some(existing) =
            items_obj.get_mut(&backup_key).and_then(|v| v.as_object_mut())
        {
            existing.insert("current_vks".to_owned(), json!(vks));
            existing.insert("current_hotkey".to_owned(), json!(norm_new));
            existing
                .get("original_hotkey")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned()
        } else {
            let old_hk = vk_sequence_to_hotkey(&old_vks);
            items_obj.insert(
                backup_key.clone(),
                json!({
                    "app_id": "nvidia_overlay",
                    "app_name": "NVIDIA Overlay",
                    "shortcut_id": shortcut_id,
                    "desc_vi": desc_vi,
                    "desc_en": desc_en,
                    "desc_ja": desc_ja,
                    "desc_ru": desc_ru,
                    "desc_zh": desc_zh,
                    "original_vks": old_vks,
                    "original_hotkey": old_hk,
                    "current_vks": vks,
                    "current_hotkey": norm_new,
                }),
            );
            old_hk
        };
        if let Err(err) = self.save_backups(&backup_store) {
            return json!({
                "ok": false,
                "error": format!("Failed to persist hotkey backup: {err}"),
            });
        }

        let mut json_written = false;
        if let Some(ref mut root) = data {
            let settings = root
                .entry("settings")
                .or_insert_with(|| Value::Object(Map::new()));
            if !settings.is_object() {
                *settings = Value::Object(Map::new());
            }
            let shortcuts = settings
                .as_object_mut()
                .expect("settings object")
                .entry("shortcuts")
                .or_insert_with(|| Value::Object(Map::new()));
            if !shortcuts.is_object() {
                *shortcuts = Value::Object(Map::new());
            }
            shortcuts
                .as_object_mut()
                .expect("shortcuts object")
                .insert(shortcut_id.to_owned(), json!(vks));

            if let Err(err) = write_json_atomic(&self.share_settings_path, root) {
                return json!({
                    "ok": false,
                    "error": format!("Failed to write ShareSettings.json: {err}"),
                });
            }
            json_written = true;
        }

        let reg_written = if !reg_prefix.is_empty() {
            self.write_registry_vk(reg_prefix, &vks)
        } else {
            false
        };
        if !json_written && !reg_written {
            return json!({
                "ok": false,
                "error": "Failed to write NVIDIA Overlay configuration.",
            });
        }

        json!({
            "ok": true,
            "app_id": "nvidia_overlay",
            "shortcut_id": shortcut_id,
            "new_hotkey": norm_new,
            "new_display": format_display_name(&norm_new),
            "original_hotkey": original_hotkey,
            "original_display": format_display_name(&original_hotkey),
            "restart_required": true,
        })
    }

    pub fn restore_shortcut(&self, shortcut_id: &str) -> Value {
        let mut backup_store = self.load_backups();
        let backup_key = format!("nvidia_overlay:{shortcut_id}");
        let entry = backup_store
            .get("items")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(&backup_key))
            .and_then(|v| v.as_object())
            .cloned();

        let Some(entry) = entry else {
            return json!({
                "ok": false,
                "error": format!("No backup recorded for {shortcut_id:?}."),
            });
        };
        let Some(orig_arr) = entry.get("original_vks").and_then(|v| v.as_array()) else {
            return json!({
                "ok": false,
                "error": format!("No backup recorded for {shortcut_id:?}."),
            });
        };
        let orig_vks: Vec<u32> = orig_arr
            .iter()
            .take(6)
            .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect();
        let orig_hk = entry
            .get("original_hotkey")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| vk_sequence_to_hotkey(&orig_vks));

        let reg_prefix = NVIDIA_SHORTCUT_META
            .iter()
            .find(|&&(id, _, _, _, _, _, _)| id == shortcut_id)
            .map(|&(_, rp, _, _, _, _, _)| rp)
            .unwrap_or("");

        let mut json_written = false;
        if let Some(mut root) = self.read_share_json() {
            let settings = root
                .entry("settings")
                .or_insert_with(|| Value::Object(Map::new()));
            if !settings.is_object() {
                *settings = Value::Object(Map::new());
            }
            let shortcuts = settings
                .as_object_mut()
                .expect("settings object")
                .entry("shortcuts")
                .or_insert_with(|| Value::Object(Map::new()));
            if !shortcuts.is_object() {
                *shortcuts = Value::Object(Map::new());
            }
            shortcuts
                .as_object_mut()
                .expect("shortcuts object")
                .insert(shortcut_id.to_owned(), json!(orig_vks));

            if let Err(err) = write_json_atomic(&self.share_settings_path, &root) {
                return json!({
                    "ok": false,
                    "error": format!("Failed to restore ShareSettings.json: {err}"),
                });
            }
            json_written = true;
        }

        let reg_written = if !reg_prefix.is_empty() {
            self.write_registry_vk(reg_prefix, &orig_vks)
        } else {
            false
        };
        if !json_written && !reg_written {
            return json!({
                "ok": false,
                "error": "Failed to restore NVIDIA Overlay configuration.",
            });
        }

        if let Some(items_obj) = backup_store.get_mut("items").and_then(|v| v.as_object_mut()) {
            items_obj.remove(&backup_key);
        }
        if let Err(err) = self.save_backups(&backup_store) {
            return json!({
                "ok": false,
                "error": format!("Failed to save backup store: {err}"),
            });
        }

        json!({
            "ok": true,
            "app_id": "nvidia_overlay",
            "shortcut_id": shortcut_id,
            "restored_hotkey": orig_hk,
            "restored_display": format_display_name(&orig_hk),
            "restart_required": true,
        })
    }
}

// ---------- HotkeyConflictAdvisor ----------

pub type ProbeFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;
pub type ProcFn = Arc<dyn Fn() -> HashSet<String> + Send + Sync>;

#[derive(Debug, Clone, Copy, Default)]
pub struct AnalyzeOptions<'a> {
    pub action: Option<&'a str>,
    pub current_bindings: Option<&'a BTreeMap<String, String>>,
    pub lang: &'a str,
    pub nv_shortcuts: Option<&'a [NvidiaShortcut]>,
    pub running_procs: Option<&'a HashSet<String>>,
    pub suppress_enabled: bool,
}

/// 3-layer conflict engine implementing `gh_core::traits::ConflictAdvisor`
/// (`src/hotkey_conflicts.py:742-1138`).
pub struct HotkeyConflictAdvisor {
    pub nvidia: NvidiaOverlayAdapter,
    probe_fn: ProbeFn,
    proc_fn: ProcFn,
}

impl Default for HotkeyConflictAdvisor {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyConflictAdvisor {
    pub fn new() -> Self {
        Self {
            nvidia: NvidiaOverlayAdapter::new(),
            probe_fn: Arc::new(probe_system_hotkey_registered),
            proc_fn: Arc::new(get_running_process_names),
        }
    }

    pub fn with_dependencies(
        nvidia: NvidiaOverlayAdapter,
        probe_fn: ProbeFn,
        proc_fn: ProcFn,
    ) -> Self {
        Self {
            nvidia,
            probe_fn,
            proc_fn,
        }
    }

    fn norm_lang(lang: &str) -> &'static str {
        let low = lang.trim().to_ascii_lowercase();
        if low.starts_with("en") {
            "en"
        } else if low == "ja" || low.starts_with("ja-") || low == "jp" || low.starts_with("japanese") {
            "ja"
        } else if low == "ru" || low.starts_with("ru-") || low.starts_with("russian") {
            "ru"
        } else if gh_core::i18n::is_simplified_chinese_tag(&low) {
            "zh-hans"
        } else {
            "vi"
        }
    }

    fn detect_genshin_conflict(
        &self,
        norm_hk: &str,
        lang: &str,
        suppress_enabled: bool,
    ) -> Option<Value> {
        let jis_hint = lang == "ja" || is_japanese_keyboard_layout_active();
        self.detect_genshin_conflict_with_jis(norm_hk, lang, suppress_enabled, jis_hint)
    }

    fn detect_genshin_conflict_with_jis(
        &self,
        norm_hk: &str,
        lang: &str,
        suppress_enabled: bool,
        is_jis_hint: bool,
    ) -> Option<Value> {
        let (is_mouse, _, mods, main_key) = parse_hotkey_parts(norm_hk);
        if is_mouse || main_key.is_empty() {
            return None;
        }
        let norm_l = Self::norm_lang(lang);

        if main_key == "`" && is_jis_hint {
            let msg = match norm_l {
                "ja" => "JIS（日本語）配列では、1の左の「半角/全角」キーが Windows IME 切替と競合します。VK 0xC0（Alt + @）として割り当てるか、Alt + R / Alt + F7 等への変更をおすすめします。",
                "en" => "On Japanese (JIS 106/109) keyboards, the key left of 1 is 半角/全角 (toggles Windows IME), while ` (VK 0xC0) sits on '@'. Consider using Alt + @ or rebinding to Alt + R / Alt + F7.",
                "ru" => "На японских клавиатурах (JIS 106/109) клавиша слева от 1 — это 半角/全角 (переключение IME), а ` (VK 0xC0) находится на '@'. Используйте Alt + @ или Alt + R / Alt + F7.",
                "zh-hans" => "在日语 (JIS 106/109) 键盘上，1 左侧的键是 半角/全角（切换 Windows 输入法），而 `（VK 0xC0）位于 '@' 键。建议使用 Alt + @，或改为 Alt + R / Alt + F7。",
                _ => "Trên bàn phím Nhật (JIS 106/109), phím bên trái số 1 là 半角/全角 (bật/tắt IME Windows), còn mã ` (0xC0) nằm ở phím '@'. Nên dùng Alt + @ hoặc đổi sang Alt + R / Alt + F7.",
            };
            return Some(json!({
                "kind": "jis_ime",
                "severity": "info",
                "app_id": "windows_ime",
                "app_name": "Windows IME (JIS)",
                "shortcut_id": main_key,
                "can_remap": false,
                "message": msg,
            }));
        }

        if let Some(&(_, vi_name, en_name, ja_name, ru_name, zh_name)) = GENSHIN_ALWAYS_TRIGGERED_KEYS
            .iter()
            .find(|&&(k, _, _, _, _, _)| k == main_key)
        {
            let feat = match norm_l {
                "en" => en_name,
                "ja" => ja_name,
                "ru" => ru_name,
                "zh-hans" => zh_name,
                _ => vi_name,
            };
            if !mods.is_empty() && suppress_enabled {
                let mod_txt = mods
                    .iter()
                    .map(|m| title_case_ascii(m))
                    .collect::<Vec<_>>()
                    .join("+");
                let key_upper = main_key.to_ascii_uppercase();
                let msg = match norm_l {
                    "en" => format!(
                        "Trigger-key suppression intercepts {key_upper} ({feat}) while the game is focused so it won't open the in-game menu."
                    ),
                    "ja" => format!(
                        "ゲームフォーカス中はトリガーキー抑制により {key_upper}（{feat}）の入力を遮断するため、ゲーム内メニューが開きません（{mod_txt}+{key_upper}）。"
                    ),
                    "ru" => format!(
                        "Перехват клавиши блокирует {key_upper} ({feat}), пока игра активна ({mod_txt}+{key_upper}), поэтому игровое меню не откроется."
                    ),
                    "zh-hans" => format!("游戏处于前台时会拦截触发键 {key_upper}（{feat}），因此不会打开游戏内菜单（{mod_txt}+{key_upper}）。"),
                    _ => format!(
                        "Đã tự chặn phím {key_upper} ({feat}) khi chơi game (tổ hợp {mod_txt}+{key_upper}) nên sẽ không làm bật menu game."
                    ),
                };
                return Some(json!({
                    "kind": "genshin",
                    "severity": "info",
                    "suppressed": true,
                    "app_id": "genshin_impact",
                    "app_name": "Genshin Impact",
                    "shortcut_id": main_key,
                    "can_remap": false,
                    "message": msg,
                }));
            }

            let key_upper = main_key.to_ascii_uppercase();
            let mods_slash = mods
                .iter()
                .map(|m| title_case_ascii(m))
                .collect::<Vec<_>>()
                .join("/");
            let mods_plus = mods
                .iter()
                .map(|m| title_case_ascii(m))
                .collect::<Vec<_>>()
                .join("+");
            let msg = match (norm_l, !mods.is_empty()) {
                ("en", true) => {
                    format!("Genshin Impact reads {key_upper} ({feat}) even when {mods_slash} is held.")
                }
                ("en", false) => format!("Genshin Impact opens {key_upper} ({feat})."),
                ("ja", true) => format!(
                    "原神は {mods_plus} を押していても {key_upper}（{feat}）を認識します！"
                ),
                ("ja", false) => format!("原神の標準キーと競合しています: {key_upper}（{feat}）。"),
                ("ru", true) => format!(
                    "Genshin Impact всё равно считывает {key_upper} ({feat}), даже если зажата {mods_plus}!"
                ),
                ("zh-hans", true) => format!("即使按住 {mods_plus}，原神仍会响应 {key_upper}（{feat}）！"),
                ("ru", false) => format!("Совпадает с клавишей Genshin Impact: {key_upper} ({feat})."),
                ("zh-hans", false) => format!("与原神默认按键冲突：{key_upper}（{feat}）。"),
                (_, true) => format!(
                    "Genshin vẫn nhận phím {key_upper} ({feat}) kể cả khi giữ {mods_plus}!"
                ),
                (_, false) => {
                    format!("Trùng phím mặc định của Genshin: {key_upper} ({feat}).")
                }
            };
            return Some(json!({
                "kind": "genshin",
                "severity": "warn",
                "app_id": "genshin_impact",
                "app_name": "Genshin Impact",
                "shortcut_id": main_key,
                "can_remap": false,
                "message": msg,
            }));
        }

        if let Some(&(_, vi_name, en_name, ja_name, ru_name, zh_name)) = GENSHIN_COMBAT_KEYS
            .iter()
            .find(|&&(k, _, _, _, _, _)| k == main_key)
            && !mods.contains("alt")
        {
            let feat = match norm_l {
                "en" => en_name,
                "ja" => ja_name,
                "ru" => ru_name,
                "zh-hans" => zh_name,
                _ => vi_name,
            };
            let key_upper = main_key.to_ascii_uppercase();
            let msg = match norm_l {
                "en" => format!(
                    "Conflicts with Genshin Impact combat/movement key {key_upper} ({feat})."
                ),
                "ja" => format!("原神の移動・戦闘キー {key_upper}（{feat}）と競合しています。"),
                "ru" => format!("Конфликтует с клавишей управления/боя в Genshin: {key_upper} ({feat})."),
                "zh-hans" => format!("与原神的移动/战斗按键 {key_upper}（{feat}）冲突。"),
                _ => format!("Trùng phím điều khiển trong Genshin: {key_upper} ({feat})."),
            };
            return Some(json!({
                "kind": "genshin",
                "severity": "warn",
                "app_id": "genshin_impact",
                "app_name": "Genshin Impact",
                "shortcut_id": main_key,
                "can_remap": false,
                "message": msg,
            }));
        }

        None
    }

    fn detect_external_conflicts(
        &self,
        norm_hk: &str,
        lang: &str,
        nv_shortcuts: &[NvidiaShortcut],
        running_procs: &HashSet<String>,
    ) -> Vec<Value> {
        if is_mouse_hotkey(norm_hk) {
            return Vec::new();
        }
        let norm_l = Self::norm_lang(lang);
        let mut out = Vec::new();

        for item in nv_shortcuts {
            if normalize_hotkey(&item.hotkey) != norm_hk {
                continue;
            }
            let label = match norm_l {
                "en" => &item.desc_en,
                "ja" => {
                    if item.desc_ja.is_empty() {
                        &item.desc_en
                    } else {
                        &item.desc_ja
                    }
                }
                "ru" => {
                    if item.desc_ru.is_empty() {
                        &item.desc_en
                    } else {
                        &item.desc_ru
                    }
                }
                "zh-hans" => {
                    if item.desc_zh.is_empty() {
                        &item.desc_en
                    } else {
                        &item.desc_zh
                    }
                }
                _ => &item.desc_vi,
            };
            let msg = match norm_l {
                "en" => format!(
                    "Used by NVIDIA Overlay ({label}). You can switch keys or remap NVIDIA's shortcut."
                ),
                "ja" => format!(
                    "NVIDIA オーバーレイ（{label}）と重複しています。別のキーへ変更するか NVIDIA 側のキーを自動変更できます。"
                ),
                "ru" => format!(
                    "Занято в NVIDIA Overlay ({label}). Можно выбрать другую клавишу или переназначить клавишу NVIDIA."
                ),
                "zh-hans" => format!("已被 NVIDIA 浮窗（{label}）占用。你可以换一个按键，或改绑 NVIDIA 的快捷键。"),
                _ => format!(
                    "Đang trùng NVIDIA Overlay ({label}). Bạn có thể đổi phím khác hoặc chiếm & đổi phím NVIDIA."
                ),
            };
            out.push(json!({
                "kind": "external_config",
                "severity": "error",
                "app_id": "nvidia_overlay",
                "app_name": "NVIDIA Overlay",
                "shortcut_id": item.shortcut_id,
                "shortcut_label": label,
                "can_remap": true,
                "current_external_hotkey": item.hotkey,
                "current_external_display": item.display_name,
                "message": msg,
            }));
        }

        let nv_running = running_procs.contains("nvidia overlay.exe")
            || running_procs.contains("nvsphelper64.exe")
            || running_procs.contains("nvcontainer.exe");
        let probed_taken = (self.probe_fn)(norm_hk);
        if probed_taken && out.is_empty() {
            let mut matched_known = false;
            for entry in &KNOWN_OVERLAY_DEFAULTS {
                if normalize_hotkey(entry.default_hotkey) != norm_hk {
                    continue;
                }
                if entry.processes.iter().any(|p| running_procs.contains(*p)) {
                    matched_known = true;
                    let desc = match norm_l {
                        "en" => entry.desc_en,
                        "ja" => entry.desc_ja,
                        "ru" => entry.desc_ru,
                        "zh-hans" => entry.desc_zh,
                        _ => entry.desc_vi,
                    };
                    let msg = match norm_l {
                        "en" => format!("Active hotkey held by {} ({desc}).", entry.app_name),
                        "ja" => format!(
                            "{}（{desc}）がシステム全体のホットキーとして占有しています。",
                            entry.app_name
                        ),
                        "ru" => format!(
                            "Клавиша глобально занята программой {} ({desc}).",
                            entry.app_name
                        ),
                        "zh-hans" => format!("该热键已被 {}（{desc}）全局占用。", entry.app_name),
                        _ => format!(
                            "Phím này đang bị {} ({desc}) đăng ký toàn cục.",
                            entry.app_name
                        ),
                    };
                    out.push(json!({
                        "kind": "external_live",
                        "severity": "error",
                        "app_id": entry.app_id,
                        "app_name": entry.app_name,
                        "shortcut_id": entry.default_hotkey,
                        "can_remap": false,
                        "message": msg,
                    }));
                    break;
                }
            }
            if !matched_known {
                let owner = if nv_running {
                    "NVIDIA Overlay / Windows"
                } else {
                    match norm_l {
                        "en" => "another app / Windows",
                        "ja" => "他のアプリ / Windows",
                        "ru" => "другим приложением / Windows",
                        "zh-hans" => "其他应用 / Windows",
                        _ => "ứng dụng khác / Windows",
                    }
                };
                let msg = match norm_l {
                    "en" => format!(
                        "Already registered system-wide by {owner} (may conflict unless taken over)."
                    ),
                    "ja" => format!(
                        "{owner} によりシステム全体のホットキーとして登録済みです（競合する可能性があります）。"
                    ),
                    "ru" => format!(
                        "Уже глобально зарегистрирована {owner} (может конфликтовать в системе)."
                    ),
                    "zh-hans" => format!("已被 {owner} 注册为系统全局热键（可能产生冲突）。"),
                    _ => format!("Phím này đang bị {owner} đăng ký toàn cục trên Windows."),
                };
                out.push(json!({
                    "kind": "external_live",
                    "severity": "error",
                    "app_id": "system",
                    "app_name": owner,
                    "shortcut_id": "",
                    "can_remap": false,
                    "message": msg,
                }));
            }
        }
        out
    }

    fn is_hotkey_clean(
        &self,
        cand_hk: &str,
        used_norms: &HashSet<String>,
        nv_norms: &HashSet<String>,
    ) -> bool {
        let norm = normalize_hotkey(cand_hk);
        if norm.is_empty() || used_norms.contains(&norm) || nv_norms.contains(&norm) {
            return false;
        }
        if self
            .detect_genshin_conflict_with_jis(&norm, "vi", false, false)
            .is_some()
        {
            return false;
        }
        if (self.probe_fn)(&norm) {
            return false;
        }
        true
    }

    pub fn suggest_safe_hotkeys(
        &self,
        action: Option<&str>,
        current_bindings: Option<&BTreeMap<String, String>>,
        count: usize,
        nv_shortcuts: Option<&[NvidiaShortcut]>,
    ) -> Vec<Value> {
        let mut used_norms = HashSet::new();
        if let Some(bindings) = current_bindings {
            for (act_name, hk) in bindings {
                if action == Some(act_name.as_str()) {
                    continue;
                }
                if !hk.is_empty() {
                    used_norms.insert(normalize_hotkey(hk));
                }
            }
        }

        let owned_nv;
        let nv_list = match nv_shortcuts {
            Some(list) => list,
            None => {
                owned_nv = self.nvidia.read_shortcuts();
                &owned_nv
            }
        };
        let nv_norms: HashSet<String> = nv_list
            .iter()
            .filter(|it| !it.hotkey.is_empty())
            .map(|it| normalize_hotkey(&it.hotkey))
            .collect();

        let mut suggestions: Vec<(String, Value)> = Vec::new();
        for &cand in &SAFE_SUGGESTION_POOL {
            if suggestions.len() >= count {
                break;
            }
            if self.is_hotkey_clean(cand, &used_norms, &nv_norms) {
                let norm = normalize_hotkey(cand);
                let item = json!({
                    "hotkey": norm,
                    "display_name": format_display_name(&norm),
                });
                suggestions.push((norm, item));
            }
        }
        if suggestions.len() < count {
            for &cand in &SAFE_SUGGESTION_POOL {
                if suggestions.len() >= count {
                    break;
                }
                let norm = normalize_hotkey(cand);
                if suggestions.iter().any(|(h, _)| h == &norm) {
                    continue;
                }
                if self.is_hotkey_clean(cand, &used_norms, &nv_norms) {
                    let item = json!({
                        "hotkey": norm,
                        "display_name": format_display_name(&norm),
                    });
                    suggestions.push((norm, item));
                }
            }
        }

        suggestions.into_iter().map(|(_, v)| v).collect()
    }

    pub fn analyze_hotkey(
        &self,
        hotkey_str: &str,
        action: Option<&str>,
        current_bindings: Option<&BTreeMap<String, String>>,
        lang: &str,
        suppress_enabled: bool,
    ) -> Value {
        self.analyze_hotkey_with(
            hotkey_str,
            AnalyzeOptions {
                action,
                current_bindings,
                lang,
                nv_shortcuts: None,
                running_procs: None,
                suppress_enabled,
            },
        )
    }

    pub fn analyze_hotkey_with(&self, hotkey_str: &str, opts: AnalyzeOptions<'_>) -> Value {
        let norm_lang = Self::norm_lang(if opts.lang.is_empty() { "vi" } else { opts.lang });
        let norm_hk = normalize_hotkey(hotkey_str);

        let owned_nv;
        let nv_list = match opts.nv_shortcuts {
            Some(list) => list,
            None => {
                owned_nv = self.nvidia.read_shortcuts();
                &owned_nv
            }
        };
        let owned_procs;
        let procs = match opts.running_procs {
            Some(p) => p,
            None => {
                owned_procs = (self.proc_fn)();
                &owned_procs
            }
        };

        let mut conflicts: Vec<Value> = Vec::new();
        if let Some(bindings) = opts.current_bindings {
            for (other_act, other_hk) in bindings {
                if opts.action == Some(other_act.as_str()) {
                    continue;
                }
                if !other_hk.is_empty() && normalize_hotkey(other_hk) == norm_hk {
                    let msg = match norm_lang {
                        "en" => format!("Already assigned to [{other_act}] in Genshin Helper."),
                        "ja" => format!("Genshin Helper の [{other_act}] にすでに割り当てられています。"),
                        "ru" => format!("Уже назначено для [{other_act}] в Genshin Helper."),
                        "zh-hans" => format!("已分配给 Genshin Helper 的 [{other_act}]。"),
                        _ => format!("Trùng với chức năng [{other_act}] trong Genshin Helper."),
                    };
                    conflicts.push(json!({
                        "kind": "internal",
                        "severity": "error",
                        "app_id": "genshin_helper",
                        "app_name": "Genshin Helper",
                        "shortcut_id": other_act,
                        "can_remap": false,
                        "message": msg,
                    }));
                }
            }
        }

        if norm_hk == "alt+f4" {
            let msg = match norm_lang {
                "en" => "Alt + F4 is the Windows shortcut to close the active window! If focus shifts or suppression is off, it will close the game or browser.",
                "ja" => "Alt + F4 は Windows のウィンドウを閉じるショートカットです！フォーカスが外れたり抑制が無効な場合、ゲームやブラウザが閉じられます。",
                "ru" => "Alt + F4 — системное сочетание Windows для закрытия окна! При потере фокуса или выключенном перехвате оно закроет игру или браузер.",
                "zh-hans" => "Alt + F4 是 Windows 关闭当前窗口的快捷键！一旦焦点切换或未启用拦截，就会关闭游戏或浏览器。",
                _ => "Alt + F4 là phím tắt đóng cửa sổ của Windows! Khi mất focus hoặc tắt chặn phím, tổ hợp này sẽ đóng thẳng game hoặc trình duyệt.",
            };
            conflicts.push(json!({
                "kind": "windows_system",
                "severity": "error",
                "app_id": "windows_system",
                "app_name": "Windows System",
                "shortcut_id": "close_window",
                "can_remap": false,
                "message": msg,
            }));
        }

        if let Some(g_conf) =
            self.detect_genshin_conflict(&norm_hk, norm_lang, opts.suppress_enabled)
        {
            conflicts.push(g_conf);
        }

        conflicts.extend(self.detect_external_conflicts(&norm_hk, norm_lang, nv_list, procs));

        let severity = if conflicts
            .iter()
            .any(|c| c.get("severity").and_then(|s| s.as_str()) == Some("error"))
        {
            "error"
        } else if conflicts
            .iter()
            .any(|c| c.get("severity").and_then(|s| s.as_str()) == Some("warn"))
        {
            "warn"
        } else if !conflicts.is_empty() {
            "info"
        } else {
            "ok"
        };

        let suggestions = if severity == "warn" || severity == "error" {
            self.suggest_safe_hotkeys(opts.action, opts.current_bindings, 3, Some(nv_list))
        } else {
            Vec::new()
        };

        json!({
            "hotkey": norm_hk,
            "display_name": format_display_name(&norm_hk),
            "ok": severity != "warn" && severity != "error",
            "severity": severity,
            "conflicts": conflicts,
            "suggestions": suggestions,
        })
    }

    pub fn analyze_all(
        &self,
        bindings: &BTreeMap<String, String>,
        lang: &str,
        suppress_enabled: bool,
    ) -> Value {
        let nv_list = self.nvidia.read_shortcuts();
        let procs = (self.proc_fn)();
        let mut results = Map::new();
        for (act, hk) in bindings {
            if hk.is_empty() {
                continue;
            }
            results.insert(
                act.clone(),
                self.analyze_hotkey_with(
                    hk,
                    AnalyzeOptions {
                        action: Some(act),
                        current_bindings: Some(bindings),
                        lang,
                        nv_shortcuts: Some(&nv_list),
                        running_procs: Some(&procs),
                        suppress_enabled,
                    },
                ),
            );
        }
        json!({
            "ok": true,
            "actions": results,
            "active_backups": self.nvidia.list_backups(),
            "nvidia_detected": !nv_list.is_empty(),
        })
    }

    pub fn remap_external_hotkey(
        &self,
        app_id: &str,
        shortcut_id: &str,
        new_hotkey: &str,
        current_bindings: Option<&BTreeMap<String, String>>,
        lang: &str,
    ) -> Value {
        let norm_lang = Self::norm_lang(lang);
        if app_id != "nvidia_overlay" {
            let msg = match norm_lang {
                "en" => format!("Automatic remapping is not supported for {app_id:?}."),
                "ja" => format!("{app_id:?} の自動キー変更はまだサポートされていません。"),
                "ru" => format!("Автоматическое переназначение пока не поддерживается для {app_id:?}."),
                "zh-hans" => format!("暂不支持为 {app_id:?} 自动改绑。"),
                _ => format!("Chưa hỗ trợ tự đổi phím trực tiếp cho {app_id:?}."),
            };
            return json!({ "ok": false, "error": msg });
        }

        let norm_new = normalize_hotkey(new_hotkey);
        if hotkey_to_vk_sequence(&norm_new).is_none() {
            let msg = match norm_lang {
                "en" => "Please enter a valid keyboard combination (not mouse).",
                "ja" => "有効なキーボード組み合わせ（マウス以外）を入力してください。",
                "ru" => "Укажите допустимую комбинацию клавиатуры (не мыши).",
                "zh-hans" => "请输入有效的键盘组合键（不能是鼠标）。",
                _ => "Vui lòng chọn tổ hợp phím bàn phím hợp lệ cho app kia.",
            };
            return json!({ "ok": false, "error": msg });
        }

        if let Some(bindings) = current_bindings {
            for (act, hk) in bindings {
                if !hk.is_empty() && normalize_hotkey(hk) == norm_new {
                    let disp = format_display_name(&norm_new);
                    let msg = match norm_lang {
                        "en" => format!("Replacement hotkey [{disp}] is already used by [{act}]."),
                        "ja" => format!("新しいキー [{disp}] はすでに [{act}] で使用中です。"),
                        "ru" => format!("Новая клавиша [{disp}] уже занята действием [{act}]."),
                        "zh-hans" => format!("新热键 [{disp}] 已被 [{act}] 使用。"),
                        _ => format!("Phím mới [{disp}] đang trùng với [{act}] của app!"),
                    };
                    return json!({ "ok": false, "error": msg });
                }
            }
        }

        for existing in self.nvidia.read_shortcuts() {
            if existing.shortcut_id != shortcut_id
                && normalize_hotkey(&existing.hotkey) == norm_new
            {
                let disp = format_display_name(&norm_new);
                let msg = match norm_lang {
                    "en" => format!(
                        "NVIDIA Overlay already uses [{disp}] for {}.",
                        existing.desc_en
                    ),
                    "ja" => format!(
                        "NVIDIA オーバーレイはすでに [{disp}] を {} に割り当てています。",
                        if existing.desc_ja.is_empty() {
                            &existing.desc_en
                        } else {
                            &existing.desc_ja
                        }
                    ),
                    "ru" => format!(
                        "NVIDIA Overlay уже использует [{disp}] для: {}.",
                        if existing.desc_ru.is_empty() {
                            &existing.desc_en
                        } else {
                            &existing.desc_ru
                        }
                    ),
                    "zh-hans" => format!(
                        "NVIDIA 浮窗已将 [{disp}] 用于：{}。",
                        if existing.desc_zh.is_empty() {
                            &existing.desc_en
                        } else {
                            &existing.desc_zh
                        }
                    ),
                    _ => format!(
                        "NVIDIA Overlay đang dùng [{disp}] cho {}!",
                        existing.desc_vi
                    ),
                };
                return json!({ "ok": false, "error": msg });
            }
        }

        if (self.probe_fn)(&norm_new) {
            let disp = format_display_name(&norm_new);
            let msg = match norm_lang {
                "en" => format!("[{disp}] is currently held by another Windows hotkey."),
                "ja" => format!("[{disp}] は別の Windows ホットキーによって占有されています。"),
                "ru" => format!("Сочетание [{disp}] уже занято другим глобальным хоткеем Windows."),
                "zh-hans" => format!("[{disp}] 已被另一个 Windows 全局热键占用。"),
                _ => format!("Phím [{disp}] đang bị một phần mềm khác trên Windows giữ."),
            };
            return json!({ "ok": false, "error": msg });
        }

        let mut res = self.nvidia.remap_shortcut(shortcut_id, &norm_new);
        if res.get("ok").and_then(|v| v.as_bool()) == Some(true)
            && let Some(obj) = res.as_object_mut()
        {
            obj.insert(
                "active_backups".to_owned(),
                Value::Array(self.nvidia.list_backups()),
            );
        }
        res
    }

    pub fn restore_external_hotkey(&self, app_id: &str, shortcut_id: &str) -> Value {
        if app_id != "nvidia_overlay" {
            return json!({
                "ok": false,
                "error": format!("Unsupported app_id {app_id:?}"),
            });
        }
        let mut res = self.nvidia.restore_shortcut(shortcut_id);
        if res.get("ok").and_then(|v| v.as_bool()) == Some(true)
            && let Some(obj) = res.as_object_mut()
        {
            obj.insert(
                "active_backups".to_owned(),
                Value::Array(self.nvidia.list_backups()),
            );
        }
        res
    }
}

fn extract_bindings(request: &Value) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(obj) = request.get("bindings").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_owned());
            }
        }
    }
    map
}

impl ConflictAdvisor for HotkeyConflictAdvisor {
    fn check_conflicts(&self, request: &Value) -> CoreResult<Value> {
        let lang = request
            .get("lang")
            .and_then(|v| v.as_str())
            .unwrap_or("vi");
        let suppress_enabled = request
            .get("suppress_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let bindings = extract_bindings(request);

        let single_hk = request
            .get("hotkey")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(hk) = single_hk {
            let action = request
                .get("action")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let single =
                self.analyze_hotkey(hk, action, Some(&bindings), lang, suppress_enabled);
            let nv_list = self.nvidia.read_shortcuts();
            return Ok(json!({
                "ok": true,
                "single": single,
                "active_backups": self.nvidia.list_backups(),
                "nvidia_detected": !nv_list.is_empty(),
            }));
        }

        Ok(self.analyze_all(&bindings, lang, suppress_enabled))
    }

    fn remap_external(&self, request: &Value) -> CoreResult<Value> {
        let app_id = request
            .get("app_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let shortcut_id = request
            .get("shortcut_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let non_empty_str = |key: &str| {
            request
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let new_hotkey = non_empty_str("new_external_hotkey")
            .or_else(|| non_empty_str("new_hotkey"))
            .unwrap_or("");

        if app_id.is_empty() || shortcut_id.is_empty() || new_hotkey.is_empty() {
            return Err(CoreError::InvalidArgument(
                "app_id, shortcut_id, and new_external_hotkey are required".to_owned(),
            ));
        }

        let lang = request
            .get("lang")
            .and_then(|v| v.as_str())
            .unwrap_or("vi");
        let mut bindings = extract_bindings(request);
        if let (Some(claim_act), Some(claim_hk)) = (
            request
                .get("claim_action")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            request
                .get("claim_hotkey")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            bindings.insert(claim_act.to_owned(), claim_hk.to_owned());
        }

        Ok(self.remap_external_hotkey(app_id, shortcut_id, new_hotkey, Some(&bindings), lang))
    }

    fn restore_external(&self, request: &Value) -> CoreResult<Value> {
        let app_id = request
            .get("app_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let shortcut_id = request
            .get("shortcut_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if app_id.is_empty() || shortcut_id.is_empty() {
            return Err(CoreError::InvalidArgument(
                "app_id and shortcut_id are required".to_owned(),
            ));
        }
        Ok(self.restore_external_hotkey(app_id, shortcut_id))
    }
}

/// Genshin Impact default PC controller bindings (read-only conflict advisor).
pub const GENSHIN_CONTROLLER_BUTTONS: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("a", "Jump / Confirm", "Nhảy / Xác nhận", "ジャンプ / 決定", "Прыжок / Подтвердить", "跳跃/确认"),
    ("b", "Attack / Cancel", "Tấn công / Hủy", "通常攻撃 / キャンセル", "Атака / Отмена", "攻击/取消"),
    ("x", "Interact / Gather", "Tương tác / Nhặt đồ", "会話 / 拾う", "Взаимодействие / Подбор", "交互/采集"),
    ("y", "Elemental Burst", "Kỹ năng Nộ (Q)", "元素爆発", "Взрыв стихии", "元素爆发"),
    ("dpad_up", "Party Slot 1", "Đổi nhân vật 1", "キャラ切替 1", "Персонаж 1", "切换角色 1"),
    ("dpad_right", "Party Slot 2", "Đổi nhân vật 2", "キャラ切替 2", "Персонаж 2", "切换角色 2"),
    ("dpad_down", "Party Slot 3", "Đổi nhân vật 3", "キャラ切替 3", "Персонаж 3", "切换角色 3"),
    ("dpad_left", "Party Slot 4", "Đổi nhân vật 4", "キャラ切替 4", "Персонаж 4", "切换角色 4"),
    ("lb", "Shortcut Wheel", "Vòng phím tắt (Tab)", "ショートカットホイール", "Колесо быстрого доступа", "快捷轮盘"),
    ("rb", "Sprint / Dash", "Chạy nhanh / Lướt", "ダッシュ", "Спринт / Рывок", "冲刺"),
    ("lt", "Elemental Sight / Aim", "Góc nhìn Nguyên Tố / Ngắm", "元素視覚 / 照準", "Чувство стихий / Прицел", "元素视野/瞄准"),
    ("rt", "Elemental Skill", "Kỹ năng Nguyên Tố (E)", "元素スキル", "Элементальный навык", "元素战技"),
    ("view", "Open Map", "Mở Bản đồ (M)", "マップを開く", "Открыть карту", "打开地图"),
    ("menu", "Paimon Menu", "Menu Paimon (Esc)", "パイモンメニュー", "Меню Паймон", "派蒙菜单"),
    ("l3", "Navigate Quest", "Dẫn đường nhiệm vụ", "目標追跡", "Отследить задание", "任务追踪"),
    ("r3", "Reset Camera", "Đặt lại góc quay", "カメラリセット", "Сброс камеры", "重置镜头"),
];

pub const SAFE_GAMEPAD_SUGGESTION_POOL: &[&str] = &[
    "r3+dpad_up",
    "r3+dpad_down",
    "r3+dpad_right",
    "r3+dpad_left",
    "r3+x",
    "r3+b",
    "r3+a",
    "r3+y",
    "r3+rb",
    "l3+rb",
    "l3+dpad_up",
    "l3+dpad_down",
    "l3+dpad_left",
    "l3+dpad_right",
    "l3+view",
    "l3+menu",
];

fn gamepad_btn_in_game_info(
    canonical: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str, &'static str)> {
    GENSHIN_CONTROLLER_BUTTONS
        .iter()
        .find(|(k, _, _, _, _, _)| *k == canonical)
        .map(|(_, en, vi, ja, ru, zh)| (*en, *vi, *ja, *ru, *zh))
}

impl HotkeyConflictAdvisor {
    /// Analyze controller bindings against duplicates and Genshin Impact's 16 native PC controller
    /// buttons (read-only polling cannot suppress them).
    pub fn analyze_gamepad_bindings(
        bindings: &BTreeMap<String, String>,
        lang: &str,
        glyph_style: gh_core::gamepad::GamepadGlyphStyle,
    ) -> Value {
        use gh_core::gamepad::{
            GAMEPAD_ACTION_NAMES, GamepadButton, format_gamepad_combo_display,
            normalize_gamepad_combo, parse_gamepad_combo,
        };
        let norm_l = Self::norm_lang(lang);

        let mut by_combo: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut used_combos: HashSet<String> = HashSet::new();
        for action in GAMEPAD_ACTION_NAMES {
            if let Some(raw) = bindings.get(action)
                && !raw.trim().is_empty()
            {
                let canon = normalize_gamepad_combo(raw);
                if !canon.is_empty() {
                    used_combos.insert(canon.clone());
                    by_combo.entry(canon).or_default().push(action.to_string());
                }
            }
        }

        let mut actions_out = serde_json::Map::new();
        for action in GAMEPAD_ACTION_NAMES {
            let raw = bindings
                .get(action)
                .map(String::as_str)
                .unwrap_or("")
                .trim();
            if raw.is_empty() {
                actions_out.insert(
                    action.to_string(),
                    json!({
                        "combo": "",
                        "display": "",
                        "ok": true,
                        "conflicts": [],
                        "suggestions": [],
                    }),
                );
                continue;
            }

            let Some(parsed) = parse_gamepad_combo(raw) else {
                let detail = match norm_l {
                    "vi" => format!("Tổ hợp tay cầm không hợp lệ: {raw}"),
                    "ja" => format!("無効なコントローラー入力です: {raw}"),
                    "ru" => format!("Недопустимая комбинация геймпада: {raw}"),
                    "zh-hans" => format!("无效的手柄组合键：{raw}"),
                    _ => format!("Invalid gamepad combo: {raw}"),
                };
                actions_out.insert(
                    action.to_string(),
                    json!({
                        "combo": raw,
                        "display": raw,
                        "ok": false,
                        "conflicts": [{
                            "severity": "error",
                            "source": "invalid_binding",
                            "detail": detail,
                        }],
                        "suggestions": [],
                    }),
                );
                continue;
            };

            let canon = parsed.normalized.clone();
            let display = format_gamepad_combo_display(&canon, glyph_style);
            let mut conflicts = Vec::new();

            if let Some(peers) = by_combo.get(&canon) {
                let others: Vec<String> = peers
                    .iter()
                    .filter(|p| p.as_str() != action)
                    .cloned()
                    .collect();
                if !others.is_empty() {
                    let joined = others.join(", ");
                    let detail = match norm_l {
                        "vi" => format!("Trùng tổ hợp với hành động: {joined}"),
                        "ja" => format!("他の操作と重複しています: {joined}"),
                        "ru" => format!("Комбинация совпадает с: {joined}"),
                        "zh-hans" => format!("与其他操作的组合键重复：{joined}"),
                        _ => format!("Duplicate combo shared with: {joined}"),
                    };
                    conflicts.push(json!({
                        "severity": "error",
                        "source": "duplicate_action",
                        "peers": others,
                        "detail": detail,
                    }));
                }
            }

            let btn_count = parsed.modifiers.len() + 1;
            let has_safe_anchor = btn_count >= 2
                && (parsed.modifiers.contains(&GamepadButton::R3)
                    || parsed.modifiers.contains(&GamepadButton::L3)
                    || parsed.modifiers.contains(&GamepadButton::Touchpad)
                    || parsed.trigger == GamepadButton::Touchpad);

            if btn_count == 1 {
                let single = parsed.trigger.canonical_token();
                if let Some((en_use, vi_use, ja_use, ru_use, zh_use)) = gamepad_btn_in_game_info(single) {
                    let (in_game_action, detail) = match norm_l {
                        "vi" => (
                            vi_use,
                            format!(
                                "Tay cầm dùng read-only polling nên nút '{display}' vẫn kích hoạt trong game ({vi_use}). Khuyên dùng tổ hợp R3+ hoặc L3+."
                            ),
                        ),
                        "ja" => (
                            ja_use,
                            format!(
                                "コントローラー監視は読み取り専用のため、'{display}' を押すとゲーム内の動作（{ja_use}）も反応します。R3+ または L3+ との同時押しを推奨します。"
                            ),
                        ),
                        "ru" => (
                            ru_use,
                            format!(
                                "Опрос геймпада работает только на чтение, поэтому '{display}' срабатывает и в игре ({ru_use}). Рекомендуется комбинация с R3+ или L3+."
                            ),
                        ),
                        "zh-hans" => (
                            zh_use,
                            format!(
                                "手柄仅以只读方式监听，因此按下“{display}”时游戏内的操作（{zh_use}）也会触发。建议使用 R3+ 或 L3+ 组合键。"
                            ),
                        ),
                        _ => (
                            en_use,
                            format!(
                                "Controller polling is read-only so '{display}' still triggers in Genshin ({en_use}). Prefer an R3+ or L3+ chord."
                            ),
                        ),
                    };
                    conflicts.push(json!({
                        "severity": "warning",
                        "source": "genshin_controller",
                        "in_game_action": in_game_action,
                        "detail": detail,
                    }));
                }
            } else if canon == "r3+lb" {
                let detail = match norm_l {
                    "vi" => format!(
                        "Tổ hợp '{display}' trùng thao tác giữ LB (Vòng phím tắt) + nhấn R3/RS (Quay lại) trong Genshin. Khuyên đổi sang L3 + RB."
                    ),
                    "ja" => format!(
                        "同時押し '{display}' はゲーム内のショートカットホイール（LB長押し + R3/RS）と競合します。L3 + RB への変更を推奨します。"
                    ),
                    "ru" => format!(
                        "Комбинация '{display}' конфликтует с колесом быстрого доступа в Genshin (удержание LB + R3/RS). Лучше использовать L3 + RB."
                    ),
                    "zh-hans" => format!("组合键“{display}”与原神的快捷轮盘（按住 LB + 按 R3/RS 返回）冲突。建议改用 L3 + RB。"),
                    _ => format!(
                        "Chord '{display}' conflicts with Genshin's Shortcut Wheel (hold LB + press R3/RS Return). Prefer L3 + RB."
                    ),
                };
                conflicts.push(json!({
                    "severity": "warning",
                    "source": "genshin_controller_chord",
                    "detail": detail,
                }));
            } else if !has_safe_anchor {
                let detail = match norm_l {
                    "vi" => "Tổ hợp không có R3/L3 làm modifier có thể vừa kích hoạt hành động trong game.",
                    "ja" => "R3/L3 を修飾ボタンにしない同時押しは、押下時にゲーム内の動作も反応する場合があります。",
                    "ru" => "Комбинация без R3/L3 в качестве модификатора может одновременно срабатывать в игре.",
                    "zh-hans" => "不含 R3/L3 修饰键的组合键，按下时可能同时触发游戏内操作。",
                    _ => "Chord without an R3/L3 modifier may also trigger in-game actions while pressed.",
                };
                conflicts.push(json!({
                    "severity": "info",
                    "source": "genshin_controller_chord",
                    "detail": detail,
                }));
            }

            let ok = conflicts.iter().all(|c| {
                let sev = c.get("severity").and_then(|v| v.as_str()).unwrap_or("info");
                sev == "info"
            });

            let suggestions: Vec<Value> = if !ok {
                SAFE_GAMEPAD_SUGGESTION_POOL
                    .iter()
                    .filter(|cand| !used_combos.contains(**cand))
                    .take(3)
                    .map(|cand| {
                        json!({
                            "combo": *cand,
                            "display": format_gamepad_combo_display(cand, glyph_style),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };

            actions_out.insert(
                action.to_string(),
                json!({
                    "combo": canon,
                    "display": display,
                    "ok": ok,
                    "conflicts": conflicts,
                    "suggestions": suggestions,
                }),
            );
        }

        json!({
            "ok": true,
            "actions": actions_out,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_win32_hc_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_isolated_advisor(
        dir: &Path,
        taken: &[&str],
        procs: &[&str],
    ) -> (HotkeyConflictAdvisor, PathBuf, PathBuf) {
        let share_path = dir.join("ShareSettings.json");
        let backup_path = dir.join("external_hotkey_backups.json");

        let share_payload = json!({
            "settings": {
                "unrelated_flag": true,
                "shortcuts": {
                    "OpenIGO": [18, 90],
                    "Screenshot": [18, 120]
                }
            },
            "other_root_key": "keep_me"
        });
        write_json_atomic(&share_path, &share_payload).expect("write ShareSettings.json");

        let adapter = NvidiaOverlayAdapter::with_paths(&share_path, &backup_path, false);
        let taken_set: HashSet<String> = taken.iter().map(|s| normalize_hotkey(s)).collect();
        let proc_set: HashSet<String> = procs.iter().map(|s| s.to_ascii_lowercase()).collect();

        let advisor = HotkeyConflictAdvisor::with_dependencies(
            adapter,
            Arc::new(move |hk| taken_set.contains(&normalize_hotkey(hk))),
            Arc::new(move || proc_set.clone()),
        );
        (advisor, share_path, backup_path)
    }

    #[test]
    fn tables_normalization_and_vk_roundtrips_match_python() {
        assert_eq!(MODIFIER_VKS.len(), 11);
        assert_eq!(MOUSE_BUTTON_MAP.len(), 21);
        assert_eq!(GENSHIN_ALWAYS_TRIGGERED_KEYS.len(), 23);
        assert_eq!(GENSHIN_COMBAT_KEYS.len(), 13);
        assert_eq!(SAFE_SUGGESTION_POOL.len(), 22);
        assert_eq!(NVIDIA_SHORTCUT_META.len(), 13);
        assert_eq!(KNOWN_OVERLAY_DEFAULTS.len(), 5);

        assert_eq!(
            hotkey_to_vk_sequence("alt+shift+p"),
            Some(vec![VK_MENU, VK_SHIFT, 80])
        );
        assert_eq!(vk_sequence_to_hotkey(&[18, 16, 80]), "alt+shift+p");
        assert_eq!(normalize_hotkey("Shift+Alt+Ctrl+K"), "ctrl+alt+shift+k");

        // Mouse "right" vs keyboard "arrowright" disambiguation
        assert!(is_mouse_hotkey("alt+right"));
        assert_eq!(hotkey_to_vk_sequence("alt+right"), None);
        assert!(!is_mouse_hotkey("alt+arrowright"));
        assert_eq!(
            hotkey_to_vk_sequence("alt+arrowright"),
            Some(vec![VK_MENU, 0x27])
        );
        assert_eq!(vk_sequence_to_hotkey(&[18, 0x27]), "alt+arrowright");

        // hotkey_conflicts format_display_name differs intentionally from gh_core::protocol
        assert_eq!(format_display_name("alt+k"), "Alt + K");
        assert_eq!(format_display_name("mouse4"), "Mouse 4");
        assert_eq!(format_display_name("middle"), "Middle");
        assert_eq!(format_display_name("right"), "Right");
        assert_eq!(format_display_name("space"), "Space");

        // Leading-zero & malformed F-keys rejected
        assert_eq!(key_to_vk("f1"), Some(0x70));
        assert_eq!(key_to_vk("f24"), Some(0x87));
        assert_eq!(key_to_vk("f01"), None);
        assert_eq!(key_to_vk("f+1"), None);
        assert_eq!(key_to_vk("f0"), None);
        assert_eq!(key_to_vk("f25"), None);
    }

    #[test]
    fn advisor_layers_nvidia_remap_and_restore_work_isolated() {
        let dir = make_temp_dir("advisor");
        let (advisor, share_path, _backup_path) =
            make_isolated_advisor(&dir, &["ctrl+shift+f1"], &["nvidia overlay.exe"]);

        let mut bindings = BTreeMap::new();
        bindings.insert("switch".to_owned(), "alt+q".to_owned());
        bindings.insert("nav_mark".to_owned(), "alt+k".to_owned());
        bindings.insert("nav_undo".to_owned(), "alt+shift+k".to_owned());

        // Safe defaults
        let batch = advisor.analyze_all(&bindings, "en", false);
        assert_eq!(batch["ok"], true);
        assert_eq!(batch["nvidia_detected"], true);
        assert_eq!(batch["actions"]["nav_mark"]["ok"], true);
        assert_eq!(batch["actions"]["nav_mark"]["severity"], "ok");

        // Genshin always-triggered key with suppress_enabled=false vs true
        let g_warn = advisor.analyze_hotkey("alt+g", Some("nav_mark"), Some(&bindings), "en", false);
        assert_eq!(g_warn["ok"], false);
        assert_eq!(g_warn["severity"], "warn");
        assert_eq!(g_warn["conflicts"][0]["kind"], "genshin");

        let g_info = advisor.analyze_hotkey("alt+shift+g", Some("nav_mark"), Some(&bindings), "en", true);
        assert_eq!(g_info["ok"], true);
        assert_eq!(g_info["severity"], "info");
        assert_eq!(g_info["conflicts"][0]["kind"], "genshin");
        assert_eq!(g_info["conflicts"][0]["suppressed"], true);
        assert_eq!(g_info["suggestions"].as_array().expect("arr").len(), 0);

        // Internal duplicate
        let dup = advisor.analyze_hotkey("alt+k", Some("switch"), Some(&bindings), "en", false);
        assert_eq!(dup["severity"], "error");
        assert_eq!(dup["conflicts"][0]["kind"], "internal");
        assert_eq!(dup["conflicts"][0]["shortcut_id"], "nav_mark");

        // Live global probe (ctrl+shift+f1 hits both Genshin F1 and external_live)
        let live = advisor.analyze_hotkey("ctrl+shift+f1", Some("switch"), Some(&bindings), "en", false);
        assert_eq!(live["severity"], "error");
        let live_conflicts = live["conflicts"].as_array().expect("live conflicts");
        assert!(live_conflicts.iter().any(|c| {
            c["kind"] == "external_live" && c["app_name"] == "NVIDIA Overlay / Windows"
        }));

        // NVIDIA config conflict on alt+z (alongside Genshin Z Gadget)
        let nv = advisor.analyze_hotkey("alt+z", Some("nav_mark"), Some(&bindings), "en", false);
        assert_eq!(nv["severity"], "error");
        let nv_ext = nv["conflicts"]
            .as_array()
            .expect("nv conflicts")
            .iter()
            .find(|c| c["kind"] == "external_config")
            .expect("external_config conflict for OpenIGO");
        assert_eq!(nv_ext["can_remap"], true);
        assert_eq!(nv_ext["shortcut_id"], "OpenIGO");

        // Collision guards on remap
        assert_eq!(
            advisor.remap_external_hotkey("nvidia_overlay", "OpenIGO", "alt+k", Some(&bindings), "en")["ok"],
            false
        );
        assert_eq!(
            advisor.remap_external_hotkey("nvidia_overlay", "OpenIGO", "alt+f9", Some(&bindings), "en")["ok"],
            false
        );
        assert_eq!(
            advisor.remap_external_hotkey("nvidia_overlay", "OpenIGO", "ctrl+shift+f1", Some(&bindings), "en")["ok"],
            false
        );

        // Valid remap writes [18, 16, 80], preserves unrelated keys, records 1 backup
        let remapped =
            advisor.remap_external_hotkey("nvidia_overlay", "OpenIGO", "alt+shift+p", Some(&bindings), "en");
        assert_eq!(remapped["ok"], true);
        assert_eq!(remapped["new_hotkey"], "alt+shift+p");
        assert_eq!(remapped["original_hotkey"], "alt+z");
        assert_eq!(remapped["active_backups"].as_array().expect("backups").len(), 1);

        let disk_json: Value =
            serde_json::from_str(&std::fs::read_to_string(&share_path).expect("read share"))
                .expect("parse share");
        assert_eq!(disk_json["other_root_key"], "keep_me");
        assert_eq!(disk_json["settings"]["unrelated_flag"], true);
        assert_eq!(disk_json["settings"]["shortcuts"]["OpenIGO"], json!([18, 16, 80]));

        // alt+z no longer has NVIDIA external_config conflict (and is ok:true with suppression enabled)
        let after_remap =
            advisor.analyze_hotkey("alt+z", Some("nav_mark"), Some(&bindings), "en", true);
        assert_eq!(after_remap["ok"], true);
        assert!(
            !after_remap["conflicts"]
                .as_array()
                .expect("conflicts")
                .iter()
                .any(|c| c["kind"] == "external_config")
        );

        // 1-click restore brings back [18, 90] and clears backup
        let restored = advisor.restore_external_hotkey("nvidia_overlay", "OpenIGO");
        assert_eq!(restored["ok"], true);
        assert_eq!(restored["restored_hotkey"], "alt+z");
        assert_eq!(advisor.nvidia.list_backups().len(), 0);
        let disk_after: Value =
            serde_json::from_str(&std::fs::read_to_string(&share_path).expect("read share"))
                .expect("parse share");
        assert_eq!(disk_after["settings"]["shortcuts"]["OpenIGO"], json!([18, 90]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn known_overlays_nav_undo_suggestions_and_trait_contract() {
        let dir = make_temp_dir("trait_overlay");
        let (advisor, _, _) = make_isolated_advisor(
            &dir,
            &["alt+r", "shift+`", "shift+tab"],
            &["amddow.exe", "discord.exe", "steam.exe"],
        );

        let amd = advisor.analyze_hotkey("alt+r", None, None, "en", false);
        assert_eq!(amd["conflicts"][0]["app_id"], "amd_adrenalin");
        let discord = advisor.analyze_hotkey("shift+`", None, None, "en", false);
        assert_eq!(discord["conflicts"][0]["app_id"], "discord");
        let steam = advisor.analyze_hotkey("shift+tab", None, None, "en", false);
        assert!(
            steam["conflicts"]
                .as_array()
                .expect("steam conflicts")
                .iter()
                .any(|c| c["app_id"] == "steam")
        );

        // nav_undo suggestions avoid Shift (Sprint) and Ctrl (Walk) in Genshin
        let undo_sugg = advisor.suggest_safe_hotkeys(Some("nav_undo"), None, 3, None);
        assert_eq!(undo_sugg.len(), 3);
        for item in &undo_sugg {
            let hk = item["hotkey"].as_str().expect("hotkey");
            assert!(
                !hk.contains("shift") && !hk.contains("ctrl"),
                "nav_undo suggestion should prefer Shift/Ctrl-free left-hand keys: {hk}"
            );
        }

        // ConflictAdvisor trait single & batch & remap & restore
        let trait_obj: &dyn ConflictAdvisor = &advisor;
        let single_res = trait_obj
            .check_conflicts(&json!({
                "hotkey": "alt+z",
                "action": "nav_mark",
                "bindings": { "nav_mark": "alt+k" },
                "lang": "en",
                "suppress_enabled": false
            }))
            .expect("check single");
        assert_eq!(single_res["ok"], true);
        assert_eq!(single_res["single"]["severity"], "error");

        let batch_res = trait_obj
            .check_conflicts(&json!({
                "bindings": { "nav_mark": "alt+k" },
                "lang": "vi"
            }))
            .expect("check batch");
        assert_eq!(batch_res["ok"], true);
        assert!(batch_res["actions"]["nav_mark"].is_object());

        let remap_fail = trait_obj
            .remap_external(&json!({
                "app_id": "discord",
                "shortcut_id": "x",
                "new_hotkey": "alt+shift+p"
            }))
            .expect("unsupported app");
        assert_eq!(remap_fail["ok"], false);

        let remap_ok = trait_obj
            .remap_external(&json!({
                "app_id": "nvidia_overlay",
                "shortcut_id": "OpenIGO",
                "new_external_hotkey": "alt+shift+p",
                "claim_action": "nav_mark",
                "claim_hotkey": "alt+z",
                "bindings": { "nav_mark": "alt+k" }
            }))
            .expect("remap ok");
        assert_eq!(remap_ok["ok"], true);

        let restore_ok = trait_obj
            .restore_external(&json!({
                "app_id": "nvidia_overlay",
                "shortcut_id": "OpenIGO"
            }))
            .expect("restore ok");
        assert_eq!(restore_ok["ok"], true);

        let restore_missing = trait_obj
            .restore_external(&json!({
                "app_id": "nvidia_overlay",
                "shortcut_id": "OpenIGO"
            }))
            .expect("restore missing");
        assert_eq!(restore_missing["ok"], false);

        // Null or empty new_external_hotkey must fall back to new_hotkey (src/server.py:654)
        let remap_null = trait_obj
            .remap_external(&json!({
                "app_id": "nvidia_overlay",
                "shortcut_id": "OpenIGO",
                "new_external_hotkey": null,
                "new_hotkey": "alt+shift+p"
            }))
            .expect("remap null fallback");
        assert_eq!(remap_null["ok"], true);
        assert_eq!(remap_null["new_hotkey"], "alt+shift+p");

        let remap_empty = trait_obj
            .remap_external(&json!({
                "app_id": "nvidia_overlay",
                "shortcut_id": "OpenIGO",
                "new_external_hotkey": "",
                "new_hotkey": "ctrl+shift+f6"
            }))
            .expect("remap empty fallback");
        assert_eq!(remap_empty["ok"], true);
        assert_eq!(remap_empty["new_hotkey"], "ctrl+shift+f6");

        let _ = trait_obj.restore_external(&json!({
            "app_id": "nvidia_overlay",
            "shortcut_id": "OpenIGO"
        }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_process_snapshot_and_hotkey_probe_smoke() {
        let procs = get_running_process_names();
        assert!(!procs.is_empty(), "process snapshot should be non-empty");
        // Verify probe returns a deterministic bool without panicking
        let _ = probe_system_hotkey_registered("ctrl+alt+shift+f24");
    }

    /// Defaults rely on trigger-key suppression: with it on (the default) every default is clean
    /// apart from an info note on the Genshin menu keys it intercepts (F2 Co-op, F3 Wish); with
    /// it off those two are flagged. Other software holding a default key is still reported.
    #[test]
    fn default_hotkeys_are_clean_with_suppression_and_still_warn_about_other_software() {
        let tmp = std::env::temp_dir();
        let advisor = HotkeyConflictAdvisor::with_dependencies(
            NvidiaOverlayAdapter::with_paths(
                tmp.join("gh_test_radar_nv_share_nonexistent.xml"),
                tmp.join("gh_test_radar_nv_backup_nonexistent.json"),
                false,
            ),
            Arc::new(|_| false),
            Arc::new(HashSet::new),
        );
        let defaults = json!({
            "debug": "alt+f12",
            "switch": "alt+q",
            "nav_mark": "alt+f",
            "nav_undo": "alt+t",
            "nav_guide": "alt+h",
            "nav_guide_next": "alt+n",
            "nav_next": "alt+e",
            "nav_layout": "alt+f3",
            "nav_toggle": "alt+x",
            "nav_unlock": "alt+f2",
            "radar_toggle": "alt+`",
            "route_prev": "alt+f5",
            "route_next": "alt+f6",
            "route_stop": "alt+f7",
            "nav_detour": "alt+v",
            "nav_floor": "alt+b",
            "world_map_toggle": "alt+m"
        });
        let actions: Vec<String> = defaults.as_object().unwrap().keys().cloned().collect();
        let menu_keys = ["nav_layout", "nav_unlock", "route_prev", "route_next", "nav_detour", "nav_floor", "world_map_toggle"];

        let on = advisor
            .check_conflicts(&json!({"bindings": defaults, "lang": "vi", "suppress_enabled": true}))
            .expect("conflict check");
        for act in &actions {
            let res = &on["actions"][act];
            assert_eq!(res["ok"], true, "action={act} res={res}");
            let conflicts = res["conflicts"].as_array().unwrap();
            if menu_keys.contains(&act.as_str()) {
                assert_eq!(conflicts.len(), 1, "action={act} conflicts={conflicts:?}");
                assert_eq!(conflicts[0]["kind"], "genshin");
                assert_eq!(conflicts[0]["suppressed"], true);
                assert_eq!(res["severity"], "info");
            } else {
                assert!(conflicts.is_empty(), "action={act} conflicts={conflicts:?}");
            }
        }

        let off = advisor
            .check_conflicts(&json!({"bindings": defaults, "lang": "vi", "suppress_enabled": false}))
            .expect("conflict check");
        for act in &actions {
            let expect_ok = !menu_keys.contains(&act.as_str());
            assert_eq!(off["actions"][act]["ok"], expect_ok, "action={act}");
        }

        let alt_f4 = advisor.analyze_hotkey("alt+f4", Some("route_prev"), None, "vi", true);
        assert_eq!(alt_f4["ok"], false);
        assert_eq!(alt_f4["severity"], "error");
        let alt_f4_confs = alt_f4["conflicts"].as_array().unwrap();
        assert!(
            alt_f4_confs.iter().any(|c| c["kind"] == "windows_system"),
            "Alt+F4 must flag windows_system error even when suppress_enabled=true: {alt_f4}"
        );

        // NVIDIA overlay on its default Alt+F2 (Photo Mode): still reported, with suggestions.
        let nv = vec![NvidiaShortcut {
            app_id: "nvidia_overlay".to_owned(),
            app_name: "NVIDIA Overlay".to_owned(),
            shortcut_id: "OpenAnsel".to_owned(),
            reg_prefix: "AnselUIHKey".to_owned(),
            hotkey: "alt+f2".to_owned(),
            display_name: "Alt + F2".to_owned(),
            vks: vec![0x12, 0x71],
            desc_vi: "Chế độ ảnh Ansel".to_owned(),
            desc_en: "NVIDIA Photo Mode".to_owned(),
            desc_ja: "フォトモード (Ansel)".to_owned(),
            desc_ru: "Фоторежим Ansel (NVIDIA)".to_owned(),
            desc_zh: "照片模式 (Ansel)".to_owned(),
        }];
        let procs = HashSet::new();
        let res = advisor.analyze_hotkey_with(
            "alt+f2",
            AnalyzeOptions {
                action: Some("nav_unlock"),
                current_bindings: None,
                lang: "vi",
                nv_shortcuts: Some(&nv),
                running_procs: Some(&procs),
                suppress_enabled: true,
            },
        );
        assert_eq!(res["ok"], false, "res={res}");
        assert!(
            res["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["kind"] == "external_config" && c["shortcut_id"] == "OpenAnsel"),
            "res={res}"
        );
        assert!(!res["suggestions"].as_array().unwrap().is_empty(), "res={res}");

        // Any other program that registered the key system-wide is reported too.
        let taken_by_other_app = HotkeyConflictAdvisor::with_dependencies(
            NvidiaOverlayAdapter::with_paths(
                tmp.join("gh_test_radar_nv_share_nonexistent.xml"),
                tmp.join("gh_test_radar_nv_backup_nonexistent.json"),
                false,
            ),
            Arc::new(|hk| normalize_hotkey(hk) == "alt+f3"),
            Arc::new(HashSet::new),
        );
        let res = taken_by_other_app
            .analyze_hotkey("alt+f3", Some("nav_layout"), None, "vi", true);
        assert_eq!(res["ok"], false, "res={res}");
        assert!(
            res["conflicts"].as_array().unwrap().iter().any(|c| c["kind"] == "external_live"),
            "res={res}"
        );
    }

    #[test]
    fn gamepad_safe_preset_has_zero_conflicts_and_single_button_warns() {
        use gh_core::gamepad::{GamepadGlyphStyle, safe_default_gamepad_bindings};

        assert_eq!(GENSHIN_CONTROLLER_BUTTONS.len(), 16);

        let safe = safe_default_gamepad_bindings();
        let res = HotkeyConflictAdvisor::analyze_gamepad_bindings(
            &safe,
            "vi",
            GamepadGlyphStyle::PlayStation,
        );
        for act in safe.keys() {
            assert_eq!(res["actions"][act]["ok"], true, "action={act}");
            assert_eq!(res["actions"][act]["conflicts"].as_array().unwrap().len(), 0);
        }

        let mut risky = safe;
        risky.insert("nav_mark".to_string(), "dpad_up".to_string());
        risky.insert("nav_undo".to_string(), "r3+dpad_down".to_string());
        risky.insert("nav_next".to_string(), "r3+dpad_down".to_string());
        risky.insert("radar_toggle".to_string(), "r3+lb".to_string());
        let res2 = HotkeyConflictAdvisor::analyze_gamepad_bindings(
            &risky,
            "en",
            GamepadGlyphStyle::Xbox,
        );
        assert_eq!(res2["actions"]["nav_mark"]["ok"], false);
        assert_eq!(
            res2["actions"]["nav_mark"]["conflicts"][0]["source"],
            "genshin_controller"
        );
        assert!(
            !res2["actions"]["nav_mark"]["suggestions"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(res2["actions"]["nav_undo"]["ok"], false);
        assert_eq!(
            res2["actions"]["nav_undo"]["conflicts"][0]["source"],
            "duplicate_action"
        );
        assert_eq!(res2["actions"]["radar_toggle"]["ok"], false);
        assert_eq!(
            res2["actions"]["radar_toggle"]["conflicts"][0]["source"],
            "genshin_controller_chord"
        );
        assert_eq!(
            res2["actions"]["radar_toggle"]["conflicts"][0]["severity"],
            "warning"
        );
        let radar_suggestions = res2["actions"]["radar_toggle"]["suggestions"]
            .as_array()
            .unwrap();
        assert!(
            !radar_suggestions.iter().any(|s| s["combo"] == "r3+lb"),
            "r3+lb must not appear in suggestions"
        );
    }

    #[test]
    fn japanese_conflicts_and_jis_ime_advisory_stay_non_blocking() {
        let tmp = std::env::temp_dir();
        let advisor = HotkeyConflictAdvisor::with_dependencies(
            NvidiaOverlayAdapter::with_paths(
                tmp.join("gh_test_ja_nv_share_nonexistent.xml"),
                tmp.join("gh_test_ja_nv_backup_nonexistent.json"),
                false,
            ),
            Arc::new(|_| false),
            Arc::new(HashSet::new),
        );

        let radar = advisor.analyze_hotkey("alt+`", Some("radar_toggle"), None, "ja", true);
        assert_eq!(radar["ok"], true);
        assert_eq!(radar["severity"], "info");
        let radar_conflicts = radar["conflicts"].as_array().unwrap();
        assert_eq!(radar_conflicts.len(), 1);
        assert_eq!(radar_conflicts[0]["kind"], "jis_ime");
        assert!(
            radar_conflicts[0]["message"]
                .as_str()
                .unwrap()
                .contains("半角/全角")
        );

        let f3 = advisor.analyze_hotkey("alt+f3", Some("nav_layout"), None, "ja", true);
        assert_eq!(f3["ok"], true);
        assert_eq!(f3["severity"], "info");
        assert!(f3["conflicts"][0]["message"].as_str().unwrap().contains("祈願"));

        let jis_on_en = advisor
            .detect_genshin_conflict_with_jis("alt+`", "en", true, true)
            .expect("jis advisory for explicit jis hint");
        assert_eq!(jis_on_en["kind"], "jis_ime");
        assert_eq!(jis_on_en["severity"], "info");

        let ru_f3 = advisor.analyze_hotkey("alt+f3", Some("nav_layout"), None, "ru", true);
        assert_eq!(ru_f3["ok"], true);
        assert_eq!(ru_f3["severity"], "info");
        let ru_msg = ru_f3["conflicts"][0]["message"].as_str().unwrap();
        assert!(ru_msg.contains("Молитвы"), "expected Russian message, got {ru_msg}");
        assert!(!ru_msg.contains("Cầu Nguyện") && !ru_msg.contains("chặn phím"), "must not fall back to vi: {ru_msg}");

        let ru_f4 = advisor.analyze_hotkey("alt+f4", Some("route_prev"), None, "ru-RU", true);
        assert_eq!(ru_f4["ok"], false);
        assert!(
            ru_f4["conflicts"].as_array().unwrap().iter().any(|c| {
                c["kind"] == "windows_system"
                    && c["message"].as_str().unwrap_or("").contains("Windows")
                    && c["message"].as_str().unwrap_or("").contains("закрытия")
            }),
            "ru_f4={ru_f4}"
        );

        let mut gp_risky = BTreeMap::new();
        gp_risky.insert("nav_mark".to_owned(), "dpad_up".to_owned());
        let gp_ru = HotkeyConflictAdvisor::analyze_gamepad_bindings(
            &gp_risky,
            "ru",
            gh_core::gamepad::GamepadGlyphStyle::Xbox,
        );
        assert_eq!(gp_ru["actions"]["nav_mark"]["ok"], false);
        assert!(
            gp_ru["actions"]["nav_mark"]["conflicts"][0]["detail"]
                .as_str()
                .unwrap()
                .contains("Персонаж 1"),
            "gp_ru={gp_ru}"
        );
    }

    #[test]
    fn nvidia_adapter_rejects_oversized_share_and_backup_json() {
        let tmp = std::env::temp_dir().join(format!(
            "gh_hk_conf_oversized_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let share_path = tmp.join("ShareSettings.json");
        let backup_path = tmp.join("backups.json");

        // > 4 MiB JSON must be ignored cleanly rather than read unbounded into RAM.
        let mut big = String::from(r#"{"settings":{"shortcuts":{"ToggleHUD":[]}},"pad":""#);
        big.push_str(&"a".repeat(MAX_SHARE_OR_BACKUP_JSON_BYTES + 128));
        big.push_str(r#""}"#);
        std::fs::write(&share_path, big.as_bytes()).unwrap();
        std::fs::write(&backup_path, big.as_bytes()).unwrap();

        let adapter = NvidiaOverlayAdapter::with_paths(&share_path, &backup_path, false);
        assert!(adapter.read_share_json().is_none());
        assert!(adapter.list_backups().is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
