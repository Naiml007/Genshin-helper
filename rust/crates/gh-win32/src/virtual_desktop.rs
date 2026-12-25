//! Test-only stand-in for the user's desktop, used by `gh-sim play-host` to run the whole app
//! against a recorded game without a real game window, real key presses or focus changes.
//!
//! The `virtual-desktop` Cargo feature is enabled only by `gh-sim`. Without it (every shipped
//! build) [`active`] is a constant `None`, so the branches that ask for it compile to nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

/// Handles no real window can have, so an unguarded Win32 call on them fails harmlessly.
pub const VIRTUAL_GAME_HWND: isize = 0x7FFF_FFF1;
pub const VIRTUAL_BROWSER_HWND: isize = 0x7FFF_FFF2;
pub const VIRTUAL_OTHER_HWND: isize = 0x7FFF_FFF3;

/// `scripts/audit_release.py` refuses to ship a program that contains this text.
#[cfg(feature = "virtual-desktop")]
const TEST_BUILD_MARKER: &str = "GH_VIRTUAL_DESKTOP_TEST_BUILD";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualFocus {
    Game,
    MapBrowser,
    OtherApp,
}

/// Something the user would notice happening on the desktop.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopEvent {
    Focus(VirtualFocus),
    Sound { kind: String, volume: i32 },
    SurfaceShown { name: String },
    SurfaceHidden { name: String },
    /// A URL, folder or program the app asked Windows to open.
    Opened(String),
}

/// Last picture an overlay window presented, in game-screen coordinates (premultiplied BGRA8).
#[derive(Clone)]
pub struct Surface {
    pub name: String,
    pub visible: bool,
    pub alpha: u8,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Arc<Vec<u8>>,
    pub presents: u64,
}

struct State {
    screen: (i32, i32),
    monitors: usize,
    game_open: bool,
    game_minimized: bool,
    game_covered: bool,
    browser_open: bool,
    focus: VirtualFocus,
    cursor: Option<(i32, i32)>,
    keys_down: BTreeSet<i32>,
    surfaces: BTreeMap<isize, Surface>,
}

pub struct VirtualDesktop {
    state: Mutex<State>,
    events: Mutex<Sender<DesktopEvent>>,
}

#[cfg(feature = "virtual-desktop")]
static ACTIVE: std::sync::OnceLock<VirtualDesktop> = std::sync::OnceLock::new();

#[inline]
pub fn active() -> Option<&'static VirtualDesktop> {
    #[cfg(feature = "virtual-desktop")]
    {
        ACTIVE.get()
    }
    #[cfg(not(feature = "virtual-desktop"))]
    {
        None
    }
}

/// Replaces the real desktop for the rest of the process. Must run before the app starts.
#[cfg(feature = "virtual-desktop")]
pub fn install(screen: (i32, i32), events: Sender<DesktopEvent>) -> &'static VirtualDesktop {
    std::hint::black_box(TEST_BUILD_MARKER);
    ACTIVE.get_or_init(|| VirtualDesktop {
        state: Mutex::new(State {
            screen,
            monitors: 1,
            game_open: true,
            game_minimized: false,
            game_covered: false,
            browser_open: true,
            focus: VirtualFocus::Game,
            cursor: None,
            keys_down: BTreeSet::new(),
            surfaces: BTreeMap::new(),
        }),
        events: Mutex::new(events),
    })
}

