//! Installer interface: a classic Windows window (native title bar, light
//! background, checkboxes, progress bar, buttons at the bottom right).
//!
//! The same window serves the installation and the uninstallation. Updates
//! never show it: the app updates itself.

use crate::{icon_px, install, install_dir, set, uninstall, Phase, Shared, APP, EXE, VERSION};
use eframe::egui::{self, vec2, Color32, FontId, Layout, Margin, RichText, Rounding, Stroke};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Size of the (non-resizable) window, in points.
pub const WINDOW: [f32; 2] = [480.0, 330.0];

/// Main text color.
const TEXT: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
/// Secondary text color (hints, paths, current step).
const TEXT2: Color32 = Color32::from_rgb(0x5F, 0x5F, 0x5F);
/// Accent color: primary button and progress bar (the Windows blue).
const BLUE: Color32 = Color32::from_rgb(0x00, 0x5F, 0xB8);
/// Error text color.
const RED: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);
/// Background of the button strip at the bottom.
const FOOTER: Color32 = Color32::from_rgb(0xF3, 0xF3, 0xF3);
/// Separator lines between the header, the content and the footer.
const LINE: Color32 = Color32::from_rgb(0xE0, 0xE0, 0xE0);

/// Loads Segoe UI from the system, so the window looks native. The fonts are
/// read from disk rather than embedded to keep the installer small; egui's
/// built-in font remains the fallback.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, fam) in [("segoe", "segoeui.ttf", egui::FontFamily::Proportional), ("semibold", "seguisb.ttf", egui::FontFamily::Name("bold".into()))] {
        if let Ok(data) = std::fs::read(Path::new(r"C:\Windows\Fonts").join(file)) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(data));
            fonts.families.entry(fam).or_default().insert(0, name.into());
        }
    }
    // the "bold" family falls back to the regular font if seguisb is missing
    // (egui panics on a font family that has no font at all)
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(egui::FontFamily::Name("bold".into())).or_default().extend(fallback);
    ctx.set_fonts(fonts);
}

/// Semibold text of the given size (titles).
fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, egui::FontFamily::Name("bold".into()))).color(TEXT)
}

/// Body text at the standard size.
fn text(t: impl Into<String>) -> RichText {
    RichText::new(t).size(13.0).color(TEXT)
}

/// Plain light theme, close to Windows dialog boxes.
fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.panel_fill = Color32::WHITE;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = BLUE;
    // Background of the progress bar and of the checkboxes.
    v.extreme_bg_color = Color32::from_rgb(0xE6, 0xE6, 0xE6);
    v.widgets.inactive.rounding = Rounding::same(4.0);
    v.widgets.hovered.rounding = Rounding::same(4.0);
    v.widgets.active.rounding = Rounding::same(4.0);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0xC8, 0xC8, 0xC8));
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0xFB, 0xFB, 0xFB);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xF0, 0xF0, 0xF0);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.button_padding = vec2(14.0, 5.0);
        s.spacing.item_spacing = vec2(8.0, 8.0);
    });
}

/// Footer button. `primary` gives the filled blue style of the default action.
fn button(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let b = if primary {
        egui::Button::new(RichText::new(label).size(13.0).color(Color32::WHITE)).fill(BLUE).stroke(Stroke::NONE)
    } else {
        egui::Button::new(RichText::new(label).size(13.0).color(TEXT))
    };
    // Same minimum size for every button so the row stays aligned.
    ui.add(b.min_size(vec2(96.0, 30.0)))
}

/// State of the installer window.
pub struct Setup {
    /// Uninstalling rather than installing.
    uninstall_mode: bool,
    /// Current step, shared with the worker thread.
    phase: Shared,
    /// "Create a Desktop shortcut" checkbox.
    desktop: bool,
    /// "Launch the app when done" checkbox.
    launch: bool,
    /// The app has already been launched (so it is launched only once).
    opened: bool,
    /// "Also delete my settings" checkbox (uninstall).
    wipe: bool,
    /// App icon shown in the header.
    icon: egui::TextureHandle,
    /// Preview build: shows a screen without installing anything.
    preview: bool,
}

