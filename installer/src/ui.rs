//! Interface de l'installeur : fenêtre Windows classique (barre de titre
//! native, fond clair, cases à cocher, barre de progression, boutons en bas
//! à droite).

use crate::{has_desktop_lnk, icon_px, install, install_dir, set, uninstall, Phase, Shared, APP, EXE, VERSION};
use eframe::egui::{self, vec2, Color32, FontId, Layout, Margin, RichText, Rounding, Stroke};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WINDOW: [f32; 2] = [480.0, 330.0];

const TEXT: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
const TEXT2: Color32 = Color32::from_rgb(0x5F, 0x5F, 0x5F);
const BLUE: Color32 = Color32::from_rgb(0x00, 0x5F, 0xB8);
const RED: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);
const FOOTER: Color32 = Color32::from_rgb(0xF3, 0xF3, 0xF3);
const LINE: Color32 = Color32::from_rgb(0xE0, 0xE0, 0xE0);

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, fam) in [("segoe", "segoeui.ttf", egui::FontFamily::Proportional), ("semibold", "seguisb.ttf", egui::FontFamily::Name("bold".into()))] {
        if let Ok(data) = std::fs::read(Path::new(r"C:\Windows\Fonts").join(file)) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(data));
            fonts.families.entry(fam).or_default().insert(0, name.into());
        }
    }
    // la famille « bold » retombe sur la police normale si seguisb manque
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(egui::FontFamily::Name("bold".into())).or_default().extend(fallback);
    ctx.set_fonts(fonts);
}

fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, egui::FontFamily::Name("bold".into()))).color(TEXT)
}

fn text(t: impl Into<String>) -> RichText {
    RichText::new(t).size(13.0).color(TEXT)
}

/// Thème clair sobre, proche des boîtes de dialogue de Windows.
fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.panel_fill = Color32::WHITE;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = BLUE;
    // Fond de la barre de progression et des cases.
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

fn button(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let b = if primary {
        egui::Button::new(RichText::new(label).size(13.0).color(Color32::WHITE)).fill(BLUE).stroke(Stroke::NONE)
    } else {
        egui::Button::new(RichText::new(label).size(13.0).color(TEXT))
    };
    ui.add(b.min_size(vec2(96.0, 30.0)))
}

pub struct Setup {
    uninstall_mode: bool,
    phase: Shared,
    desktop: bool,
    launch: bool,
    opened: bool,
    wipe: bool,
    icon: egui::TextureHandle,
    preview: bool,
    /// Mise à jour lancée par l'app : démarre seule, relance l'app, se ferme.
    update_mode: bool,
    done_at: Option<Instant>,
}

impl Setup {
    pub fn new(cc: &eframe::CreationContext, uninstall_mode: bool) -> Self {
        setup_fonts(&cc.egui_ctx);
        style(&cc.egui_ctx);
        let n = 96;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon_px::icon_rgba(n));
        let icon = cc.egui_ctx.load_texture("icon", img, egui::TextureOptions::LINEAR);
        // Build d'aperçu uniquement : affiche un écran sans rien installer.
        let (mut phase, mut preview) = (Phase::Welcome, false);
        if cfg!(feature = "preview") {
            preview = true;
            let pv = std::env::var("CL_PREVIEW").unwrap_or_default();
            match pv.trim_start_matches("update-") {
                "working" => phase = Phase::Working(0.62, "Copie de ffmpeg.exe…".into()),
                "done" => phase = Phase::Done,
                "failed" => phase = Phase::Failed("Impossible d'écrire dans le dossier d'installation.".into()),
                _ => {}
            }
        }
        let update_mode = preview && std::env::var("CL_PREVIEW").is_ok_and(|v| v.starts_with("update-"));
        Self { uninstall_mode, phase: Arc::new(Mutex::new(phase)), desktop: true, launch: true, opened: false, wipe: false, icon, preview, update_mode, done_at: None }
    }

    pub fn new_update(cc: &eframe::CreationContext) -> Self {
        let mut s = Self::new(cc, false);
        s.update_mode = true;
        s.desktop = has_desktop_lnk();
        s.start(&cc.egui_ctx);
        s
    }

    fn start(&self, ctx: &egui::Context) {
        if self.preview {
            return;
        }
        let (st, ctx, desktop, wipe, un) = (self.phase.clone(), Some(ctx.clone()), self.desktop, self.wipe, self.uninstall_mode);
        set(&st, Phase::Working(0.0, "Préparation…".into()), &ctx);
        std::thread::spawn(move || {
            let r = if un { uninstall(&st, &ctx, wipe) } else { install(&st, &ctx, desktop) };
            if let Err(e) = r {
                set(&st, Phase::Failed(e), &ctx);
            }
        });
    }

    fn open_app(&self) {
        if !self.preview {
            let _ = Command::new(install_dir().join(EXE)).spawn();
        }
    }
}

