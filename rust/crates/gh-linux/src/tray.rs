//! System tray icon as a StatusNotifierItem (shown by waybar, KDE, GNOME with the AppIndicator
//! extension, ...). Same icons, tooltips and menu labels as the Windows tray, minus the
//! borderless launcher and app updates, which do not exist on Linux.
//!
//! The tray runs on its own thread with a small tokio runtime; setters only queue updates, so
//! they are safe to call from any thread or async context.

use gh_core::i18n::t_lang;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayState {
    Connected,
    Idle,
    Paused,
    Offline,
}

impl TrayState {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "connected" => Self::Connected,
            "paused" => Self::Paused,
            "offline" => Self::Offline,
            _ => Self::Idle,
        }
    }

    const fn tooltip_key(self) -> &'static str {
        match self {
            Self::Connected => "tray.tooltip.connected",
            Self::Idle => "tray.tooltip.idle",
            Self::Paused => "tray.tooltip.paused",
            Self::Offline => "tray.tooltip.offline",
        }
    }

    fn icon(self) -> ksni::Icon {
        static ICONS: LazyLock<[ksni::Icon; 4]> = LazyLock::new(|| {
            [
                decode_ico(include_bytes!("../../../../assets/icons/tray_connected.ico")),
                decode_ico(include_bytes!("../../../../assets/icons/tray_default.ico")),
                decode_ico(include_bytes!("../../../../assets/icons/tray_paused.ico")),
                decode_ico(include_bytes!("../../../../assets/icons/tray_disconnected.ico")),
            ]
        });
        ICONS[self as usize].clone()
    }
}

/// Largest frame of an `.ico` as the ARGB32 (network byte order) pixmap SNI expects.
fn decode_ico(bytes: &[u8]) -> ksni::Icon {
    let Ok(img) = image::load_from_memory_with_format(bytes, image::ImageFormat::Ico) else {
        return ksni::Icon { width: 0, height: 0, data: Vec::new() };
    };
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut data = rgba.into_raw();
    for px in data.as_chunks_mut::<4>().0 {
        px.rotate_right(1);
    }
    ksni::Icon { width: width as i32, height: height as i32, data }
}

pub type TrayCallback = Arc<dyn Fn() + Send + Sync>;
pub type TrayLangCallback = Arc<dyn Fn(&'static str) + Send + Sync>;

/// Language submenu entries, in the Windows tray's order.
const LANGUAGES: [(&str, &str); 5] = [
    ("vi", "tray.menu.language_vi"),
    ("en", "tray.menu.language_en"),
    ("ja", "tray.menu.language_ja"),
    ("ru", "tray.menu.language_ru"),
    ("zh-hans", "tray.menu.language_zh_hans"),
];

#[derive(Default, Clone)]
pub struct TrayCallbacks {
    pub on_toggle_engine: Option<TrayCallback>,
    pub on_open_map: Option<TrayCallback>,
    pub on_toggle_mini_hud: Option<TrayCallback>,
    pub on_toggle_radar: Option<TrayCallback>,
    pub on_set_language: Option<TrayLangCallback>,
    pub on_open_diagnostics: Option<TrayCallback>,
    pub on_open_config_dir: Option<TrayCallback>,
    pub on_quit: Option<TrayCallback>,
    pub on_launch_borderless: Option<TrayCallback>,
    pub on_open_support: Option<TrayCallback>,
    pub on_check_update: Option<TrayCallback>,
    pub on_stop_session_rec: Option<TrayCallback>,
}

/// Runs a menu callback on its own thread, like the Windows tray (some block, e.g. stopping a recording).
fn dispatch(cb: Option<&TrayCallback>) {
    if let Some(func) = cb.cloned() {
        let _ = std::thread::Builder::new()
            .name("GH_TrayCallback".to_owned())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| func()));
            });
    }
}

struct GhTray {
    callbacks: TrayCallbacks,
    state: TrayState,
    engine_active: bool,
    lang: Option<String>,
    session_rec: bool,
    mini_hud: bool,
    radar: bool,
}

impl GhTray {
    fn t(&self, key: &str) -> String {
        t_lang(key, self.lang.as_deref(), &[])
    }

    fn item(&self, key: &str, pick: fn(&TrayCallbacks) -> Option<&TrayCallback>) -> ksni::MenuItem<Self> {
        ksni::menu::StandardItem {
            label: self.t(key),
            activate: Box::new(move |tray: &mut Self| dispatch(pick(&tray.callbacks))),
            ..Default::default()
        }
        .into()
    }

