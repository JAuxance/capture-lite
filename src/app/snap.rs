//! Mode photos : met l'app dans chaque écran à vérifier, puis le photographie.

use super::*;
use crate::snapshot;

impl App {
    pub(super) fn snapshot_tick(&mut self, ctx: &egui::Context) {
        let Some(mut s) = self.snap.take() else { return };
        let shots = snapshot::shots();
        let got = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = got {
            if let Some(name) = shots.get(s.index) {
                snapshot::save(name, &img);
            }
            s.index += 1;
            s.frames = 0;
            s.requested = false;
        }
        if s.index >= shots.len() {
            self.close_player();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            self.snap = Some(s);
            return;
        }
        if s.frames == 0 {
            self.set_scene(ctx, &shots[s.index]);
        }
        s.frames += 1;
        if s.frames == 40 && !s.requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            s.requested = true;
        }
        ctx.request_repaint();
        self.snap = Some(s);
    }

    fn set_scene(&mut self, ctx: &egui::Context, name: &str) {
        let light = name.starts_with("clair-");
        let name = name.trim_start_matches("clair-");
        theme::apply(ctx, !light);
        self.close_player();
        self.search.clear();
        self.coach.add = None;
        self.stats_edit = None;
        self.settings.sidebar_collapsed = name == "barre-repliee";
        self.settings.tile_size = match name { "cartes-petites" => 0, "cartes-grandes" => 2, _ => 1 };
        self.coll = Coll::All;
        self.view = View::Library;
        match name {
            "bibliotheque-vide" => self.search = "zzzz introuvable".into(),
            "lecteur" => {
                if let Some(v) = self.videos.iter().find(|v| !v.recycled()).cloned() {
                    self.open_player(v);
                }
            }
            "dialogue-suivre" => self.coach.add = Some((String::new(), None)),
            "dialogue-stats" => self.stats_edit = Some(self.settings.stats_link.clone()),
            "notification" => {
                self.toasts.clear();
                self.toast("Clip enregistré dans la bibliothèque.".into(), false);
                self.toast("Micro indisponible : aucun périphérique d'entrée.".into(), true);
            }
            n if n.starts_with("reglages") => {
                self.open_settings();
                self.settings_tab = SettingsTab::from_snapshot(n.trim_start_matches("reglages-"));
            }
            _ => {}
        }
    }
}
