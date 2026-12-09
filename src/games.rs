//! Detection of running games by executable name (Toolhelp32).
//!
//! The recorder polls [`detect`] every couple of seconds to start and stop
//! automatic recordings; [`pid_of`] is used by the per-app audio capture and
//! the LoL assistant to find a specific process.

use crate::settings::{Settings, KNOWN_GAMES};
use std::collections::HashSet;

/// Lower-case executable names of every running process.
/// A process snapshot is cheap and needs no special rights, unlike opening
/// each process to query its path.
#[cfg(windows)]
pub fn running_exes() -> HashSet<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut set = HashSet::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return set;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        // The API refuses the struct unless dwSize is filled in first.
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                // szExeFile is a fixed, NUL-terminated UTF-16 buffer.
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                set.insert(String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase());
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    set
}

/// Non-Windows stub so the crate still type-checks elsewhere: no process is seen.
#[cfg(not(windows))]
pub fn running_exes() -> HashSet<String> {
    HashSet::new()
}

/// First game enabled in the settings that is currently running.
pub fn detect(s: &Settings) -> Option<&'static str> {
    // Skip the process snapshot entirely when auto-recording is off.
    if !s.auto_record || s.auto_games.is_empty() {
        return None;
    }
    let running = running_exes();
    KNOWN_GAMES
        .iter()
        .filter(|(name, _)| s.auto_games.iter().any(|g| g == name))
        .find(|(_, exes)| exes.iter().any(|e| running.contains(&e.to_lowercase())))
        .map(|(name, _)| *name)
}

/// PID of the first process named `exe` (case-insensitive).
#[cfg(windows)]
pub fn pid_of(exe: &str) -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut found = None;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        // The API refuses the struct unless dwSize is filled in first.
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                    found = Some(e.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        // Closed on every path once the snapshot exists, found or not.
        CloseHandle(snap);
    }
    found
}

/// Non-Windows stub: no process is ever found.
#[cfg(not(windows))]
pub fn pid_of(_exe: &str) -> Option<u32> {
    None
}
