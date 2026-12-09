//! Main window and notification-area icon.
//!
//! Closing the window hides it (the app keeps running in the background, like
//! Discord); "Quit" in the icon's menu really closes it. During a game, the
//! window is hidden and then shown again at the end.
//!
//! Everything goes through Win32 on the HWND: when the window is hidden, egui
//! no longer draws and `update` is no longer called, so it cannot show the
//! window again by itself. `ShowWindowAsync` works from any thread.
//!
//! At the end of a game, the window comes back minimized (button flashing in
//! the taskbar) rather than in the foreground.

use crate::i18n::{tr, trf};
use crate::recorder::{self, Action, Shared};
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;

/// Win32 handle of the main window, 0 until [`init`] has run. Stored as an
/// integer so it can live in a static and be used from any thread.
static HWND: AtomicIsize = AtomicIsize::new(0);
/// egui context, to request a repaint from other threads.
static CTX: OnceLock<egui::Context> = OnceLock::new();
/// "Quit" requested: the next close is not canceled.
static QUITTING: AtomicBool = AtomicBool::new(false);
/// Window hidden because a game started: to be shown again at the end.
static HIDDEN_FOR_GAME: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
mod win {
    //! Thin Win32 wrappers; `h` is always the main window handle.

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Shows the window (restoring it if minimized) and brings it to the front.
    pub fn show(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
            // Windows often refuses the foreground to a background app (end
            // of a game): put it above the others anyway. Topmost then
            // not-topmost raises it once without keeping it always on top.
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS;
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, flags);
            SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            SetForegroundWindow(h);
        }
    }
    /// Minimized in the taskbar, without taking the focus, and the button
    /// flashes until the user opens the window.
    pub fn show_minimized_flashing(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, SW_SHOWMINNOACTIVE);
        }
        // The taskbar button must exist before it can flash.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: h,
            // Flash the taskbar button until the window comes to the foreground.
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        unsafe {
            FlashWindowEx(&info);
        }
    }
    /// Hides the window (it also leaves the taskbar).
    pub fn hide(h: isize) {
        unsafe {
            ShowWindowAsync(h as HWND, SW_HIDE);
        }
    }
    /// Asks the window to close, as if the user had clicked the X.
    pub fn close(h: isize) {
        unsafe {
            PostMessageW(h as HWND, WM_CLOSE, 0, 0);
        }
    }
    /// True if the window is not hidden (a minimized window counts as visible).
    pub fn visible(h: isize) -> bool {
        unsafe { IsWindowVisible(h as HWND) != 0 }
    }
    /// True if the window is minimized.
    pub fn minimized(h: isize) -> bool {
        unsafe { IsIconic(h as HWND) != 0 }
    }
}

#[cfg(not(windows))]
mod win {
    //! Non-Windows stubs: the window is considered always visible.

    /// Does nothing off Windows.
    pub fn show(_: isize) {}
    /// Does nothing off Windows.
    pub fn show_minimized_flashing(_: isize) {}
    /// Does nothing off Windows.
    pub fn hide(_: isize) {}
    /// Does nothing off Windows.
    pub fn close(_: isize) {}
    /// Always visible off Windows.
    pub fn visible(_: isize) -> bool {
        true
    }
    /// Never minimized off Windows.
    pub fn minimized(_: isize) -> bool {
        false
    }
}

/// Handle of the main window, once known.
fn hwnd() -> Option<isize> {
    Some(HWND.load(Ordering::Relaxed)).filter(|h| *h != 0)
}

/// To be called once, with the window created by eframe.
pub fn init(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(h) = cc.window_handle() {
        if let RawWindowHandle::Win32(w) = h.as_raw() {
            HWND.store(w.hwnd.get(), Ordering::Relaxed);
        }
    }
    let _ = CTX.set(cc.egui_ctx.clone());
    title_bar(crate::theme::is_dark());
}

/// Windows title bar in the app's colors (Windows 11: exact color;
/// Windows 10: plain dark/light mode).
pub fn title_bar(dark: bool) {
    if let Some(h) = hwnd() {
        color_title_bar(h, dark);
    }
}

