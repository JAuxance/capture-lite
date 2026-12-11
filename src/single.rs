//! Only one instance of Lookout at a time.
//!
//! Without a lock, opening the app from a shortcut while it was running hidden
//! in the notification area (started with Windows as `--minimized`, or window
//! closed) launched a 2nd full process: two FFmpeg captures, conflicting
//! shortcuts, two coach identities.
//!
//! A named mutex marks the main instance. A 2nd instance signals a named
//! event (the main instance shows its window again) and then quits; started
//! with `--minimized`, it quits without showing anything. The names depend on
//! the data folder, so that a test instance with `CAPTURE_LITE_DATA` remains
//! possible.

use std::path::Path;

/// Suffix of the object names, derived from the data folder (FNV-1a).
fn suffix(data: &Path) -> String {
    // Lower-cased first: Windows paths are case-insensitive, and two spellings
    // of the same folder must map to the same lock.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data.to_string_lossy().to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Names of the (mutex, "show the window" event) for a data folder.
/// "CaptureLite" is the legacy app name, kept on purpose: a new version must
/// still see the lock of an older one during an update.
fn names(data: &Path) -> (String, String) {
    let s = suffix(data);
    (format!("Local\\CaptureLite-{s}"), format!("Local\\CaptureLite-show-{s}"))
}

#[cfg(windows)]
mod imp {
    //! Win32 implementation: named mutex + named auto-reset event.

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    /// Handles kept open for the whole life of the process.
    pub struct Guard {
        /// The instance mutex; never read, only held.
        _mutex: HANDLE,
        /// Event other instances signal to bring the window back; null when
        /// it could not be created safely (then nothing is listened to).
        event: HANDLE,
    }
    // Win32 handles can be used from any thread.
    unsafe impl Send for Guard {}
    unsafe impl Sync for Guard {}

    /// NUL-terminated UTF-16 string for the Win32 "W" functions.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Takes the single-instance lock. If another instance already runs, asks
    /// it to show its window (when `show_existing` is true) and exits this
    /// process; otherwise returns the guard to keep alive for the session.
    pub fn acquire(show_existing: bool) -> Guard {
        let (m, e) = super::names(super::data_dir());
        let (m, e) = (wide(&m), wide(&e));
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 1, m.as_ptr());
            if mutex.is_null() {
                // Unexpected failure: start anyway rather than block the app.
                return Guard { _mutex: mutex, event: std::ptr::null_mut() };
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, e.as_ptr());
                if !ev.is_null() {
                    if show_existing {
                        // Windows only lets the foreground process hand over
                        // the focus: allow the main instance to take it.
                        AllowSetForegroundWindow(ASFW_ANY);
                        SetEvent(ev);
                    }
                    CloseHandle(ev);
                    std::process::exit(0);
                }
                // No event: the other instance is quitting (update) or
                // predates this lock. Wait for it to go away.
                let w = WaitForSingleObject(mutex, 5000);
                if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
                    std::process::exit(0);
                }
            }
            // Auto-reset, not signaled. If it already existed, another process
            // created it before us: do not listen to it (that process could
            // signal it in a loop to keep making the window reappear).
            let mut event = CreateEventW(std::ptr::null(), 0, 0, e.as_ptr());
            if !event.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(event);
                event = std::ptr::null_mut();
            }
            Guard { _mutex: mutex, event }
        }
    }

    /// Waits (at most 15 s) for another process to end. Used by the instance
    /// started after an update: the previous one is still closing and holds
    /// the lock, which would make this one quit.
    pub fn wait_for_exit(pid: u32) {
        /// Access right that only allows waiting on the process.
        const SYNCHRONIZE: u32 = 0x0010_0000;
        unsafe {
            let h = windows_sys::Win32::System::Threading::OpenProcess(SYNCHRONIZE, 0, pid);
            // Null: the process is already gone (or is not ours to wait on).
            if !h.is_null() {
                WaitForSingleObject(h, 15_000);
                CloseHandle(h);
            }
        }
    }

    /// Starts the thread that shows the window each time another instance
    /// signals the event.
    pub fn listen(g: &Guard) {
        if g.event.is_null() {
            return;
        }
        // Raw pointers are not Send: carry the handle across as an integer.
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
    //! Non-Windows stub: no locking, every process is its own instance.

    /// Placeholder for the Windows guard.
    pub struct Guard;
    /// Does nothing off Windows.
    pub fn acquire(_: bool) -> Guard {
        Guard
    }
    /// Does nothing off Windows.
    pub fn listen(_: &Guard) {}
    /// Does nothing off Windows.
    pub fn wait_for_exit(_: u32) {}
}

pub use imp::{acquire, listen, wait_for_exit};

/// Folder holding the database, which identifies "this installation".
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