impl eframe::App for Setup {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let phase = self.phase.lock().unwrap().clone();
        let busy = matches!(phase, Phase::Working(..));
        // Pas de fermeture pendant la copie des fichiers.
        if busy && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let close = || ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        if self.update_mode {
            match &phase {
                // Relance aussi après un échec : l'ancienne version reste en place.
                Phase::Done | Phase::Failed(_) if !self.opened => {
                    self.opened = true;
                    self.open_app();
                    if matches!(phase, Phase::Done) {
                        self.done_at = Some(Instant::now());
                    }
                }
                _ => {}
            }
            if let Some(t) = self.done_at {
                if t.elapsed() >= Duration::from_millis(2500) {
                    close();
                }
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }

        // ---- Bas : boutons
        egui::TopBottomPanel::bottom("buttons")
            .frame(egui::Frame::none().fill(FOOTER).inner_margin(Margin::symmetric(16.0, 12.0)).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| match &phase {
                    Phase::Welcome => {
                        if button(ui, "Annuler", false).clicked() {
                            close();
                        }
                        let label = if self.uninstall_mode { "Désinstaller" } else { "Installer" };
                        if button(ui, label, true).clicked() {
                            self.start(ctx);
                        }
                    }
                    Phase::Working(..) if self.update_mode => {
                        ui.add_space(30.0);
                    }
                    Phase::Working(..) => {
                        ui.add_enabled(false, egui::Button::new(RichText::new("Annuler").size(13.0)).min_size(vec2(96.0, 30.0)));
                    }
                    Phase::Done => {
                        if button(ui, "Terminer", true).clicked() {
                            close();
                        }
                    }
                    Phase::Failed(_) if self.update_mode => {
                        if button(ui, "Fermer", true).clicked() {
                            close();
                        }
                    }
                    Phase::Failed(_) => {
                        if button(ui, "Fermer", false).clicked() {
                            close();
                        }
                        if button(ui, "Réessayer", true).clicked() {
                            self.start(ctx);
                        }
                    }
                });
            });

        // ---- Haut : icône, titre, version
        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::none().fill(Color32::WHITE).inner_margin(Margin::symmetric(20.0, 16.0)).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new((self.icon.id(), vec2(40.0, 40.0))));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        let title = if self.update_mode {
                            format!("Mise à jour de {APP}")
                        } else if self.uninstall_mode {
                            format!("Désinstallation de {APP}")
                        } else {
                            format!("Installation de {APP}")
                        };
                        ui.label(bold(title, 16.0));
                        ui.label(RichText::new(format!("Version {VERSION}")).size(12.0).color(TEXT2));
                    });
                });
            });

        // ---- Contenu
        egui::CentralPanel::default().frame(egui::Frame::none().fill(Color32::WHITE).inner_margin(Margin::symmetric(24.0, 18.0))).show(ctx, |ui| {
            match &phase {
                Phase::Welcome if self.uninstall_mode => {
                    ui.label(text(format!("{APP} va être supprimé de cet ordinateur.")));
                    ui.label(RichText::new("Tes vidéos sont conservées dans le dossier Vidéos.").size(12.5).color(TEXT2));
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.wipe, text("Supprimer aussi mes réglages"));
                }
                Phase::Welcome => {
                    ui.label(text("Dossier d'installation :"));
                    ui.label(RichText::new(install_dir().display().to_string()).size(12.5).color(TEXT2));
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.desktop, text("Créer un raccourci sur le Bureau"));
                    ui.checkbox(&mut self.launch, text(format!("Lancer {APP} à la fin")));
                }
                Phase::Working(f, step) => {
                    let label = if self.update_mode {
                        format!("{APP} s'est fermé pour installer sa mise à jour.")
                    } else if self.uninstall_mode {
                        "Désinstallation en cours…".into()
                    } else {
                        "Installation en cours…".into()
                    };
                    ui.label(text(label));
                    if self.update_mode {
                        ui.label(RichText::new("Il se rouvre tout seul dans quelques secondes.").size(12.5).color(TEXT2));
                    }
                    ui.add_space(6.0);
                    ui.add(egui::ProgressBar::new(*f).desired_height(14.0).fill(BLUE));
                    ui.add_space(4.0);
                    ui.label(RichText::new(step).size(12.5).color(TEXT2));
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Phase::Done if self.update_mode => {
                    ui.label(text(format!("{APP} est à jour (version {VERSION}).")));
                    ui.label(RichText::new(format!("Réouverture de {APP}…")).size(12.5).color(TEXT2));
                }
                Phase::Done => {
                    let msg = if self.uninstall_mode { format!("{APP} a été désinstallé.") } else { format!("{APP} est installé.") };
                    ui.label(text(msg));
                    if !self.uninstall_mode {
                        ui.label(RichText::new("Il se lance avec Windows et enregistre tes parties tout seul.").size(12.5).color(TEXT2));
                        if self.launch && !self.opened {
                            self.opened = true;
                            self.open_app();
                        }
                    }
                }
                Phase::Failed(e) if self.update_mode => {
                    ui.label(RichText::new("La mise à jour a échoué.").size(13.0).color(RED));
                    ui.label(RichText::new(e).size(12.5).color(TEXT2));
                    ui.label(RichText::new(format!("{APP} a été rouvert dans sa version précédente.")).size(12.5).color(TEXT2));
                }
                Phase::Failed(e) => {
                    ui.label(RichText::new("L'opération a échoué.").size(13.0).color(RED));
                    ui.label(RichText::new(e).size(12.5).color(TEXT2));
                }
            }
        });
    }
}
