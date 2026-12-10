//! Installer / uninstaller for Lookout.
//!
//! Per-user installation (no administrator rights needed):
//!   %LOCALAPPDATA%\Programs\Lookout\  (Lookout.exe, ffmpeg.exe, uninstall.exe)
//!   Start menu shortcut (+ Desktop), "Installed apps" entry.
//! Launched with `--uninstall` (or named uninstall.exe), it uninstalls.
//!
//! The app and FFmpeg are embedded, compressed, by `build.rs`. Other modes:
//! `--update` (started by the app's updater: small progress window, then the
//! app is relaunched) and `--silent` (no window at all).

// Release builds are GUI apps: no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Same icon drawing as the app, included by path.
#[path = "../../src/icon_px.rs"]
mod icon_px;
mod ui;

use eframe::egui;
use flate2::read::DeflateDecoder;
use ui::Setup;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Version being installed (the installer and the app share their version).
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// App name: install folder, shortcut name, registry display name.
const APP: &str = "Lookout";
/// File name of the app's executable.
const EXE: &str = "Lookout.exe";
/// Registry key of the "Installed apps" entry.
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lookout";
/// Registry key of the programs started with Windows (the app writes its value there).
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
// Old installation (before the rename): cleaned up when installing.
/// Former app name (folder, shortcuts, "Run" value). Data: do not change.
const LEGACY_APP: &str = "Capture Lite";
/// Former executable name. Data: do not change.
const LEGACY_EXE: &str = "CaptureLite.exe";
/// Former "Installed apps" registry key. Data: do not change.
const LEGACY_UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CaptureLite";

/// uninstall.exe cannot delete itself: the folder is removed right after it closes.
static UNINSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One embedded file.
struct Payload {
    /// File name once installed.
    name: &'static str,
    /// Deflate-compressed contents.
    data: &'static [u8],
    /// Uncompressed size in bytes (for the progress bar).
    len: u64,
}

/// Embeds the compressed file and its size written to OUT_DIR by build.rs.
macro_rules! payload {
    ($name:literal) => {
        Payload {
            name: $name,
            data: include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".z")),
            len: u64::from_le_bytes(*include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".len"))),
        }
    };
}

/// The files to install (same list as `FILES` in build.rs).
fn payloads() -> [Payload; 3] {
    [payload!("Lookout.exe"), payload!("ffmpeg.exe"), payload!("LICENCES.txt")]
}

/// Where the app is installed: the per-user programs folder.
fn install_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\")).join("Programs").join(APP)
}

/// Path of the Start menu shortcut.
fn start_menu_lnk() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{APP}.lnk"))
}

/// Path of the Desktop shortcut, if the Desktop folder is known.
fn desktop_lnk() -> Option<PathBuf> {
    dirs::desktop_dir().map(|d| d.join(format!("{APP}.lnk")))
}

/// Install folder of the app under its former name.
fn legacy_install_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\")).join("Programs").join(LEGACY_APP)
}

/// Start menu shortcut of the app under its former name.
fn legacy_start_menu_lnk() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{LEGACY_APP}.lnk"))
}

/// Desktop shortcut of the app under its former name.
fn legacy_desktop_lnk() -> Option<PathBuf> {
    dirs::desktop_dir().map(|d| d.join(format!("{LEGACY_APP}.lnk")))
}

/// True if a Desktop shortcut exists (current or former name). An update
/// only recreates the shortcut if the user had kept one.
fn has_desktop_lnk() -> bool {
    desktop_lnk().is_some_and(|l| l.exists()) || legacy_desktop_lnk().is_some_and(|l| l.exists())
}

/// Absolute path of a Windows tool (System32), so a same-named program dropped
/// in the current folder or in the PATH is never launched instead.
fn system_tool(exe: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    // explorer.exe lives directly in the Windows folder, not in System32.
    if exe == "explorer.exe" {
        root.join(exe)
    } else {
        root.join("System32").join(exe)
    }
}

