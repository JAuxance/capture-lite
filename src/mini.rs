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
use std::time::{Duration, Instant};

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
/// Show the players overlay by itself during the loading screen.
static LOADING: AtomicBool = AtomicBool::new(true);
/// Last outer position of Mini Lookout, waiting to be saved.
static MOVED: Mutex<Option<[f32; 2]>> = Mutex::new(None);

/// The shortcut, as shown to the user.
static HOTKEY: Mutex<String> = Mutex::new(String::new());

/// Settings in effect (called by the main window every frame).
pub fn configure(mini_enabled: bool, auto_show: bool, loading: bool, hotkey: &str) {
    LOADING.store(loading, Ordering::Relaxed);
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

/// The game process exists. Looked up at most every two seconds: it walks
/// the whole process list.
fn game_process() -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, on)) if at.elapsed() < Duration::from_secs(2) => on,
        _ => {
            // Process name of the game client (data, matched as is).
            let on = crate::games::pid_of("league of legends.exe").is_some();
            *last = Some((Instant::now(), on));
            on
        }
    }
}

/// A game is running, whoever says so: the client's phase, the game's own
/// API or its process. The client alone is not enough: it can be closed
/// during the game ("close client during game") or lose its connection, and
/// the shortcut then did nothing.
fn game_running(phase: &str) -> bool {
    in_game(phase) || crate::lol::live().is_some() || game_process()
}

/// Line in `overlay.log`, next to the spell panel's: the windows are hidden
/// behind a fullscreen game, a log is the only way to see what happened.
fn log(line: &str) {
    use std::io::Write;
    let path = crate::paths::get().capture_log.with_file_name("overlay.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// The shortcut: the players overlay during a game, Mini Lookout otherwise.
pub fn toggle() {
    // The key reaches us twice in a game (registered hotkey and keyboard
    // poll, see `spawn_watcher`): one press toggles once.
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let phase = crate::lcu::snapshot().phase().to_string();
    let game = game_running(&phase);
    let panel = if game { &PLAYERS } else { &MINI };
    if !game && !mini_enabled() {
        log(&format!("shortcut: no game (phase {phase}) and Mini Lookout is off, nothing to show"));
        return;
    }
    let found = panel.hwnd().is_some();
    let was = panel.visible();
    if was {
        panel.hide();
    } else if game {
        PLAYERS.show_centered(PLAYERS_SIZE);
    } else {
        MINI.show();
    }
    log(&format!(
        "shortcut: {} phase={phase} game_api={} window_found={found} {}",
        panel.title,
        crate::lol::live().is_some(),
        if was { "hidden" } else { "shown" }
    ));
}

/// Virtual key and modifiers of a shortcut such as "F7" or "Ctrl+Shift+K",
/// for the keyboard poll. `None` for keys the poll does not know.
fn poll_keys(hotkey: &str) -> Option<Vec<i32>> {
    let mut keys = Vec::new();
    for part in hotkey.split('+').map(|p| p.trim().to_uppercase()) {
        let vk = match part.as_str() {
            "CTRL" | "CONTROL" => 0x11,
            "SHIFT" => 0x10,
            "ALT" => 0x12,
            p if p.len() >= 2 && p.starts_with('F') => p[1..].parse::<i32>().ok().filter(|n| (1..=24).contains(n)).map(|n| 0x6F + n)?,
            p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => p.as_bytes()[0] as i32,
            _ => return None,
        };
        keys.push(vk);
    }
    (!keys.is_empty()).then_some(keys)
}

/// Watches the gameflow phase: Mini Lookout opens when a champion select
/// starts (setting) and closes after it if it opened that way; the players
/// overlay opens during the loading screen (setting) and closes when the
/// game starts, or when it ends.
///
/// During a game it also reads the shortcut's key state itself (a plain read,
/// like the spell panel does for Tab; nothing is sent to the game): a
/// registered hotkey does not always reach us while the game is in front.
pub fn spawn_watcher() {
    std::thread::spawn(|| {
        let (mut was_cs, mut was_game) = (false, false);
        // The loading screen of this game has not been handled yet.
        let mut loading_armed = false;
        let mut key_down = false;
        let mut slow = Instant::now();
        loop {
            // Fast while a game runs (key poll), slow otherwise.
            std::thread::sleep(Duration::from_millis(if was_game { 30 } else { 250 }));
            if was_game {
                let down = poll_keys(&hotkey()).is_some_and(|keys| keys.iter().all(|&vk| win::key_down(vk)));
                if down && !key_down {
                    toggle();
                }
                key_down = down;
                if slow.elapsed() < Duration::from_millis(250) {
                    continue;
                }
            }
            slow = Instant::now();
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
            let game = game_running(&phase);
            if game && !was_game {
                loading_armed = true;
            }
            if was_game && !game {
                PLAYERS.hide();
                loading_armed = false;
            }
            if game {
                let started = crate::lol::live().is_some();
                // Loading screen: the client is in game (both teams are known
                // from there on) and the game's own API is not answering yet.
                if loading_armed && !started && phase == "InProgress" && LOADING.load(Ordering::Relaxed) && !PLAYERS.visible() {
                    PLAYERS.show_centered(PLAYERS_SIZE);
                    PLAYERS.auto_shown.store(true, Ordering::Relaxed);
                    loading_armed = false;
                    log("loading screen: players overlay shown");
                }
                if started {
                    loading_armed = false;
                    if PLAYERS.auto_shown.load(Ordering::Relaxed) {
                        PLAYERS.hide();
                        log("game started: players overlay hidden");
                    }
                }
            }
            // The game regularly puts itself back on top of the topmost
            // windows (like the in-game overlay, see `overlay`): re-assert.
            // The repaint request covers a window shown while the main
            // window is hidden and no longer drives the frames.
            for panel in [&MINI, &PLAYERS] {
                if let Some(h) = panel.hwnd().filter(|h| win::visible(*h)) {
                    win::keep_on_top(h);
                    win::repaint(h);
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
    /// Asks the window to paint itself.
    pub fn repaint(h: isize) {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(h as HWND, std::ptr::null(), 0);
        }
    }
    /// Key held right now (a read of the keyboard state).
    pub fn key_down(vk: i32) -> bool {
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0 }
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
    pub fn repaint(_: isize) {}
    pub fn key_down(_: i32) -> bool {
        false
    }
    pub fn fit_on_foreground_screen(_: isize, _: [f32; 2]) {}
}
