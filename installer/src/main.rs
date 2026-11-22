//! Installeur / désinstalleur de Capture Lite.
//!
//! Installation par utilisateur (pas besoin d'être administrateur) :
//!   %LOCALAPPDATA%\Programs\Capture Lite\  (CaptureLite.exe, ffmpeg.exe, uninstall.exe)
//!   raccourcis Menu Démarrer (+ Bureau), entrée « Applications installées ».
//! Lancé avec `--uninstall` (ou nommé uninstall.exe), il désinstalle.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../../src/icon_px.rs"]
mod icon_px;

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Rounding, Sense, Stroke};
use flate2::read::DeflateDecoder;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const APP: &str = "Capture Lite";
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CaptureLite";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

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
    [payload!("CaptureLite.exe"), payload!("ffmpeg.exe"), payload!("LICENCES.txt")]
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

fn hidden(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000)
}

fn run_quiet(cmd: &mut Command) -> bool {
    hidden(cmd).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn reg_add(key: &str, name: &str, kind: &str, value: &str) {
    run_quiet(Command::new("reg").args(["add", key, "/v", name, "/t", kind, "/d", value, "/f"]));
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
    run_quiet(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]))
}

fn stop_running_app() {
    run_quiet(Command::new("taskkill").args(["/IM", "CaptureLite.exe", "/F"]));
    std::thread::sleep(Duration::from_millis(700));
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
    set(st, Phase::Working(0.0, "Fermeture de Capture Lite…".into()), ctx);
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
    let exe = dir.join("CaptureLite.exe");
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
    set(st, Phase::Done, ctx);
    Ok(())
}

fn uninstall(st: &Shared, ctx: &Ctx, wipe_settings: bool) -> Result<(), String> {
    let dir = install_dir();
    set(st, Phase::Working(0.2, "Fermeture de Capture Lite…".into()), ctx);
    stop_running_app();
    set(st, Phase::Working(0.5, "Suppression des fichiers…".into()), ctx);
    let _ = std::fs::remove_file(start_menu_lnk());
    if let Some(l) = desktop_lnk() {
        let _ = std::fs::remove_file(l);
    }
    run_quiet(Command::new("reg").args(["delete", RUN_KEY, "/v", APP, "/f"]));
    run_quiet(Command::new("reg").args(["delete", UNINSTALL_KEY, "/f"]));
    for f in ["CaptureLite.exe", "ffmpeg.exe", "LICENCES.txt"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    // Segments temporaires et miniatures : toujours.
    if let Some(local) = dirs::data_local_dir() {
        let _ = std::fs::remove_dir_all(local.join("CaptureLite"));
    }
    if wipe_settings {
        if let Some(roaming) = dirs::data_dir() {
            let _ = std::fs::remove_dir_all(roaming.join("CaptureLite"));
        }
    }
    UNINSTALLED.store(true, std::sync::atomic::Ordering::SeqCst);
    set(st, Phase::Done, ctx);
    Ok(())
}

// ===================================================================== Interface

struct Pal {
    bg: Color32,
    text: Color32,
    text2: Color32,
    accent: Color32,
    track: Color32,
    red: Color32,
    sep: Color32,
}

fn dark_mode() -> bool {
    let out = hidden(Command::new("reg").args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "/v", "AppsUseLightTheme"]))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    out.contains("0x0")
}

fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            bg: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            text: Color32::from_rgb(0xF5, 0xF5, 0xF7),
            text2: Color32::from_rgb(0x98, 0x98, 0x9D),
            accent: Color32::from_rgb(0x0A, 0x84, 0xFF),
            track: Color32::from_rgb(0x3A, 0x3A, 0x3C),
            red: Color32::from_rgb(0xFF, 0x45, 0x3A),
            sep: Color32::from_rgb(0x38, 0x38, 0x3A),
        }
    } else {
        Pal {
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text: Color32::from_rgb(0x1D, 0x1D, 0x1F),
            text2: Color32::from_rgb(0x6E, 0x6E, 0x73),
            accent: Color32::from_rgb(0x00, 0x7A, 0xFF),
            track: Color32::from_rgb(0xE5, 0xE5, 0xEA),
            red: Color32::from_rgb(0xFF, 0x3B, 0x30),
            sep: Color32::from_rgb(0xE5, 0xE5, 0xEA),
        }
    }
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, fam) in [("segoe", "segoeui.ttf", egui::FontFamily::Proportional), ("semibold", "seguisb.ttf", egui::FontFamily::Name("bold".into()))] {
        if let Ok(data) = std::fs::read(Path::new(r"C:\Windows\Fonts").join(file)) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(data));
            let list = fonts.families.entry(fam).or_default();
            list.insert(0, name.into());
        }
    }
    // la famille « bold » retombe sur la police normale si seguisb manque
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(egui::FontFamily::Name("bold".into())).or_default().extend(fallback);
    ctx.set_fonts(fonts);
}

fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("bold".into()))
}

struct Setup {
    uninstall_mode: bool,
    phase: Shared,
    desktop: bool,
    launch: bool,
    wipe: bool,
    icon: Option<egui::TextureHandle>,
    dark: bool,
}

impl Setup {
    fn new(cc: &eframe::CreationContext, uninstall_mode: bool) -> Self {
        setup_fonts(&cc.egui_ctx);
        let dark = dark_mode();
        cc.egui_ctx.set_visuals(if dark { egui::Visuals::dark() } else { egui::Visuals::light() });
        let n = 128;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon_px::icon_rgba(n));
        let icon = Some(cc.egui_ctx.load_texture("icon", img, egui::TextureOptions::LINEAR));
        Self { uninstall_mode, phase: Arc::new(Mutex::new(Phase::Welcome)), desktop: true, launch: true, wipe: false, icon, dark }
    }

    fn start(&self, ctx: &egui::Context) {
        let (st, ctx, desktop, wipe, un) = (self.phase.clone(), Some(ctx.clone()), self.desktop, self.wipe, self.uninstall_mode);
        set(&st, Phase::Working(0.0, "Préparation…".into()), &ctx);
        std::thread::spawn(move || {
            let r = if un { uninstall(&st, &ctx, wipe) } else { install(&st, &ctx, desktop) };
            if let Err(e) = r {
                set(&st, Phase::Failed(e), &ctx);
            }
        });
    }
}

fn button(ui: &mut egui::Ui, p: &Pal, label: &str, primary: bool, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let (fill, fg) = if primary {
        (if resp.hovered() { p.accent.gamma_multiply(0.88) } else { p.accent }, Color32::WHITE)
    } else {
        (if resp.hovered() { p.track.gamma_multiply(0.85) } else { p.track }, p.text)
    };
    ui.painter().rect_filled(rect, Rounding::same(8.0), fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, bold(13.5), fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn toggle_row(ui: &mut egui::Ui, p: &Pal, label: &str, on: &mut bool, width: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.5), p.text);
    let sw = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), vec2(38.0, 22.0));
    let t = ui.ctx().animate_bool(resp.id, *on);
    let fill = if *on { p.accent } else { p.track };
    ui.painter().rect_filled(sw, Rounding::same(11.0), fill);
    let x = egui::lerp(sw.left() + 11.0..=sw.right() - 11.0, t);
    ui.painter().circle_filled(pos2(x, sw.center().y), 9.0, Color32::WHITE);
}