/// Deletes the install folder after this process (which lives in it) has
/// ended. `raw_arg`: cmd does not understand quotes escaped by Rust, and the
/// folder was never deleted.
fn remove_dir_later() {
    let d = install_dir().to_string_lossy().to_string();
    // A quote in the path would break out of the quoted argument below.
    if d.contains('"') {
        return;
    }
    let mut c = Command::new(system_tool("cmd.exe"));
    // Run from elsewhere: a process whose working directory is the install
    // folder would keep it locked.
    c.current_dir(std::env::temp_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // `ping` is the classic way to wait ~2 s in cmd without a console.
        c.raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\""));
    }
    let _ = hidden(&mut c).spawn();
}

/// Makes the child process start without a console window (CREATE_NO_WINDOW).
fn hidden(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000)
}

/// Runs a command with no window and no output; true if it exited with success.
fn run_quiet(cmd: &mut Command) -> bool {
    hidden(cmd).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// Writes one registry value (overwriting it), through reg.exe.
fn reg_add(key: &str, name: &str, kind: &str, value: &str) {
    run_quiet(Command::new(system_tool("reg.exe")).args(["add", key, "/v", name, "/t", kind, "/d", value, "/f"]));
}

/// Creates a .lnk shortcut to `target`. Goes through PowerShell and the
/// WScript.Shell COM object: far less code than driving IShellLink directly.
fn make_shortcut(lnk: &Path, target: &Path) -> bool {
    // Single quotes are doubled: the paths go inside PowerShell single-quoted strings.
    let q = |p: &Path| p.to_string_lossy().replace('\'', "''");
    let dir = target.parent().unwrap_or(Path::new("."));
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.IconLocation='{},0';$s.Description='{APP}';$s.Save()",
        q(lnk),
        q(target),
        q(dir),
        q(target)
    );
    run_quiet(Command::new(system_tool("WindowsPowerShell\\v1.0\\powershell.exe")).args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]))
}

/// Closes the running app so its files can be replaced.
fn stop_running_app() {
    run_quiet(Command::new(system_tool("taskkill.exe")).args(["/IM", EXE, "/F"]));
    // Give Windows a moment to release the file locks.
    std::thread::sleep(Duration::from_millis(700));
}

/// True if the registry key exists.
fn reg_key_exists(key: &str) -> bool {
    run_quiet(Command::new(system_tool("reg.exe")).args(["query", key]))
}

/// If an old installation exists, closes it and then removes its folder, its
/// shortcuts and its registry keys.
fn cleanup_legacy_install() {
    let old_dir = legacy_install_dir();
    if !old_dir.exists() && !reg_key_exists(LEGACY_UNINSTALL_KEY) {
        return;
    }
    run_quiet(Command::new(system_tool("taskkill.exe")).args(["/IM", LEGACY_EXE, "/F"]));
    std::thread::sleep(Duration::from_millis(700));
    let _ = std::fs::remove_dir_all(&old_dir);
    let _ = std::fs::remove_file(legacy_start_menu_lnk());
    if let Some(l) = legacy_desktop_lnk() {
        let _ = std::fs::remove_file(l);
    }
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", LEGACY_UNINSTALL_KEY, "/f"]));
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", RUN_KEY, "/v", LEGACY_APP, "/f"]));
}

// ===================================================================== Installation

/// Step the installer is at; drives what the window shows.
#[derive(Clone)]
enum Phase {
    /// First screen: options and the Install / Uninstall button.
    Welcome,
    /// Work in progress: (progress 0..1, description of the current step).
    Working(f32, String),
    /// Finished successfully.
    Done,
    /// Failed, with the message to show.
    Failed(String),
}

/// Phase shared between the worker thread and the window.
type Shared = Arc<Mutex<Phase>>;
/// egui context to repaint, or `None` when running without a window.
type Ctx = Option<egui::Context>;