impl Setup {
    /// Creates the window state for an installation or an uninstallation.
    pub fn new(cc: &eframe::CreationContext, uninstall_mode: bool) -> Self {
        setup_fonts(&cc.egui_ctx);
        style(&cc.egui_ctx);
        let n = 96;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon_px::icon_rgba(n));
        let icon = cc.egui_ctx.load_texture("icon", img, egui::TextureOptions::LINEAR);
        // Preview build only: shows a screen without installing anything.
        // CL_PREVIEW picks the screen ("working", "done", "failed").
        let (mut phase, mut preview) = (Phase::Welcome, false);
        if cfg!(feature = "preview") {
            preview = true;
            match std::env::var("CL_PREVIEW").unwrap_or_default().as_str() {
                "working" => phase = Phase::Working(0.62, "Copying ffmpeg.exe…".into()),
                "done" => phase = Phase::Done,
                "failed" => phase = Phase::Failed("Could not write to the installation folder.".into()),
                _ => {}
            }
        }
        Self { uninstall_mode, phase: Arc::new(Mutex::new(phase)), desktop: true, launch: true, opened: false, wipe: false, icon, preview }
    }

    /// Starts the installation or uninstallation on a worker thread, so the
    /// window keeps painting the progress.
    fn start(&self, ctx: &egui::Context) {
        if self.preview {
            return;
        }
        let (st, ctx, desktop, wipe, un) = (self.phase.clone(), Some(ctx.clone()), self.desktop, self.wipe, self.uninstall_mode);
        // Set here, before the thread exists, so the buttons disable immediately.
        set(&st, Phase::Working(0.0, "Preparing…".into()), &ctx);
        std::thread::spawn(move || {
            let r = if un { uninstall(&st, &ctx, wipe) } else { install(&st, &ctx, desktop) };
            if let Err(e) = r {
                set(&st, Phase::Failed(e), &ctx);
            }
        });
    }

    /// Launches the installed app (never in a preview build).
    fn open_app(&self) {
        if !self.preview {
            let _ = Command::new(install_dir().join(EXE)).spawn();
        }
    }
}

impl eframe::App for Setup {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // Work on a copy so the lock is not held while drawing.
        let phase = self.phase.lock().unwrap().clone();
        let busy = matches!(phase, Phase::Working(..));
        // No closing while files are being copied.
        if busy && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let close = || ctx.send_viewport_cmd(egui::ViewportCommand::Close);

        // ---- Bottom: buttons
        // The panels are declared before the central panel, as egui requires.
        egui::TopBottomPanel::bottom("buttons")
            .frame(egui::Frame::none().fill(FOOTER).inner_margin(Margin::symmetric(16.0, 12.0)).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                // Right-to-left layout: the first button declared is the rightmost.
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| match &phase {
                    Phase::Welcome => {
                        if button(ui, "Cancel", false).clicked() {
                            close();
                        }
                        let label = if self.uninstall_mode { "Uninstall" } else { "Install" };
                        if button(ui, label, true).clicked() {
                            self.start(ctx);
                        }
                    }
                    Phase::Working(..) => {
                        ui.add_enabled(false, egui::Button::new(RichText::new("Cancel").size(13.0)).min_size(vec2(96.0, 30.0)));
                    }
                    Phase::Done => {
                        if button(ui, "Finish", true).clicked() {
                            close();
                        }
                    }
                    Phase::Failed(_) => {
                        if button(ui, "Close", false).clicked() {
                            close();
                        }
                        if button(ui, "Retry", true).clicked() {
                            self.start(ctx);
                        }
                    }
                });
            });

        // ---- Top: icon, title, version
        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::none().fill(Color32::WHITE).inner_margin(Margin::symmetric(20.0, 16.0)).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new((self.icon.id(), vec2(40.0, 40.0))));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        let title = if self.uninstall_mode {
                            format!("Uninstalling {APP}")
                        } else {
                            format!("Installing {APP}")
                        };
                        ui.label(bold(title, 16.0));
                        ui.label(RichText::new(format!("Version {VERSION}")).size(12.0).color(TEXT2));
                    });
                });
            });

        // ---- Content
        egui::CentralPanel::default().frame(egui::Frame::none().fill(Color32::WHITE).inner_margin(Margin::symmetric(24.0, 18.0))).show(ctx, |ui| {
            match &phase {
                Phase::Welcome if self.uninstall_mode => {
                    ui.label(text(format!("{APP} will be removed from this computer.")));
                    ui.label(RichText::new("Your videos are kept in the Videos folder.").size(12.5).color(TEXT2));
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.wipe, text("Also delete my settings"));
                }
                Phase::Welcome => {
                    ui.label(text("Installation folder:"));
                    ui.label(RichText::new(install_dir().display().to_string()).size(12.5).color(TEXT2));
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.desktop, text("Create a Desktop shortcut"));
                    ui.checkbox(&mut self.launch, text(format!("Launch {APP} when done")));
                }
                Phase::Working(f, step) => {
                    ui.label(text(if self.uninstall_mode { "Uninstalling…" } else { "Installing…" }));
                    ui.add_space(6.0);
                    ui.add(egui::ProgressBar::new(*f).desired_height(14.0).fill(BLUE));
                    ui.add_space(4.0);
                    ui.label(RichText::new(step).size(12.5).color(TEXT2));
                    // Keep polling the shared phase while the worker runs.
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Phase::Done => {
                    let msg = if self.uninstall_mode { format!("{APP} has been uninstalled.") } else { format!("{APP} is installed.") };
                    ui.label(text(msg));
                    if !self.uninstall_mode {
                        ui.label(RichText::new("It starts with Windows and records your games by itself.").size(12.5).color(TEXT2));
                        // Launched as soon as the "done" screen appears, not
                        // when the user clicks Finish.
                        if self.launch && !self.opened {
                            self.opened = true;
                            self.open_app();
                        }
                    }
                }
                Phase::Failed(e) => {
                    ui.label(RichText::new("The operation failed.").size(13.0).color(RED));
                    ui.label(RichText::new(e).size(12.5).color(TEXT2));
                }
            }
        });
    }
}