    fn check(&self, key: &str, checked: bool, pick: fn(&TrayCallbacks) -> Option<&TrayCallback>) -> ksni::MenuItem<Self> {
        ksni::menu::CheckmarkItem {
            label: self.t(key),
            checked,
            activate: Box::new(move |tray: &mut Self| dispatch(pick(&tray.callbacks))),
            ..Default::default()
        }
        .into()
    }

    fn language_menu(&self) -> ksni::MenuItem<Self> {
        let current = self.lang.as_deref().map(str::to_ascii_lowercase).unwrap_or_else(|| "en".to_owned());
        let selected = LANGUAGES.iter().position(|(code, _)| current.starts_with(code)).unwrap_or(1);
        let group = ksni::menu::RadioGroup {
            selected,
            select: Box::new(|tray: &mut Self, i| {
                if let (Some(cb), Some((code, _))) = (tray.callbacks.on_set_language.clone(), LANGUAGES.get(i)) {
                    let code: &'static str = code;
                    dispatch(Some(&(Arc::new(move || cb(code)) as TrayCallback)));
                }
            }),
            options: LANGUAGES
                .iter()
                .map(|(_, key)| ksni::menu::RadioItem { label: self.t(key), ..Default::default() })
                .collect(),
        };
        ksni::menu::SubMenu { label: self.t("tray.menu.language"), submenu: vec![group.into()], ..Default::default() }
            .into()
    }
}

impl ksni::Tray for GhTray {
    fn id(&self) -> String {
        "genshin-helper".into()
    }

    fn title(&self) -> String {
        "Genshin Helper".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.state.icon()]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.t(self.state.tooltip_key()), ..Default::default() }
    }

    /// Left click opens the web map (Windows: double-click).
    fn activate(&mut self, _x: i32, _y: i32) {
        dispatch(self.callbacks.on_open_map.as_ref());
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::MenuItem::Separator;
        let toggle = if self.engine_active { "tray.menu.pause" } else { "tray.menu.resume" };
        let header = if self.engine_active { "tray.menu.status_active" } else { "tray.menu.status_standby" };
        let mut items = vec![
            ksni::menu::StandardItem {
                label: t_lang(header, self.lang.as_deref(), &[("version", env!("CARGO_PKG_VERSION"))]),
                enabled: false,
                ..Default::default()
            }
            .into(),
            Separator,
            self.item(toggle, |c| c.on_toggle_engine.as_ref()),
            self.item("tray.menu.open_map", |c| c.on_open_map.as_ref()),
            Separator,
            self.check("tray.menu.mini_hud", self.mini_hud, |c| c.on_toggle_mini_hud.as_ref()),
            self.check("tray.menu.radar_map", self.radar, |c| c.on_toggle_radar.as_ref()),
            self.language_menu(),
            Separator,
            self.item("tray.menu.open_diag", |c| c.on_open_diagnostics.as_ref()),
            self.item("tray.menu.open_config", |c| c.on_open_config_dir.as_ref()),
            Separator,
            self.item("tray.menu.support", |c| c.on_open_support.as_ref()),
            Separator,
        ];
        if self.session_rec {
            items.push(self.item("tray.menu.stop_session_rec", |c| c.on_stop_session_rec.as_ref()));
        }
        items.push(self.item("tray.menu.quit", |c| c.on_quit.as_ref()));
        items
    }
}

type Update = Box<dyn FnOnce(&mut GhTray) + Send>;

enum Msg {
    Update(Update),
    Close,
}

