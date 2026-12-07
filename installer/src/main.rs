//! Installeur / désinstalleur de Lookout.
//!
//! Installation par utilisateur (pas besoin d'être administrateur) :
//!   %LOCALAPPDATA%\Programs\Lookout\  (Lookout.exe, ffmpeg.exe, uninstall.exe)
//!   raccourcis Menu Démarrer (+ Bureau), entrée « Applications installées ».
//! Lancé avec `--uninstall` (ou nommé uninstall.exe), il désinstalle.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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

const VERSION: &str = env!("CARGO_PKG_VERSION");
const APP: &str = "Lookout";
const EXE: &str = "Lookout.exe";
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lookout";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
// Ancienne installation (avant le renommage) : nettoyée à l'installation.
const LEGACY_APP: &str = "Capture Lite";
const LEGACY_EXE: &str = "CaptureLite.exe";
const LEGACY_UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CaptureLite";

/// uninstall.exe ne peut pas se supprimer lui-même : le dossier est effacé juste après la fermeture.
static UNINSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct Payload {
    name: &'static str,
    data: &'static [u8],
    len: u64,
}

macro_rules! payload {
    ($name:literal) => {
        Payload {
            name: $name,
            data: include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".z")),
            len: u64::from_le_bytes(*include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".len"))),
        }
    };
}

fn payloads() -> [Payload; 3] {
    [payload!("Lookout.exe"), payload!("ffmpeg.exe"), payload!("LICENCES.txt")]
}

fn install_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\")).join("Programs").join(APP)
}

fn start_menu_lnk() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{APP}.lnk"))
}

fn desktop_lnk() -> Option<PathBuf> {
    dirs::desktop_dir().map(|d| d.join(format!("{APP}.lnk")))
}

fn legacy_install_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\")).join("Programs").join(LEGACY_APP)
}

fn legacy_start_menu_lnk() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{LEGACY_APP}.lnk"))
}

fn legacy_desktop_lnk() -> Option<PathBuf> {
    dirs::desktop_dir().map(|d| d.join(format!("{LEGACY_APP}.lnk")))
}

fn has_desktop_lnk() -> bool {
    desktop_lnk().is_some_and(|l| l.exists()) || legacy_desktop_lnk().is_some_and(|l| l.exists())
}

/// Chemin absolu d'un outil de Windows (System32), pour ne jamais lancer un
/// homonyme posé dans le dossier courant ou dans le PATH.
fn system_tool(exe: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    if exe == "explorer.exe" {
        root.join(exe)
    } else {
        root.join("System32").join(exe)
    }
}

/// Efface le dossier d'installation après la fin de ce processus (qui s'y
/// trouve). `raw_arg` : cmd ne comprend pas les guillemets échappés par Rust,
/// le dossier n'était jamais effacé.
fn remove_dir_later() {
    let d = install_dir().to_string_lossy().to_string();
    if d.contains('"') {
        return;
    }
    let mut c = Command::new(system_tool("cmd.exe"));
    c.current_dir(std::env::temp_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!("/C ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\""));
    }
    let _ = hidden(&mut c).spawn();
}

fn hidden(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000)
}

