//! Lecteur et capture côté joueur : export pour Discord, clip instantané,
//! codec d'enregistrement et allègement des vieilles parties.
//! (Périmètre de l'agent « Capture & export ».)

use super::*;
use crate::{discord, slim};
use std::sync::atomic::Ordering;

#[derive(Default)]
pub(super) struct ExportUi {
    /// Taille cible choisie (10 ou 20 Mo), gardée pendant la session.
    target_mb: u32,
    /// Export en cours : vidéo et suivi.
    job: Option<(String, Arc<discord::Job>)>,
    /// Dernier export terminé : vidéo et fichier créé.
    last: Option<(String, PathBuf)>,
}

impl ExportUi {
    fn target(&self) -> u32 {
        if self.target_mb == 20 { 20 } else { 10 }
    }
}

fn fmt_secs(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl App {
    /// Boutons de la barre d'outils du lecteur (vidéo locale, non recyclée).
    /// La barre est de droite à gauche : le premier ajouté est le plus à droite.
    pub(super) fn export_toolbar(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let c = p();
        let popup_id = ui.make_persistent_id("discord_export");
        let open = ui.memory(|m| m.is_popup_open(popup_id));
        let resp = theme::icon_button(ui, ic::DISCORD_LOGO, open, "Exporter pour Discord");
        if resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup_id));
        }

        // Avancement (un seul export à la fois, quelle que soit la vidéo ouverte).
        if let Some((_, job)) = &self.export.job {
            let job = job.clone();
            if theme::icon_button(ui, ic::X, false, "Annuler l'export").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            let f = job.progress.load(Ordering::Relaxed) as f32 / 10.0;
            ui.label(theme::secondary(format!("Discord {f:.0} %"), 12.0));
            ui.add(egui::Spinner::new().size(14.0));
        } else if let Some((_, path)) = self.export.last.clone().filter(|(u, _)| *u == v.uuid) {
            if theme::button(ui, Kind::Secondary, Some(ic::FOLDER_OPEN), "Afficher l'export")
                .on_hover_text("Export Discord dans l'Explorateur")
                .clicked()
            {
                util::reveal(&path.to_string_lossy());
            }
        }

        // Fenêtre de choix sous le bouton.
        let range = self.trim;
        let duration = match range {
            Some((a, b)) => b - a,
            None => pl.duration(),
        };
        let info = pl.info.clone();
        let fps = if info.nominal_fps > 0.0 { info.nominal_fps } else { info.fps };
        let busy = self.export.job.is_some();
        let mut start: Option<discord::Plan> = None;
        let target = &mut self.export.target_mb;
        egui::popup_below_widget(ui, popup_id, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
            ui.set_min_width(250.0);
            ui.label(theme::bold("Exporter pour Discord", 13.0));
            let what = if range.is_some() { "Sélection" } else { "Vidéo entière" };
            ui.label(theme::secondary(format!("{what} · {}", fmt_secs(duration)), 12.0));
            ui.add_space(6.0);
            let mut mb = if *target == 20 { 20 } else { 10 };
            ui.horizontal(|ui| {
                ui.label(theme::text("Taille max.", 12.5));
                if theme::segmented(ui, &mut mb, &[(10, "10 Mo"), (20, "20 Mo")]) {
                    *target = mb;
                }
            });
            ui.label(theme::secondary("10 Mo passe partout sans Nitro.", 11.0));
            ui.add_space(6.0);
            let plan = discord::plan(mb, duration, info.height, fps, info.has_audio);
            match plan {
                Ok(pl) => {
                    let mbps = format!("{:.1}", pl.video_kbps as f64 / 1000.0).replace('.', ",");
                    ui.label(theme::secondary(format!("H.264 · {}p · {} i/s · {mbps} Mb/s", pl.height, pl.fps), 12.0));
                }
                Err(n) => {
                    ui.label(RichText::new(format!("Trop long pour Discord : coupe un clip de moins de {n} s.")).size(12.0).color(c.red));
                }
            }
            ui.add_space(8.0);
            ui.add_enabled_ui(plan.is_ok() && !busy, |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::EXPORT), "Exporter").clicked() {
                    start = plan.ok();
                }
            });
            if busy {
                ui.label(theme::secondary("Un export est déjà en cours.", 11.0));
            }
        });

        if let Some(plan) = start {
            ui.memory_mut(|m| m.close_popup());
            let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else {
                self.toast("FFmpeg introuvable".into(), true);
                return;
            };
            let req = discord::Request {
                ff,
                src: PathBuf::from(&v.path),
                range,
                plan,
                target_mb: self.export.target(),
                encoder: self.settings.encoder.clone(),
                out_dir: self.settings.output_dir.join("Discord"),
                name: discord::file_name(&v.display_name()),
            };
            self.export.job = Some((v.uuid.clone(), discord::start(req, self.ctx.clone())));
            self.export.last = None;
        }
    }

    /// Appelé à chaque image (suivi des exports en cours).
    pub(super) fn export_tick(&mut self) {
        let Some((uuid, job)) = &self.export.job else { return };
        let res = job.result.lock().unwrap().take();
        let Some(res) = res else {
            self.ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let uuid = uuid.clone();
        self.export.job = None;
        match res {
            Ok((path, copied)) => {
                let msg = if copied {
                    "Copié : colle-le dans Discord (Ctrl+V)".to_string()
                } else {
                    format!("Export prêt : {}", path.display())
                };
                self.toast(msg, false);
                self.export.last = Some((uuid, path));
            }
            Err(e) if e == ffmpeg::STOPPED => self.toast("Export annulé".into(), false),
            Err(e) => self.toast(format!("Échec de l'export Discord : {e}"), true),
        }
    }
}