pub struct SystemTrayApp {
    initial: Mutex<Option<GhTray>>,
    sender: Mutex<Option<UnboundedSender<Msg>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SystemTrayApp {
    pub fn new(callbacks: TrayCallbacks, initial_active: bool, lang: Option<String>) -> Self {
        let tray = GhTray {
            callbacks,
            state: if initial_active { TrayState::Idle } else { TrayState::Paused },
            engine_active: initial_active,
            lang,
            session_rec: false,
            mini_hud: false,
            radar: false,
        };
        Self { initial: Mutex::new(Some(tray)), sender: Mutex::new(None), thread: Mutex::new(None) }
    }

    /// Registers the icon with the desktop's tray; false if there is no tray (no D-Bus session
    /// or no StatusNotifierWatcher, e.g. no bar running).
    pub fn start(&self) -> bool {
        let Some(tray) = self.initial.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return self.sender.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        };
        let (tx, mut rx) = unbounded_channel::<Msg>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
        let thread = std::thread::Builder::new().name("GH_Tray".to_owned()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                let _ = ready_tx.send(false);
                return;
            };
            rt.block_on(async move {
                use ksni::TrayMethods;
                let handle = match tray.spawn().await {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!("[Tray] No system tray available: {e}");
                        let _ = ready_tx.send(false);
                        return;
                    }
                };
                let _ = ready_tx.send(true);
                while let Some(Msg::Update(f)) = rx.recv().await {
                    handle.update(f).await;
                }
                handle.shutdown().await;
            });
        });
        let started = thread.is_ok() && ready_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
        if started {
            *self.sender.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = thread.ok();
        }
        started
    }

    fn update(&self, f: impl FnOnce(&mut GhTray) + Send + 'static) {
        if let Some(tx) = self.sender.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(Msg::Update(Box::new(f)));
        } else if let Some(tray) = self.initial.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            f(tray);
        }
    }

    pub fn set_state(&self, state: TrayState, _tooltip: &str, engine_active: Option<bool>) {
        self.update(move |t| {
            t.state = state;
            if let Some(active) = engine_active {
                t.engine_active = active;
            }
        });
    }

    pub fn set_state_str(&self, state: &str, tooltip: &str, engine_active: Option<bool>) {
        self.set_state(TrayState::from_str_lossy(state), tooltip, engine_active);
    }

    /// UIPI (elevation mismatch) is a Windows concept; nothing to show on Linux.
    pub fn set_uipi_warning(&self, _mismatch: bool) {}
    pub fn set_available_update(&self, _version: Option<&str>) {}
    pub fn set_update_status(&self, _version: Option<&str>, _ready_to_restart: bool) {}
    pub fn set_update_progress(
        &self,
        _version: Option<&str>,
        _progress_pct: Option<u8>,
        _verifying: bool,
        _ready_to_restart: bool,
    ) {
    }

    pub fn set_overlay_toggles(&self, mini_hud: bool, radar: bool) {
        self.update(move |t| {
            t.mini_hud = mini_hud;
            t.radar = radar;
        });
    }

    pub fn set_session_recording(&self, active: bool) {
        self.update(move |t| t.session_rec = active);
    }

    pub fn set_language(&self, lang: Option<&str>) {
        let lang = lang.map(str::to_owned);
        self.update(move |t| t.lang = lang);
    }

    pub fn close(&self) {
        if let Some(tx) = self.sender.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(Msg::Close);
        }
        if let Some(handle) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // A stalled D-Bus must not hang shutdown: wait at most 1.5 s, then leave the thread.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                tracing::warn!("[Tray] tray thread did not stop within 1.5 s; detaching it");
            }
        }
    }
}

impl Drop for SystemTrayApp {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn icons_decode_and_menu_matches_engine_and_recording_state() {
        for state in [TrayState::Connected, TrayState::Idle, TrayState::Paused, TrayState::Offline] {
            let icon = state.icon();
            assert!(icon.width >= 16 && icon.data.len() == (icon.width * icon.height * 4) as usize);
        }
        let app = SystemTrayApp::new(TrayCallbacks::default(), true, Some("en".into()));
        app.set_session_recording(true);
        app.set_state_str("paused", "", Some(false));
        app.set_overlay_toggles(true, false);
        app.set_language(Some("ja"));
        let guard = app.initial.lock().unwrap();
        let tray = guard.as_ref().unwrap();
        assert_eq!(tray.state, TrayState::Paused);
        let menu = tray.menu();
        let checks: Vec<bool> = menu
            .iter()
            .filter_map(|m| match m {
                ksni::MenuItem::Checkmark(c) => Some(c.checked),
                _ => None,
            })
            .collect();
        assert_eq!(checks, [true, false], "Mini-HUD on, Radar off");
        let lang_selected = menu.iter().find_map(|m| match m {
            ksni::MenuItem::SubMenu(sm) => sm.submenu.iter().find_map(|i| match i {
                ksni::MenuItem::RadioGroup(g) => Some(g.selected),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(lang_selected, Some(2), "ja is the third language");
        drop(guard);
        app.set_language(Some("en"));
        let guard = app.initial.lock().unwrap();
        let tray = guard.as_ref().unwrap();
        let labels: Vec<String> = tray
            .menu()
            .into_iter()
            .filter_map(|m| match m {
                ksni::MenuItem::Standard(s) => Some(s.label),
                _ => None,
            })
            .collect();
        assert!(labels.first().is_some_and(|l| l.contains("Standby")), "status header first: {labels:?}");
        assert!(labels.iter().any(|l| l == "Resume Sync (Active)"));
        assert!(labels.iter().any(|l| l.contains("Stop Session Recording")));
        assert_eq!(labels.last().map(String::as_str), Some("Quit Genshin Helper"));
    }
}
