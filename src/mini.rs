//! Mini Lookout: a small always-on-top window with the champion select and
//! the players of the ongoing game, shown and hidden with a global shortcut
//! (F7 by default) or automatically in champion select.
//!
//! The window is an egui viewport drawn by `app::league::mini`, but its
//! visibility goes through Win32 on its HWND (found by title), like the main
//! window in `window`: during a game the main window is hidden and stops
//! painting, and a hidden egui viewport never shows itself again. Showing a
//! window repaints it, so the viewport wakes up on its own.
//!
//! It is shown without taking the focus: the game keeps the keyboard.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Title of the window (also how its HWND is found).
pub const TITLE: &str = "Lookout mini";

/// Win32 handle, 0 until found.
static HWND: AtomicIsize = AtomicIsize::new(0);
/// The feature is on (the viewport exists).
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Show by itself in champion select.
static AUTO_SHOW: AtomicBool = AtomicBool::new(false);
/// Shown automatically (hidden again when the champion select ends).
static AUTO_SHOWN: AtomicBool = AtomicBool::new(false);
/// Last outer position reported by the window, waiting to be saved.
static MOVED: Mutex<Option<[f32; 2]>> = Mutex::new(None);

/// Settings in effect (called by the main window every frame).
pub fn configure(enabled: bool, auto_show: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    AUTO_SHOW.store(auto_show, Ordering::Relaxed);
    if !enabled {
        HWND.store(0, Ordering::Relaxed);
    }
}

/// The feature is on.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Called by the viewport when its position changed.
pub fn moved(pos: [f32; 2]) {
    *MOVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(pos);
}

/// Position to save, once.
pub fn take_moved() -> Option<[f32; 2]> {
    MOVED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Shows the window if hidden, hides it otherwise (the shortcut).
pub fn toggle() {
    if !enabled() {
        return;
    }
    if visible() {
        hide();
    } else {
        AUTO_SHOWN.store(false, Ordering::Relaxed);
        show();
    }
}

/// True when the window is on screen.
pub fn visible() -> bool {
    hwnd().is_some_and(win::visible)
}

/// Shows the window above the others, without taking the focus.
pub fn show() {
    if let Some(h) = hwnd() {
        win::show(h);
    }
}

/// Hides the window.
pub fn hide() {
    AUTO_SHOWN.store(false, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::hide(h);
    }
}

/// HWND of the window, looked up by title the first time.
fn hwnd() -> Option<isize> {
    let h = HWND.load(Ordering::Relaxed);
    if h != 0 && win::exists(h) {
        return Some(h);
    }
    let h = win::find(TITLE)?;
    HWND.store(h, Ordering::Relaxed);
    crate::window::color_title_bar(h, crate::theme::is_dark());
    Some(h)
}

/// Watches the gameflow phase: shows the window when a champion select
/// starts (setting) and hides it again when it ends, if it was shown that way.
pub fn spawn_watcher() {
    std::thread::spawn(|| {
        let mut was_cs = false;
        loop {
            std::thread::sleep(Duration::from_millis(400));
            let in_cs = crate::lcu::snapshot().phase() == "ChampSelect";
            if in_cs != was_cs && enabled() {
                if in_cs && AUTO_SHOW.load(Ordering::Relaxed) && !visible() {
                    show();
                    AUTO_SHOWN.store(true, Ordering::Relaxed);
                } else if !in_cs && AUTO_SHOWN.load(Ordering::Relaxed) {
                    hide();
                }
            }
            was_cs = in_cs;
        }
    });
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub fn find(title: &str) -> Option<isize> {
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
        (!h.is_null()).then_some(h as isize)
    }
    pub fn exists(h: isize) -> bool {
        unsafe { IsWindow(h as HWND) != 0 }
    }
    pub fn visible(h: isize) -> bool {
        unsafe { IsWindowVisible(h as HWND) != 0 }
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
    pub fn show(_: isize) {}
    pub fn hide(_: isize) {}
}