impl VirtualDesktop {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, ev: DesktopEvent) {
        let _ = self.events.lock().unwrap_or_else(|e| e.into_inner()).send(ev);
    }

    // ---- what the driver changes ----

    pub fn set_game(&self, open: bool, minimized: bool) {
        let mut s = self.lock();
        s.game_open = open;
        s.game_minimized = minimized;
    }

    /// `covered`: another window hides the game, as on a single monitor.
    pub fn set_game_covered(&self, covered: bool) {
        self.lock().game_covered = covered;
    }

    pub fn set_browser_open(&self, open: bool) {
        self.lock().browser_open = open;
    }

    pub fn set_monitors(&self, monitors: usize) {
        self.lock().monitors = monitors.max(1);
    }

    pub fn set_cursor(&self, pos: Option<(i32, i32)>) {
        self.lock().cursor = pos;
    }

    pub fn set_focus(&self, focus: VirtualFocus) {
        {
            let mut s = self.lock();
            if s.focus == focus {
                return;
            }
            s.focus = focus;
        }
        self.emit(DesktopEvent::Focus(focus));
    }

    pub fn set_key(&self, vk: i32, down: bool) {
        let mut s = self.lock();
        if down {
            s.keys_down.insert(vk);
        } else {
            s.keys_down.remove(&vk);
        }
    }

    pub fn surfaces(&self) -> Vec<(isize, Surface)> {
        self.lock().surfaces.iter().map(|(h, s)| (*h, s.clone())).collect()
    }

    // ---- what the app asks ----

    pub fn screen(&self) -> (i32, i32) {
        self.lock().screen
    }

    pub fn monitors(&self) -> usize {
        self.lock().monitors
    }

    pub fn cursor(&self) -> Option<(i32, i32)> {
        self.lock().cursor
    }

    /// Cursor position inside an overlay window, `None` while the game hides the cursor.
    pub fn cursor_in_surface(&self, hwnd: isize) -> Option<(i32, i32)> {
        let s = self.lock();
        let (x, y) = s.cursor?;
        let surf = s.surfaces.get(&hwnd)?;
        Some((x - surf.x, y - surf.y))
    }

    pub fn is_cursor_over_surface(&self, hwnd: isize) -> bool {
        let Some((x, y)) = self.cursor_in_surface(hwnd) else {
            return false;
        };
        let s = self.lock();
        s.surfaces
            .get(&hwnd)
            .is_some_and(|f| x >= 0 && y >= 0 && x < f.width && y < f.height)
    }

    pub fn is_key_down(&self, vk: i32) -> bool {
        self.lock().keys_down.contains(&vk)
    }

    pub fn game_window(&self) -> Option<(isize, i32, i32, i32, i32)> {
        let s = self.lock();
        (s.game_open && !s.game_minimized).then_some((VIRTUAL_GAME_HWND, 0, 0, s.screen.0, s.screen.1))
    }

    pub fn game_window_any_state(&self) -> Option<isize> {
        self.lock().game_open.then_some(VIRTUAL_GAME_HWND)
    }

    pub fn browser_window(&self) -> Option<isize> {
        self.lock().browser_open.then_some(VIRTUAL_BROWSER_HWND)
    }

    pub fn foreground(&self) -> isize {
        match self.lock().focus {
            VirtualFocus::Game => VIRTUAL_GAME_HWND,
            VirtualFocus::MapBrowser => VIRTUAL_BROWSER_HWND,
            VirtualFocus::OtherApp => VIRTUAL_OTHER_HWND,
        }
    }

    pub fn game_visible(&self) -> bool {
        let s = self.lock();
        s.game_open && !s.game_minimized && (s.focus == VirtualFocus::Game || !s.game_covered)
    }

    pub fn focus_window(&self, hwnd: isize) -> bool {
        let focus = match hwnd {
            VIRTUAL_GAME_HWND => VirtualFocus::Game,
            VIRTUAL_BROWSER_HWND => VirtualFocus::MapBrowser,
            _ => return false,
        };
        if focus == VirtualFocus::Game {
            self.lock().game_minimized = false;
        }
        self.set_focus(focus);
        true
    }

    pub fn on_sound(&self, kind: &str, volume: i32) {
        self.emit(DesktopEvent::Sound {
            kind: kind.to_owned(),
            volume,
        });
    }

    pub fn on_open(&self, target: &str) {
        self.emit(DesktopEvent::Opened(target.to_owned()));
    }

    /// Records one overlay present; `pos` is `None` when the window stays where it is.
    #[allow(clippy::too_many_arguments)]
    pub fn on_present(
        &self,
        hwnd: isize,
        name: &str,
        pos: Option<(i32, i32)>,
        size: (i32, i32),
        alpha: u8,
        shown: bool,
        bgra: Vec<u8>,
    ) {
        let became_visible = {
            let mut s = self.lock();
            let surf = s.surfaces.entry(hwnd).or_insert_with(|| Surface {
                name: name.to_owned(),
                visible: false,
                alpha: 0,
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                bgra: Arc::new(Vec::new()),
                presents: 0,
            });
            if let Some((x, y)) = pos {
                surf.x = x;
                surf.y = y;
            }
            (surf.width, surf.height) = size;
            surf.alpha = alpha;
            surf.bgra = Arc::new(bgra);
            surf.presents += 1;
            let became = shown && !surf.visible;
            surf.visible |= shown;
            became
        };
        if became_visible {
            self.emit(DesktopEvent::SurfaceShown { name: name.to_owned() });
        }
    }

    pub fn on_hide(&self, hwnd: isize) {
        let hidden = {
            let mut s = self.lock();
            s.surfaces.get_mut(&hwnd).and_then(|surf| {
                std::mem::replace(&mut surf.visible, false).then(|| surf.name.clone())
            })
        };
        if let Some(name) = hidden {
            self.emit(DesktopEvent::SurfaceHidden { name });
        }
    }
}
