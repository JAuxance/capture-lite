//! Snapshot mode driver: puts the app into each screen to check, then takes a
//! picture of it.
//!
//! This is the `App` side of `crate::snapshot`: that module owns the scene list,
//! the progress state and the PNG writing; this one knows how to turn a scene
//! name into actual UI state (page, theme, dialogs, toasts) and paces the
//! screenshot requests frame by frame.

use super::*;
use crate::snapshot;

impl App {
    /// Advances snapshot mode by one frame: saves a screenshot if one just
    /// arrived, sets up the next scene, requests its screenshot once the UI has
    /// settled, and closes the window after the last scene. No-op outside
    /// snapshot mode.
    pub(super) fn snapshot_tick(&mut self, ctx: &egui::Context) {
        // Taken out of `self` so `set_scene` can borrow `self` mutably; put back
        // on every exit path below.
        let Some(mut s) = self.snap.take() else { return };
        let shots = snapshot::shots();
        // egui delivers the screenshot asynchronously, as an input event on a
        // later frame than the one that requested it.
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
            // All scenes done: release the player (and its FFmpeg process)
            // before asking the window to close.
            self.close_player();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            self.snap = Some(s);
            return;
        }
        if s.frames == 0 {
            self.set_scene(ctx, &shots[s.index]);
        }
        s.frames += 1;
        // Wait 40 frames so thumbnails load and entry animations finish before
        // the picture is taken.
        if s.frames == 40 && !s.requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            s.requested = true;
        }
        // Snapshot mode has no user input: keep the frames coming ourselves.
        ctx.request_repaint();
        self.snap = Some(s);
    }

    /// Resets the UI to a neutral state, then applies the scene called `name`
    /// (see `snapshot::DEFAULT` for the known names). A `light-` prefix renders
    /// the same scene with the light theme.
    fn set_scene(&mut self, ctx: &egui::Context, name: &str) {
        let light = name.starts_with("light-");
        let name = name.trim_start_matches("light-");
        theme::apply(ctx, !light);
        // Undo whatever the previous scene left behind.
        self.close_player();
        self.search.clear();
        self.coach.add = None;
        self.stats_edit = None;
        self.settings.sidebar_collapsed = name == "sidebar-collapsed";
        self.settings.tile_size = match name { "tiles-small" => 0, "tiles-large" => 2, _ => 1 };
        self.coll = Coll::All;
        self.view = View::Library;
        self.overlay_demo = None;
        match name {
            // A search that matches nothing shows the empty-library state
            // without touching the data.
            "library-empty" => self.search = "zzzz not found".into(),
            "player" => {
                if let Some(v) = self.videos.iter().find(|v| !v.recycled()).cloned() {
                    self.open_player(v);
                }
            }
            "dialog-follow" => self.coach.add = Some((String::new(), None)),
            "dialog-stats" => self.stats_edit = Some(self.settings.stats_link.clone()),
            "toast" => {
                // Sample messages: one regular toast and one error toast.
                self.toasts.clear();
                self.toast("Clip saved to the library.".into(), false);
                self.toast("Microphone unavailable: no input device.".into(), true);
            }
            // The players overlay of the game, with a sample game.
            "league-overlay" => self.overlay_demo = Some(super::league::overlay::demo()),
            // `league-<page>` (and `league-automation-<tab>`): a League client page.
            n if n.starts_with("league-") => {
                let rest = n.trim_start_matches("league-");
                let page = match rest {
                    r if r.starts_with("history") => super::league::Page::History,
                    r if r.starts_with("automation") => super::league::Page::Automation,
                    r if r.starts_with("toolkit") => super::league::Page::Toolkit,
                    _ => super::league::Page::Ongoing,
                };
                self.league.automation.tab = match rest {
                    "automation-select" => super::league::automation::Tab::Select,
                    "automation-champ" => super::league::automation::Tab::Champ,
                    "automation-misc" => super::league::automation::Tab::Misc,
                    _ => super::league::automation::Tab::Gameflow,
                };
                self.view = View::Client(page);
            }
            // `settings-<tab>`: the suffix picks the settings tab.
            n if n.starts_with("settings") => {
                self.open_settings();
                self.settings_tab = SettingsTab::from_snapshot(n.trim_start_matches("settings-"));
            }
            _ => {}
        }
    }
}