fn run_quiet(cmd: &mut Command) -> bool {
    hidden(cmd).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn reg_add(key: &str, name: &str, kind: &str, value: &str) {
    run_quiet(Command::new(system_tool("reg.exe")).args(["add", key, "/v", name, "/t", kind, "/d", value, "/f"]));
}

fn make_shortcut(lnk: &Path, target: &Path) -> bool {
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

fn stop_running_app() {
    run_quiet(Command::new(system_tool("taskkill.exe")).args(["/IM", EXE, "/F"]));
    std::thread::sleep(Duration::from_millis(700));
}

fn reg_key_exists(key: &str) -> bool {
    run_quiet(Command::new(system_tool("reg.exe")).args(["query", key]))
}

/// Si une ancienne installation existe, la ferme puis retire son dossier, ses
/// raccourcis et ses clés de registre.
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

#[derive(Clone)]
enum Phase {
    Welcome,
    Working(f32, String),
    Done,
    Failed(String),
}

type Shared = Arc<Mutex<Phase>>;
type Ctx = Option<egui::Context>;

fn set(st: &Shared, p: Phase, ctx: &Ctx) {
    *st.lock().unwrap() = p;
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

fn install(st: &Shared, ctx: &Ctx, desktop: bool) -> Result<(), String> {
    let dir = install_dir();
    set(st, Phase::Working(0.0, format!("Fermeture de {APP}…")), ctx);
    stop_running_app();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Impossible de créer {} : {e}", dir.display()))?;

    let files = payloads();
    let total: u64 = files.iter().map(|p| p.len).sum();
    let mut done: u64 = 0;
    for p in &files {
        let dst = dir.join(p.name);
        let tmp = dir.join(format!("{}.part", p.name));
        let mut dec = DeflateDecoder::new(p.data);
        let mut out = std::fs::File::create(&tmp).map_err(|e| format!("{} : {e}", p.name))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = dec.read(&mut buf).map_err(|e| format!("Archive corrompue ({}) : {e}", p.name))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| format!("Écriture impossible ({}) : {e}", p.name))?;
            done += n as u64;
            set(st, Phase::Working(done as f32 / total as f32 * 0.9, format!("Copie de {}…", p.name)), ctx);
        }
        drop(out);
        let _ = std::fs::remove_file(&dst);
        std::fs::rename(&tmp, &dst).map_err(|e| format!("{} est utilisé par un autre programme : {e}", p.name))?;
    }

    set(st, Phase::Working(0.93, "Création des raccourcis…".into()), ctx);
    let exe = dir.join(EXE);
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

    set(st, Phase::Working(0.97, "Enregistrement dans Windows…".into()), ctx);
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
    cleanup_legacy_install();
    set(st, Phase::Done, ctx);
    Ok(())
}

fn uninstall(st: &Shared, ctx: &Ctx, wipe_settings: bool) -> Result<(), String> {
    let dir = install_dir();
    set(st, Phase::Working(0.2, format!("Fermeture de {APP}…")), ctx);
    stop_running_app();
    set(st, Phase::Working(0.5, "Suppression des fichiers…".into()), ctx);
    let _ = std::fs::remove_file(start_menu_lnk());
    if let Some(l) = desktop_lnk() {
        let _ = std::fs::remove_file(l);
    }
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", RUN_KEY, "/v", APP, "/f"]));
    run_quiet(Command::new(system_tool("reg.exe")).args(["delete", UNINSTALL_KEY, "/f"]));
    for f in [EXE, "ffmpeg.exe", "LICENCES.txt"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    // Segments temporaires et miniatures : toujours.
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

fn main() -> eframe::Result<()> {
    let me = std::env::current_exe().ok();
    let uninstall_mode = std::env::args().any(|a| a == "--uninstall")
        || me.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase().contains("uninstall")).unwrap_or(false);
    // Mise à jour lancée par l'app : petite fenêtre « Mise à jour de Lookout »
    // (le joueur sait pourquoi l'app a disparu), raccourci Bureau conservé
    // seulement s'il existait, puis relance de Lookout.
    if !uninstall_mode && std::env::args().any(|a| a == "--update") {
        let n = 64;
        let icon = egui::IconData { rgba: icon_px::icon_rgba(n), width: n as u32, height: n as u32 };
        let title = format!("Mise à jour de {APP}");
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
        // Pas de fenêtre possible : installation silencieuse comme avant.
        let st: Shared = Arc::new(Mutex::new(Phase::Welcome));
        let desktop = has_desktop_lnk();
        let r = install(&st, &None, desktop);
        // Relance même en cas d'échec : l'ancienne version reste en place.
        let _ = Command::new(install_dir().join(EXE)).current_dir(install_dir()).spawn();
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    // Mode silencieux : Lookout-Setup.exe --silent  (ou uninstall.exe --uninstall --silent)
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
    let title = if uninstall_mode { format!("Désinstaller {APP}") } else { format!("Installer {APP}") };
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
    if UNINSTALLED.load(std::sync::atomic::Ordering::SeqCst) {
        remove_dir_later();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque fichier embarqué doit se décompresser à l'identique.
    #[test]
    fn payloads_unpack_identically() {
        for p in payloads() {
            let mut unpacked = Vec::new();
            DeflateDecoder::new(p.data).read_to_end(&mut unpacked).unwrap();
            let original = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("payload").join(p.name)).unwrap();
            assert_eq!(unpacked.len() as u64, p.len, "{}", p.name);
            assert!(unpacked == original, "{} différent", p.name);
        }
    }
}