/// Updates the phase and, if there is a window, asks it to repaint.
fn set(st: &Shared, p: Phase, ctx: &Ctx) {
    *st.lock().unwrap() = p;
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

/// Installs (or updates) the app: unpacks the files, creates the shortcuts
/// and registers the uninstaller. `desktop`: also create a Desktop shortcut.
fn install(st: &Shared, ctx: &Ctx, desktop: bool) -> Result<(), String> {
    let dir = install_dir();
    set(st, Phase::Working(0.0, format!("Closing {APP}…")), ctx);
    stop_running_app();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;

    let files = payloads();
    let total: u64 = files.iter().map(|p| p.len).sum();
    let mut done: u64 = 0;
    for p in &files {
        let dst = dir.join(p.name);
        // Unpack next to the destination and rename at the end: a failure
        // midway never leaves a truncated executable in place.
        let tmp = dir.join(format!("{}.part", p.name));
        let mut dec = DeflateDecoder::new(p.data);
        let mut out = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", p.name))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = dec.read(&mut buf).map_err(|e| format!("Corrupted archive ({}): {e}", p.name))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| format!("Could not write ({}): {e}", p.name))?;
            done += n as u64;
            // Copying is 90 % of the bar; shortcuts and registry take the rest.
            set(st, Phase::Working(done as f32 / total as f32 * 0.9, format!("Copying {}…", p.name)), ctx);
        }
        // Close before renaming: Windows refuses to rename an open file.
        drop(out);
        // No remove first: `rename` replaces the file on Windows, so if it
        // fails the previous version is still there and the app still starts.
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{} is in use by another program: {e}", p.name));
        }
    }

    set(st, Phase::Working(0.93, "Creating shortcuts…".into()), ctx);
    let exe = dir.join(EXE);
    // The installer itself becomes the uninstaller (it switches mode on its file name).
    let uninstaller = dir.join("uninstall.exe");
    if let Ok(me) = std::env::current_exe() {
        if me != uninstaller {
            let _ = std::fs::copy(&me, &uninstaller);
        }
    }
    make_shortcut(&start_menu_lnk(), &exe);
    if desktop {
        if let Some(l) = desktop_lnk() {
            make_shortcut(&l, &exe);
        }
    }

    set(st, Phase::Working(0.97, "Registering with Windows…".into()), ctx);
    // Values read by the Windows "Installed apps" page (names are fixed by Windows).
    let size_kb: u64 = std::fs::read_dir(&dir).map(|it| it.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum::<u64>() / 1024).unwrap_or(0);
    reg_add(UNINSTALL_KEY, "DisplayName", "REG_SZ", APP);
    reg_add(UNINSTALL_KEY, "DisplayVersion", "REG_SZ", VERSION);
    reg_add(UNINSTALL_KEY, "Publisher", "REG_SZ", APP);
    reg_add(UNINSTALL_KEY, "DisplayIcon", "REG_SZ", &exe.to_string_lossy());
    reg_add(UNINSTALL_KEY, "InstallLocation", "REG_SZ", &dir.to_string_lossy());
    reg_add(UNINSTALL_KEY, "UninstallString", "REG_SZ", &format!("\"{}\" --uninstall", uninstaller.display()));
    reg_add(UNINSTALL_KEY, "EstimatedSize", "REG_DWORD", &size_kb.to_string());
    reg_add(UNINSTALL_KEY, "NoModify", "REG_DWORD", "1");
    reg_add(UNINSTALL_KEY, "NoRepair", "REG_DWORD", "1");
    // Only once the new version is fully in place.
    cleanup_legacy_install();
    set(st, Phase::Done, ctx);
    Ok(())
}

