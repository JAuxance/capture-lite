//! Une seule instance de Capture Lite à la fois.
//!
//! Sans verrou, ouvrir l'app depuis un raccourci pendant qu'elle tourne cachée
//! dans la zone de notification (démarrage avec Windows en `--minimized`, ou
//! fenêtre fermée) lançait un 2e processus complet : deux captures FFmpeg,
//! raccourcis en conflit, deux identités coach.
//!
//! Un mutex nommé marque l'instance principale. Une 2e instance signale un
//! événement nommé (l'instance principale réaffiche sa fenêtre) puis quitte ;
//! lancée en `--minimized`, elle quitte sans rien montrer. Les noms dépendent
//! du dossier de données, pour qu'une instance de test avec
//! `CAPTURE_LITE_DATA` reste possible.

use std::path::Path;

/// Suffixe des noms d'objets, dérivé du dossier de données (FNV-1a).
fn suffix(data: &Path) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data.to_string_lossy().to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn names(data: &Path) -> (String, String) {
    let s = suffix(data);
    (format!("Local\\CaptureLite-{s}"), format!("Local\\CaptureLite-show-{s}"))
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    /// Handles gardés ouverts pendant toute la vie du processus.
    pub struct Guard {
        _mutex: HANDLE,
        event: HANDLE,
    }
    // Les handles Win32 s'utilisent depuis n'importe quel thread.
    unsafe impl Send for Guard {}
    unsafe impl Sync for Guard {}

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn acquire(show_existing: bool) -> Guard {
        let (m, e) = super::names(super::data_dir());
        let (m, e) = (wide(&m), wide(&e));
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 1, m.as_ptr());
            if mutex.is_null() {
                // Échec inattendu : on démarre quand même plutôt que de bloquer l'app.
                return Guard { _mutex: mutex, event: std::ptr::null_mut() };
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, e.as_ptr());
                if !ev.is_null() {
                    if show_existing {
                        AllowSetForegroundWindow(ASFW_ANY);
                        SetEvent(ev);
                    }
                    CloseHandle(ev);
                    std::process::exit(0);
                }
                // Pas d'événement : l'autre instance est en train de quitter
                // (mise à jour) ou date d'avant ce verrou. On attend qu'elle parte.
                let w = WaitForSingleObject(mutex, 5000);
                if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
                    std::process::exit(0);
                }
            }
            // Auto-reset, non signalé. S'il existait déjà, un autre processus
            // l'a créé avant nous : on ne l'écoute pas (il pourrait le
            // signaler en boucle pour faire réapparaître la fenêtre).
            let mut event = CreateEventW(std::ptr::null(), 0, 0, e.as_ptr());
            if !event.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(event);
                event = std::ptr::null_mut();
            }
            Guard { _mutex: mutex, event }
        }
    }

    pub fn listen(g: &Guard) {
        if g.event.is_null() {
            return;
        }
        let ev = g.event as usize;
        std::thread::spawn(move || loop {
            let w = unsafe { WaitForSingleObject(ev as HANDLE, INFINITE) };
            if w != WAIT_OBJECT_0 {
                return;
            }
            crate::window::show();
        });
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Guard;
    pub fn acquire(_: bool) -> Guard {
        Guard
    }
    pub fn listen(_: &Guard) {}
}

pub use imp::{acquire, listen};

fn data_dir() -> &'static Path {
    crate::paths::get().db.parent().unwrap_or(Path::new("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_data_folder() {
        let a = names(Path::new(r"C:\Users\X\AppData\Roaming\CaptureLite"));
        assert_eq!(a, names(Path::new(r"c:\users\x\appdata\roaming\capturelite")));
        assert_ne!(a.0, names(Path::new(r"C:\tmp\cl2\roaming")).0);
        assert!(a.0.starts_with("Local\\CaptureLite-") && a.1.starts_with("Local\\CaptureLite-show-"));
        assert_eq!(a.0.len(), "Local\\CaptureLite-".len() + 16);
    }
}
