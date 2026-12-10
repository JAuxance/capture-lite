//! Detection of running games by executable name (Toolhelp32).
//!
//! The recorder polls [`detect`] every couple of seconds to start and stop
//! automatic recordings; [`pid_of`] is used by the per-app audio capture and
//! the LoL assistant to find a specific process.
//!
//! Half a dozen background threads ask the same question every few seconds
//! (is the game running, is the client running): they all read one process
//! list, taken at most every [`MAX_AGE`], instead of one snapshot each.

use crate::settings::{Settings, KNOWN_GAMES};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a process list is reused. Short next to the polling intervals
/// of its readers (2 s and more), so nobody sees a noticeably older answer.
const MAX_AGE: Duration = Duration::from_millis(1500);

/// The running processes, as last listed.
struct Procs {
    /// Lower-case executable names.
    names: Arc<HashSet<String>>,
    /// Lower-case executable name and process id, in system order.
    pids: Vec<(String, u32)>,
}

/// The process list, taken again when the last one is older than [`MAX_AGE`].
fn procs() -> Arc<Procs> {
    static LAST: Mutex<Option<(Instant, Arc<Procs>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, p)) = last.as_ref() {
        if at.elapsed() < MAX_AGE {
            return p.clone();
        }
    }
    let pids = list();
    let p = Arc::new(Procs { names: Arc::new(pids.iter().map(|(n, _)| n.clone()).collect()), pids });
    *last = Some((Instant::now(), p.clone()));
    p
}

/// Lower-case executable name and id of every running process.
/// A process snapshot needs no special rights, unlike opening each process
/// to query its path.
#[cfg(windows)]
fn list() -> Vec<(String, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        // The API refuses the struct unless dwSize is filled in first.
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                // szExeFile is a fixed, NUL-terminated UTF-16 buffer.
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push((String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase(), e.th32ProcessID));
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        // Closed on every path once the snapshot exists.
        CloseHandle(snap);
    }
    out
}

/// Non-Windows stub so the crate still type-checks elsewhere: no process is seen.
#[cfg(not(windows))]
fn list() -> Vec<(String, u32)> {
    Vec::new()
}

/// Lower-case executable names of every running process (at most
/// [`MAX_AGE`] old).
pub fn running_exes() -> Arc<HashSet<String>> {
    procs().names.clone()
}

/// First game enabled in the settings that is currently running.
pub fn detect(s: &Settings) -> Option<&'static str> {
    // Skip the process list entirely when auto-recording is off.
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

/// PID of the first process named `exe` (case-insensitive, at most
/// [`MAX_AGE`] old).
pub fn pid_of(exe: &str) -> Option<u32> {
    let exe = exe.to_lowercase();
    procs().pids.iter().find(|(n, _)| *n == exe).map(|(_, pid)| *pid)
}