/// Réglages : codec, clip instantané, allègement (groupe ajouté sous « Vidéo »).
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, width: f32) {
    let hevc_list = ffmpeg::cached_hevc();
    let hevc_ok = hevc_list.is_some_and(|l| !l.is_empty());
    let codec_sub = match hevc_list {
        None => "Détection des encodeurs…",
        Some(_) if !hevc_ok => "Aucun encodeur HEVC sur ce PC : H.264 utilisé",
        Some(_) if d.codec == "hevc" => "≈ 35 % plus léger, même qualité",
        Some(_) => "Compatible partout",
    };
    theme::group(ui, "Enregistrement", None, width, |g| {
        g.row("Codec", Some(codec_sub), |ui| {
            let mut hevc = d.codec == "hevc";
            ui.add_enabled_ui(hevc_ok || hevc, |ui| {
                if theme::segmented(ui, &mut hevc, &[(false, "H.264"), (true, "HEVC")]) {
                    d.codec = if hevc { "hevc" } else { "h264" }.into();
                }
            });
        });
        let key = if d.hotkey_save_replay.trim().is_empty() { "Raccourci à choisir".to_string() } else { d.hotkey_save_replay.clone() };
        let sub = format!("{key} pendant un enregistrement garde les dernières secondes");
        g.row("Clip instantané", Some(&sub), |ui| {
            theme::toggle(ui, &mut d.instant_clip);
        });
        if d.instant_clip {
            g.row("Durée du clip", None, |ui| {
                theme::segmented(ui, &mut d.replay_secs, &[(15, "15 s"), (30, "30 s"), (60, "1 min"), (120, "2 min")]);
            });
        }
    });

    let st = slim::status();
    let mut foot = match st.done {
        0 => "Réencode en AV1 ou HEVC les vidéos non favorites, ≈ 2,5 × plus légères. Jamais pendant une partie.".to_string(),
        1 => format!("1 vidéo allégée, {} gagnés.", util::fmt_size(st.saved)),
        n => format!("{n} vidéos allégées, {} gagnés.", util::fmt_size(st.saved)),
    };
    if st.no_encoder && d.slim_after_days > 0 {
        foot = "Aucun encodeur AV1 ou HEVC utilisable sur ce PC.".into();
    }
    theme::group(ui, "Alléger les vieilles vidéos", Some(&foot), width, |g| {
        g.row("Après", None, |ui| {
            theme::segmented(ui, &mut d.slim_after_days, &[(0, "Jamais"), (7, "7 j"), (14, "14 j"), (30, "30 j"), (60, "60 j")]);
        });
        if let Some((name, f)) = st.current {
            let sub = format!("{} · {:.0} %", util::truncate(&name, 34), f as f32 / 10.0);
            g.row("En cours", Some(&sub), |ui| {
                ui.add(egui::Spinner::new().size(14.0));
            });
        }
    });
}
