//! Lookout's two small windows, both on top of the others and shown without
//! taking the focus (the game keeps the keyboard):
//! - Mini Lookout, for the client and the champion select (quick switches,
//!   planned picks and bans, players). It can open by itself in champion
//!   select.
//! - The players overlay, shown over a game: both teams with rank and form.
//!
//! The shortcut (F7 by default) toggles the players overlay during a game
//! and Mini Lookout otherwise.
//!
//! Both are egui viewports drawn by `app::league::mini`, but their
//! visibility goes through Win32 on their HWND (found by title), like the
//! main window in `window`: during a game the main window is hidden and
//! stops painting, and a hidden egui viewport never shows itself again.
//! Showing a window repaints it, so the viewport wakes up on its own.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// A window controlled through Win32.
pub struct Panel {
    /// Window title (also how its HWND is found).
    pub title: &'static str,
    /// Win32 handle, 0 until found.
    hwnd: AtomicIsize,
    /// Shown automatically (hidden again when the phase ends).
    auto_shown: AtomicBool,
}

/// Mini Lookout.
pub static MINI: Panel = Panel::new("Lookout mini");
/// Players overlay of the game.
pub static PLAYERS: Panel = Panel::new("Lookout players");
/// Size of the players overlay, in points, before it is fitted to the screen.
pub const PLAYERS_SIZE: [f32; 2] = [1440.0, 652.0];

impl Panel {
    const fn new(title: &'static str) -> Self {
        Panel { title, hwnd: AtomicIsize::new(0), auto_shown: AtomicBool::new(false) }
    }

    /// HWND of the window, looked up by title the first time.
    fn hwnd(&self) -> Option<isize> {
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 && win::exists(h) {
            return Some(h);
        }
        let h = win::find(self.title)?;
        self.hwnd.store(h, Ordering::Relaxed);
        win::no_activate(h);
        crate::window::color_title_bar(h, crate::theme::is_dark());
        Some(h)
    }

    /// True when the window is on screen.
    pub fn visible(&self) -> bool {
        self.hwnd().is_some_and(win::visible)
    }

    /// Shows the window above the others, without taking the focus.
    pub fn show(&self) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            win::show(h);
        }
    }

    /// Shows the window centered on the screen of the window in front (the
    /// game), at `size` points or less to fit that screen.
    fn show_centered(&self, size: [f32; 2]) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            win::fit_on_foreground_screen(h, size);
            win::show(h);
        }
    }

    /// Hides the window.
    pub fn hide(&self) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            win::hide(h);
        }
    }
}

/// Mini Lookout is on (its viewport exists).
static MINI_ENABLED: AtomicBool = AtomicBool::new(false);
/// Show Mini Lookout by itself in champion select.
static AUTO_SHOW: AtomicBool = AtomicBool::new(false);
/// Last outer position of Mini Lookout, waiting to be saved.
static MOVED: Mutex<Option<[f32; 2]>> = Mutex::new(None);

/// The shortcut, as shown to the user.
static HOTKEY: Mutex<String> = Mutex::new(String::new());

/// Settings in effect (called by the main window every frame).
pub fn configure(mini_enabled: bool, auto_show: bool, hotkey: &str) {
    MINI_ENABLED.store(mini_enabled, Ordering::Relaxed);
    AUTO_SHOW.store(auto_show, Ordering::Relaxed);
    let mut k = HOTKEY.lock().unwrap_or_else(|e| e.into_inner());
    if *k != hotkey {
        *k = hotkey.to_string();
    }
}