/// Removes the app. The user's videos are never touched; `wipe_settings`
/// also deletes the database and settings (roaming data).
fn uninstall(st: &Shared, ctx: &Ctx, wipe_settings: bool) -> Result<(), String> {
    let dir = install_dir();
    set(st, Phase::Working(0.2, format!("Closing {APP}…")), ctx);
    stop_running_app();
    set(st, Phase::Working(0.5, "Deleting files…".into()), ctx);
    let _ = std::fs::remove_file(start_menu_lnk());
    if let Some(l) = desktop_lnk() {
        let _ = std::fs::remove_file(l);
    }
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", RUN_KEY, "/v", APP, "/f"]));
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", UNINSTALL_KEY, "/f"]));
    // uninstall.exe (this process) stays for now: see `remove_dir_later`.
    for f in [EXE, "ffmpeg.exe", "LICENCES.txt"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    // Temporary segments and thumbnails: always.
    if let Some(local) = dirs::data_local_dir() {
        let _ = std::fs::remove_dir_all(local.join(APP));
    }
    if wipe_settings {
        if let Some(roaming) = dirs::data_dir() {
            let _ = std::fs::remove_dir_all(roaming.join(APP));
        }
    }
    UNINSTALLED.store(true, std::sync::atomic::Ordering::SeqCst);
    set(st, Phase::Done, ctx);
    Ok(())
}

/// Picks the mode from the arguments (and the file name), then runs it.
fn main() -> eframe::Result<()> {
    let me = std::env::current_exe().ok();
    let uninstall_mode = std::env::args().any(|a| a == "--uninstall")
        || me.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase().contains("uninstall")).unwrap_or(false);
    // Update started by the app: small "Updating Lookout" window (the player
    // knows why the app disappeared), Desktop shortcut kept only if it
    // existed, then Lookout is relaunched.
    if !uninstall_mode && std::env::args().any(|a| a == "--update") {
        let n = 64;
        let icon = egui::IconData { rgba: icon_px::icon_rgba(n), width: n as u32, height: n as u32 };
        let title = format!("Updating {APP}");
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title(title.as_str())
                .with_inner_size(ui::WINDOW)
                .with_resizable(false)
                .with_maximize_button(false)
                .with_minimize_button(false)
                .with_icon(icon),
            centered: true,
            ..Default::default()
        };
        if eframe::run_native(&title, options, Box::new(|cc| Ok(Box::new(Setup::new_update(cc))))).is_ok() {
            std::process::exit(0);
        }
        // No window possible: silent installation as before.
        let st: Shared = Arc::new(Mutex::new(Phase::Welcome));
        let desktop = has_desktop_lnk();
        let r = install(&st, &None, desktop);
        // Relaunch even on failure: the old version is still in place.
        let _ = Command::new(install_dir().join(EXE)).current_dir(install_dir()).spawn();
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    // Silent mode: Lookout-Setup.exe --silent  (or uninstall.exe --uninstall --silent)
    if std::env::args().any(|a| a == "--silent") {
        let st: Shared = Arc::new(Mutex::new(Phase::Welcome));
        let r = if uninstall_mode { uninstall(&st, &None, false) } else { install(&st, &None, true) };
        if uninstall_mode {
            remove_dir_later();
        }
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    let n = 64;
    let icon = egui::IconData { rgba: icon_px::icon_rgba(n), width: n as u32, height: n as u32 };
    let title = if uninstall_mode { format!("Uninstall {APP}") } else { format!("Install {APP}") };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title.as_str())
            .with_inner_size(ui::WINDOW)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    let r = eframe::run_native(&title, options, Box::new(move |cc| Ok(Box::new(Setup::new(cc, uninstall_mode)))));
    // Only now that the window is closed can the folder holding this exe go.
    if UNINSTALLED.load(std::sync::atomic::Ordering::SeqCst) {
        remove_dir_later();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every embedded file must unpack to exactly the original.
    #[test]
    fn payloads_unpack_identically() {
        for p in payloads() {
            let mut unpacked = Vec::new();
            DeflateDecoder::new(p.data).read_to_end(&mut unpacked).unwrap();
            let original = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("payload").join(p.name)).unwrap();
            assert_eq!(unpacked.len() as u64, p.len, "{}", p.name);
            assert!(unpacked == original, "{} differs", p.name);
        }
    }
}