/// Colors the title bar of a window (see [`title_bar`]).
pub fn color_title_bar(h: isize, dark: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        let c = crate::theme::p();
        // DWM expects a COLORREF: 0x00BBGGRR.
        let rgb = |col: eframe::egui::Color32| -> u32 { col.r() as u32 | (col.g() as u32) << 8 | (col.b() as u32) << 16 };
        // Unsupported attributes (older Windows) just return an error, which is ignored.
        let set = |attr: u32, value: u32| unsafe {
            DwmSetWindowAttribute(h as _, attr, &value as *const u32 as *const core::ffi::c_void, 4);
        };
        set(20, dark as u32); // DWMWA_USE_IMMERSIVE_DARK_MODE
        set(35, rgb(c.sidebar)); // DWMWA_CAPTION_COLOR
        set(36, rgb(c.text2)); // DWMWA_TEXT_COLOR
        set(34, rgb(c.sidebar)); // DWMWA_BORDER_COLOR
    }
    #[cfg(not(windows))]
    let _ = dark;
}

/// Redraws the window (after an event coming from another thread).
pub fn repaint() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// Shows the window in the foreground (tray click, second instance, shortcut).
pub fn show() {
    HIDDEN_FOR_GAME.store(false, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show(h);
    }
    // egui stopped painting while hidden: wake it up.
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// End of a game: the window comes back minimized and its button flashes in
/// the taskbar, without jumping in front of the game client.
pub fn show_in_taskbar() {
    HIDDEN_FOR_GAME.store(false, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show_minimized_flashing(h);
    }
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// Hides the window; the app keeps running in the notification area.
pub fn hide() {
    if let Some(h) = hwnd() {
        win::hide(h);
    }
}

/// True if the window is not hidden (it may be minimized). Assumed visible
/// while the handle is unknown.
pub fn is_visible() -> bool {
    hwnd().map(win::visible).unwrap_or(true)
}

/// Window shown on screen (neither hidden nor minimized).
pub fn on_screen() -> bool {
    hwnd().map(|h| win::visible(h) && !win::minimized(h)).unwrap_or(true)
}

/// Really closes the app (finalizes a recording through `on_exit`).
pub fn quit() {
    QUITTING.store(true, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show(h); // egui must be running to process the close
        win::close(h);
    }
}

/// True once "Quit" has been requested: the close handler must let it through.
pub fn quitting() -> bool {
    QUITTING.load(Ordering::Relaxed)
}

/// A game is starting: free the screen.
pub fn hide_for_game() {
    HIDDEN_FOR_GAME.store(true, Ordering::Relaxed);
    hide();
}

/// Window hidden for a game in progress.
pub fn hidden_for_game() -> bool {
    HIDDEN_FOR_GAME.load(Ordering::Relaxed)
}

/// The game is over: `true` if the window had been hidden for it (the flag
/// is consumed). Nothing is shown again here.
pub fn take_hidden_for_game() -> bool {
    HIDDEN_FOR_GAME.swap(false, Ordering::Relaxed)
}

/// Notification-area icon. Must be kept alive as long as the app runs.
pub struct Tray {
    /// The icon itself; dropping it removes it from the notification area.
    _icon: tray_icon::TrayIcon,
}

/// Creates the notification-area icon and its menu (open, toggle recording,
/// quit). Must be called on the main thread, which owns the Win32 message loop.
pub fn create_tray(shared: Shared) -> Result<Tray, String> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let open = MenuItem::new(trf("Open {app}", &[("app", &crate::util::APP_NAME)]), true, None);
    let record = MenuItem::new(tr("Start / stop recording"), true, None);
    let quit_item = MenuItem::new(tr("Quit"), true, None);
    let menu = Menu::new();
    menu.append_items(&[&open, &record, &PredefinedMenuItem::separator(), &quit_item]).map_err(|e| e.to_string())?;

    let n = 32;
    let icon = Icon::from_rgba(crate::icon_px::icon_rgba(n), n as u32, n as u32).map_err(|e| e.to_string())?;
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip(crate::util::APP_NAME)
        .with_menu(Box::new(menu))
        // Left click opens the app; the menu is for the right click only.
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;

    // The handlers run outside egui's update loop, which is the point: they
    // must work while the window is hidden and `update` is not being called.
    TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| match e {
        TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
        | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => show(),
        _ => {}
    }));
    let (open_id, record_id, quit_id) = (open.id().clone(), record.id().clone(), quit_item.id().clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        if e.id == open_id {
            show();
        } else if e.id == record_id {
            // Async dispatch: starting a capture must not block the menu thread.
            recorder::dispatch_async(&shared, Action::ToggleRecord);
        } else if e.id == quit_id {
            quit();
        }
    }));
    Ok(Tray { _icon: tray })
}
