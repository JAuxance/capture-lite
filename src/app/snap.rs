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
        self.settings.sidebar_collapsed = name == "sidebar-collapsed";
        self.settings.tile_size = match name { "tiles-small" => 0, "tiles-large" => 2, _ => 1 };
        self.coll = Coll::All;
        self.view = View::Library;
        self.overlay_demo = None;
        self.loading_demo = false;
        match name {
            // A search that matches nothing shows the empty-library state
            // without touching the data.
            "library-empty" => self.search = "zzzz not found".into(),
            // Paused, the control bar stays over the video; so it does while
            // trimming.
            "player" | "player-paused" | "player-trim" => {
                if let Some(v) = self.videos.iter().find(|v| !v.recycled()).cloned() {
                    self.open_player(v);
                }
                if let (Some(pl), true) = (self.player.as_mut(), name != "player") {
                    let at = pl.duration() / 3.0;
                    pl.seek(at);
                    pl.set_paused(true);
                    self.trim = (name == "player-trim").then_some((at, at * 1.5));
                }
            }
            "dialog-follow" => self.coach.add = Some((String::new(), false, None)),
            "toast" => {
                // Sample messages: one regular toast and one error toast.
                self.toasts.clear();
                self.toast("Clip saved to the library.".into(), false);
                self.toast("Microphone unavailable: no input device.".into(), true);
            }
            // The players overlay of the game, with a sample game.
            "league-overlay" => self.overlay_demo = Some(super::league::overlay::demo()),
            // The same game as stats inside the loading screen cards.
            "league-loading" => {
                self.overlay_demo = Some(super::league::overlay::demo());
                self.loading_demo = true;
            }
            // `league-<page>[-<tab>]`: a page of the League section, on one of its tabs.
            n if n.starts_with("league-") => {
                use super::league::{assistant, automation, ongoing, toolkit, Page};
                let rest = n.trim_start_matches("league-");
                let page = match rest {
                    r if r.starts_with("history") => Page::History,
                    r if r.starts_with("assistant") => Page::Assistant,
                    r if r.starts_with("automation") => Page::Automation,
                    r if r.starts_with("toolkit") => Page::Toolkit,
                    _ => Page::Ongoing,
                };
                self.league.ongoing.tab = if rest == "ongoing-settings" { ongoing::Tab::Settings } else { ongoing::Tab::Players };
                self.league.assistant.tab = match rest {
                    "assistant-alerts" => assistant::Tab::Alerts,
                    "assistant-game" => assistant::Tab::Game,
                    _ => assistant::Tab::Overlays,
                };
                self.league.automation.tab = match rest {
                    "automation-select" => automation::Tab::Select,
                    "automation-champ" => automation::Tab::Champ,
                    "automation-misc" => automation::Tab::Misc,
                    _ => automation::Tab::Gameflow,
                };
                self.league.toolkit.tab = match rest {
                    "toolkit-queue" => toolkit::Tab::Queue,
                    "toolkit-champ" => toolkit::Tab::Champ,
                    "toolkit-profile" => toolkit::Tab::Profile,
                    "toolkit-friends" => toolkit::Tab::Friends,
                    "toolkit-rewards" => toolkit::Tab::Rewards,
                    _ => toolkit::Tab::Client,
                };
                // The match details dialog, on a sample game.
                self.league.ongoing.close_details();
                if rest == "details" {
                    ongoing::demo_details(&mut self.league.ongoing);
                }
                // `-demo`: a sample game or player in place of the client's.
                ongoing::set_demo(&mut self.league.ongoing, rest == "ongoing-demo");
                self.league.history.set_demo(rest == "history-demo");
                self.open_client(page);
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