impl eframe::App for Setup {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let p = pal(self.dark);
        let phase = self.phase.lock().unwrap().clone();
        egui::CentralPanel::default().frame(egui::Frame::none().fill(p.bg).inner_margin(egui::Margin::symmetric(36.0, 28.0))).show(ctx, |ui| {
            let w = ui.available_width();
            ui.vertical_centered(|ui| {
                if let Some(t) = &self.icon {
                    ui.add(egui::Image::new((t.id(), vec2(76.0, 76.0))));
                }
                ui.add_space(10.0);
                let title = match (&phase, self.uninstall_mode) {
                    (Phase::Done, false) => "Capture Lite est installé".to_string(),
                    (Phase::Done, true) => "Capture Lite a été désinstallé".to_string(),
                    (_, true) => "Désinstaller Capture Lite".to_string(),
                    _ => "Capture Lite".to_string(),
                };
                ui.label(RichText::new(title).font(bold(20.0)).color(p.text));
                ui.add_space(2.0);
                let sub = match (&phase, self.uninstall_mode) {
                    (Phase::Done, false) => "Il se lance avec Windows et enregistre tes parties tout seul.".to_string(),
                    (Phase::Done, true) => "Tes vidéos sont conservées dans le dossier Vidéos.".to_string(),
                    (_, true) => "Tes vidéos ne seront pas supprimées.".to_string(),
                    _ => format!("Version {VERSION}"),
                };
                ui.label(RichText::new(sub).size(12.5).color(p.text2));
            });
            ui.add_space(22.0);
            let r = ui.cursor();
            ui.painter().hline(r.left()..=r.left() + w, r.top(), Stroke::new(0.5_f32, p.sep));
            ui.add_space(14.0);

            match &phase {
                Phase::Welcome => {
                    if self.uninstall_mode {
                        toggle_row(ui, &p, "Supprimer aussi mes réglages", &mut self.wipe, w);
                    } else {
                        toggle_row(ui, &p, "Raccourci sur le Bureau", &mut self.desktop, w);
                        toggle_row(ui, &p, "Ouvrir après l'installation", &mut self.launch, w);
                    }
                    ui.add_space((ui.available_height() - 40.0).max(0.0));
                    ui.horizontal(|ui| {
                        if !self.uninstall_mode {
                            let dir = install_dir();
                            ui.label(RichText::new(format!("Dans {}", dir.display())).size(10.5).color(p.text2));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = if self.uninstall_mode { "Désinstaller" } else { "Installer" };
                            if button(ui, &p, label, true, 120.0).clicked() {
                                self.start(ctx);
                            }
                        });
                    });
                }
                Phase::Working(f, step) => {
                    ui.add_space(18.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(w, 6.0), Sense::hover());
                    ui.painter().rect_filled(rect, Rounding::same(3.0), p.track);
                    ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(rect.width() * f.clamp(0.02, 1.0), 6.0)), Rounding::same(3.0), p.accent);
                    ui.add_space(10.0);
                    ui.label(RichText::new(step).size(12.5).color(p.text2));
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Phase::Done => {
                    ui.add_space((ui.available_height() - 40.0).max(0.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.uninstall_mode {
                            if button(ui, &p, "Terminer", true, 120.0).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        } else {
                            if button(ui, &p, "Ouvrir", true, 120.0).clicked() {
                                let _ = Command::new(install_dir().join("CaptureLite.exe")).spawn();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            ui.add_space(8.0);
                            if button(ui, &p, "Fermer", false, 100.0).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                    });
                    // ouverture automatique demandée
                    if !self.uninstall_mode && self.launch {
                        self.launch = false;
                        let _ = Command::new(install_dir().join("CaptureLite.exe")).spawn();
                    }
                }
                Phase::Failed(e) => {
                    ui.label(RichText::new("L'opération a échoué").font(bold(14.0)).color(p.red));
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(e).size(12.0).color(p.text2)).wrap());
                    ui.add_space((ui.available_height() - 40.0).max(0.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, &p, "Réessayer", true, 120.0).clicked() {
                            self.start(ctx);
                        }
                    });
                }
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let me = std::env::current_exe().ok();
    let uninstall_mode = std::env::args().any(|a| a == "--uninstall")
        || me.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase().contains("uninstall")).unwrap_or(false);
    // Mode silencieux : CaptureLite-Setup.exe --silent  (ou uninstall.exe --uninstall --silent)
    if std::env::args().any(|a| a == "--silent") {
        let st: Shared = Arc::new(Mutex::new(Phase::Welcome));
        let r = if uninstall_mode { uninstall(&st, &None, false) } else { install(&st, &None, true) };
        if uninstall_mode {
            let d = install_dir().to_string_lossy().to_string();
            let _ = hidden(Command::new("cmd").args(["/C", &format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\"")])).spawn();
        }
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    let n = 64;
    let icon = egui::IconData { rgba: icon_px::icon_rgba(n), width: n as u32, height: n as u32 };
    let title = if uninstall_mode { "Désinstaller Capture Lite" } else { "Installer Capture Lite" };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([440.0, 360.0])
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(icon),
        centered: true,
        ..Default::default()
    };
    let r = eframe::run_native(title, options, Box::new(move |cc| Ok(Box::new(Setup::new(cc, uninstall_mode)))));
    if UNINSTALLED.load(std::sync::atomic::Ordering::SeqCst) {
        let d = install_dir().to_string_lossy().to_string();
        let _ = hidden(Command::new("cmd").args(["/C", &format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\"")])).spawn();
    }
    r
}
