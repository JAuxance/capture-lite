//! Fenêtre principale et icône de la zone de notification.
//!
//! Fermer la fenêtre la cache (l'app continue en arrière-plan, comme Discord) ;
//! « Quitter » dans le menu de l'icône ferme vraiment. Pendant une partie, la
//! fenêtre est cachée puis réaffichée à la fin.
//!
//! Tout passe par Win32 sur le HWND : quand la fenêtre est cachée, egui ne
//! dessine plus et `update` n'est plus appelé, il ne peut donc pas la réafficher
//! lui-même. `ShowWindowAsync` fonctionne depuis n'importe quel thread.
//!
//! En fin de partie, la fenêtre revient réduite (bouton qui clignote dans la
//! barre des tâches) plutôt qu'au premier plan.

use crate::recorder::{self, Action, Shared};
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;

static HWND: AtomicIsize = AtomicIsize::new(0);
static CTX: OnceLock<egui::Context> = OnceLock::new();
/// « Quitter » demandé : la prochaine fermeture n'est pas annulée.
static QUITTING: AtomicBool = AtomicBool::new(false);
/// Fenêtre cachée parce qu'une partie a commencé : à réafficher à la fin.
static HIDDEN_FOR_GAME: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub fn show(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
            // Windows refuse souvent le premier plan à une app en arrière-plan
            // (fin de partie) : on la place quand même au-dessus des autres.
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS;
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, flags);
            SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            SetForegroundWindow(h);
        }
    }
    /// Réduite dans la barre des tâches, sans prendre le focus, et le bouton
    /// clignote jusqu'à ce que l'utilisateur ouvre la fenêtre.
    pub fn show_minimized_flashing(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, SW_SHOWMINNOACTIVE);
        }
        // Le bouton de la barre des tâches doit exister avant de clignoter.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: h,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        unsafe {
            FlashWindowEx(&info);
        }
    }
    pub fn hide(h: isize) {
        unsafe {
            ShowWindowAsync(h as HWND, SW_HIDE);
        }
    }
    pub fn close(h: isize) {
        unsafe {
            PostMessageW(h as HWND, WM_CLOSE, 0, 0);
        }
    }
    pub fn visible(h: isize) -> bool {
        unsafe { IsWindowVisible(h as HWND) != 0 }
    }
    pub fn minimized(h: isize) -> bool {
        unsafe { IsIconic(h as HWND) != 0 }
    }
}

#[cfg(not(windows))]
mod win {
    pub fn show(_: isize) {}
    pub fn show_minimized_flashing(_: isize) {}
    pub fn hide(_: isize) {}
    pub fn close(_: isize) {}
    pub fn visible(_: isize) -> bool {
        true
    }
    pub fn minimized(_: isize) -> bool {
        false
    }
}

fn hwnd() -> Option<isize> {
    Some(HWND.load(Ordering::Relaxed)).filter(|h| *h != 0)
}

/// À appeler une fois, avec la fenêtre créée par eframe.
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

/// Barre de titre Windows aux couleurs de l'app (Windows 11 : couleur exacte ;
/// Windows 10 : simple mode sombre/clair).
pub fn title_bar(dark: bool) {
    #[cfg(windows)]
    if let Some(h) = hwnd() {
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        let c = crate::theme::p();
        let rgb = |col: eframe::egui::Color32| -> u32 { col.r() as u32 | (col.g() as u32) << 8 | (col.b() as u32) << 16 };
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

/// Redessine la fenêtre (après un événement venu d'un autre thread).
pub fn repaint() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

pub fn show() {
    HIDDEN_FOR_GAME.store(false, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show(h);
    }
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// Fin de partie : la fenêtre revient réduite et son bouton clignote dans la
/// barre des tâches, sans passer devant le client du jeu.
pub fn show_in_taskbar() {
    HIDDEN_FOR_GAME.store(false, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show_minimized_flashing(h);
    }
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

pub fn hide() {
    if let Some(h) = hwnd() {
        win::hide(h);
    }
}

pub fn is_visible() -> bool {
    hwnd().map(win::visible).unwrap_or(true)
}

/// Fenêtre affichée à l'écran (ni cachée, ni réduite).
pub fn on_screen() -> bool {
    hwnd().map(|h| win::visible(h) && !win::minimized(h)).unwrap_or(true)
}

/// Ferme vraiment l'app (finalise un enregistrement via `on_exit`).
pub fn quit() {
    QUITTING.store(true, Ordering::Relaxed);
    if let Some(h) = hwnd() {
        win::show(h); // egui doit tourner pour traiter la fermeture
        win::close(h);
    }
}

pub fn quitting() -> bool {
    QUITTING.load(Ordering::Relaxed)
}

/// Une partie commence : on libère l'écran.
pub fn hide_for_game() {
    HIDDEN_FOR_GAME.store(true, Ordering::Relaxed);
    hide();
}

/// Fenêtre cachée pour une partie en cours.
pub fn hidden_for_game() -> bool {
    HIDDEN_FOR_GAME.load(Ordering::Relaxed)
}

/// La partie est finie : `true` si la fenêtre avait été cachée pour elle (le
/// drapeau est consommé). Rien n'est réaffiché ici.
pub fn take_hidden_for_game() -> bool {
    HIDDEN_FOR_GAME.swap(false, Ordering::Relaxed)
}

/// Icône de la zone de notification. À garder en vie tant que l'app tourne.
pub struct Tray {
    _icon: tray_icon::TrayIcon,
}

pub fn create_tray(shared: Shared) -> Result<Tray, String> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let open = MenuItem::new(format!("Ouvrir {}", crate::util::APP_NAME), true, None);
    let record = MenuItem::new("Démarrer / arrêter l'enregistrement", true, None);
    let quit_item = MenuItem::new("Quitter", true, None);
    let menu = Menu::new();
    menu.append_items(&[&open, &record, &PredefinedMenuItem::separator(), &quit_item]).map_err(|e| e.to_string())?;

    let n = 32;
    let icon = Icon::from_rgba(crate::icon_px::icon_rgba(n), n as u32, n as u32).map_err(|e| e.to_string())?;
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip(crate::util::APP_NAME)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;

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
            recorder::dispatch_async(&shared, Action::ToggleRecord);
        } else if e.id == quit_id {
            quit();
        }
    }));
    Ok(Tray { _icon: tray })
}