/// The shortcut ("F7"), empty when there is none.
pub fn hotkey() -> String {
    HOTKEY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Mini Lookout is on.
pub fn mini_enabled() -> bool {
    MINI_ENABLED.load(Ordering::Relaxed)
}

/// Called by Mini Lookout when its position changed.
pub fn moved(pos: [f32; 2]) {
    *MOVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(pos);
}

/// Position to save, once.
pub fn take_moved() -> Option<[f32; 2]> {
    MOVED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// A game is running (according to the client).
fn in_game(phase: &str) -> bool {
    matches!(phase, "GameStart" | "InProgress" | "Reconnect")
}

/// The shortcut: the players overlay during a game, Mini Lookout otherwise.
pub fn toggle() {
    if in_game(crate::lcu::snapshot().phase()) {
        if PLAYERS.visible() {
            PLAYERS.hide();
        } else {
            PLAYERS.show_centered(PLAYERS_SIZE);
        }
    } else if mini_enabled() {
        if MINI.visible() {
            MINI.hide();
        } else {
            MINI.show();
        }
    }
}

/// Watches the gameflow phase: Mini Lookout opens when a champion select
/// starts (setting) and closes after it if it opened that way; the players
/// overlay closes when the game ends.
pub fn spawn_watcher() {
    std::thread::spawn(|| {
        let (mut was_cs, mut was_game) = (false, false);
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let phase = crate::lcu::snapshot().phase().to_string();
            let in_cs = phase == "ChampSelect";
            if in_cs != was_cs && mini_enabled() {
                if in_cs && AUTO_SHOW.load(Ordering::Relaxed) && !MINI.visible() {
                    MINI.show();
                    MINI.auto_shown.store(true, Ordering::Relaxed);
                } else if !in_cs && MINI.auto_shown.load(Ordering::Relaxed) {
                    MINI.hide();
                }
            }
            let game = in_game(&phase);
            if was_game && !game {
                PLAYERS.hide();
            }
            // The game regularly puts itself back on top of the topmost
            // windows (like the in-game overlay, see `overlay`): re-assert.
            for panel in [&MINI, &PLAYERS] {
                if let Some(h) = panel.hwnd().filter(|h| win::visible(*h)) {
                    win::keep_on_top(h);
                }
            }
            was_cs = in_cs;
            was_game = game;
        }
    });
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Window of this process with that exact title. Another program may own
    /// a window with the same title: it must never be the one we restyle.
    pub fn find(title: &str) -> Option<isize> {
        struct Search {
            title: Vec<u16>,
            found: HWND,
        }
        unsafe extern "system" fn each(h: HWND, lp: isize) -> i32 {
            let s = &mut *(lp as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != std::process::id() {
                return 1;
            }
            let mut buf = [0u16; 64];
            let len = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            if buf[..len] == s.title[..] {
                s.found = h;
                return 0;
            }
            1
        }
        let mut s = Search { title: title.encode_utf16().collect(), found: std::ptr::null_mut() };
        unsafe { EnumWindows(Some(each), &mut s as *mut Search as isize) };
        (!s.found.is_null()).then_some(s.found as isize)
    }
    pub fn exists(h: isize) -> bool {
        unsafe { IsWindow(h as HWND) != 0 }
    }
    pub fn visible(h: isize) -> bool {
        unsafe { IsWindowVisible(h as HWND) != 0 }
    }
    /// Clicks on the window do not take the focus from the game.
    pub fn no_activate(h: isize) {
        unsafe {
            let ex = GetWindowLongPtrW(h as HWND, GWL_EXSTYLE);
            SetWindowLongPtrW(h as HWND, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE as isize);
        }
    }
    pub fn show(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, SW_SHOWNOACTIVATE);
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
        }
    }
    pub fn hide(h: isize) {
        unsafe {
            ShowWindowAsync(h as HWND, SW_HIDE);
        }
    }
    /// Puts the window back above the others (still without the focus).
    pub fn keep_on_top(h: isize) {
        unsafe {
            SetWindowPos(h as HWND, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
    /// Sizes the window to `size` points (at most 94 % of the screen) and
    /// centers it on the monitor of the foreground window.
    pub fn fit_on_foreground_screen(h: isize, size: [f32; 2]) {
        unsafe {
            let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return;
            }
            let m = mi.rcMonitor;
            let (mw, mh) = (m.right - m.left, m.bottom - m.top);
            let scale = GetDpiForWindow(h as HWND).max(96) as f32 / 96.0;
            let w = ((size[0] * scale) as i32).min(mw * 94 / 100);
            let hh = ((size[1] * scale) as i32).min(mh * 90 / 100);
            let x = m.left + (mw - w) / 2;
            let y = m.top + (mh - hh) / 2;
            SetWindowPos(h as HWND, HWND_TOPMOST, x, y, w, hh, SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

#[cfg(not(windows))]
mod win {
    pub fn find(_: &str) -> Option<isize> {
        None
    }
    pub fn exists(_: isize) -> bool {
        false
    }
    pub fn visible(_: isize) -> bool {
        false
    }
    pub fn no_activate(_: isize) {}
    pub fn show(_: isize) {}
    pub fn hide(_: isize) {}
    pub fn keep_on_top(_: isize) {}
    pub fn fit_on_foreground_screen(_: isize, _: [f32; 2]) {}
}
