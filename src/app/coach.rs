//! Coach mode UI: the settings section and access requests (player side), and
//! the sidebar and library of a followed player (coach side).
//!
//! The networking lives in `crate::remote`: `host` serves this machine's videos
//! to accepted coaches, `client::Session` is the coach's link to one player.
//! Both report back through `CoachEvent`s, handled in `App::coach_event`.

use super::*;
use crate::remote::client::Status as Link;
use crate::remote::host::Decision;
use crate::remote::CoachEvent;
use crate::i18n::{tr, trf};

/// Coach mode state kept on `App`, for both roles at once (a user can be
/// coached and coach someone else).
#[derive(Default)]
pub(super) struct CoachUi {
    /// Coach side: the player currently followed.
    pub(super) remote: Option<Arc<client::Session>>,
    /// Coach side: the followed player's library, as last received.
    pub(super) videos: Vec<VideoRow>,
    /// Coach side: game events (kills, deaths…) of the followed player's videos.
    pub(super) events: Vec<GameEvent>,
    /// Last link status seen, to react only to actual changes.
    last_status: Option<Link>,
    /// Player side: access requests waiting for an answer, as (id, name, mutual).
    requests: Vec<(String, String, bool)>,
    /// Player side: coaches connected right now, as (id, name).
    sessions: Vec<(String, String)>,
    /// Player side: coaches accepted for good, as (id, name).
    pub(super) allowed: Vec<(String, String)>,
    /// Coach side: players already followed (history), as (id, name).
    peers: Vec<(String, String)>,
    /// This machine's own code, the one a player gives to a coach.
    pub(super) code: String,
    /// "Follow a player" dialog: (code typed, two-way sharing, error if any).
    pub(super) add: Option<(String, bool, Option<String>)>,
    /// "Rename" dialog: (player id, name typed).
    rename: Option<(String, String)>,
    /// The "change my code" button is waiting for confirmation.
    confirm_reset: bool,
}

/// What the settings section displays (a snapshot, so the section can be
/// drawn without borrowing `App`).
pub(super) struct SettingsInfo {
    /// This machine's code.
    pub(super) code: String,
    /// Coaches connected right now, as (id, name).
    sessions: Vec<(String, String)>,
    /// Coaches accepted for good, as (id, name).
    allowed: Vec<(String, String)>,
    /// Show Confirm/Cancel instead of the "Change" button.
    confirm_reset: bool,
}

/// What the user did in the settings section or a sidebar menu; applied by
/// `App::coach_apply` once the UI closure has returned.
pub(super) enum Action {
    /// Copy my code to the clipboard.
    Copy,
    /// Ask for confirmation before changing the code.
    AskReset,
    /// Change the code: new identity, every coach loses access.
    Reset,
    /// Abandon the code change.
    CancelReset,
    /// Disconnect the coach with this id (they may reconnect).
    Disconnect(String),
    /// Remove this coach from the accepted list and disconnect them.
    Revoke(String),
}

/// Shortens a long code or identity to "first 8…last 6" for display. Codes are
/// ASCII, so slicing by byte is safe.
fn short_code(code: &str) -> String {
    if code.len() > 16 {
        format!("{}…{}", &code[..8], &code[code.len() - 6..])
    } else {
        code.to_string()
    }
}

/// "Coaching" section of the settings. Returns the actions to apply afterwards
/// (the closure cannot borrow `App` mutably).
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, info: &SettingsInfo, width: f32) -> Vec<Action> {
    let mut out = Vec::new();
    let footer = trf("The coach watches your videos from their own {app}, read-only, without downloading them. Your PC must stay on with {app} open.", &[("app", &util::APP_NAME)]);
    theme::group(ui, tr("Coaching"), Some(&footer), width, |g| {
        g.row(tr("Let a coach see my videos"), Some(tr("You approve each new coach")), |ui| {
            theme::toggle(ui, &mut d.coach_enabled);
        });
        g.row(tr("Display name"), None, |ui| {
            ui.add(egui::TextEdit::singleline(&mut d.display_name).hint_text(tr("Your nickname")).desired_width(180.0).char_limit(40));
        });
        if d.coach_enabled {
            g.row(tr("Pause during my games"), Some(tr("The coach's playback costs the game very little, but uses your upload bandwidth")), |ui| {
                theme::toggle(ui, &mut d.coach_pause_in_game);
            });
            let sub = short_code(&info.code);
            g.row(tr("My code"), Some(&sub), |ui| {
                if info.confirm_reset {
                    if theme::button(ui, Kind::Destructive, None, tr("Confirm")).clicked() {
                        out.push(Action::Reset);
                    }
                    if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                        out.push(Action::CancelReset);
                    }
                } else {
                    if theme::button(ui, Kind::Secondary, None, tr("Change")).on_hover_text(tr("New code: the old one and the accepted coaches stop working")).clicked() {
                        out.push(Action::AskReset);
                    }
                    if theme::button(ui, Kind::Primary, Some(ic::COPY), tr("Copy")).clicked() {
                        out.push(Action::Copy);
                    }
                }
            });
        }
        for (id, name) in &info.sessions {
            g.row(name, Some(tr("Watching your videos")), |ui| {
                if theme::button(ui, Kind::Destructive, None, tr("Disconnect")).clicked() {
                    out.push(Action::Disconnect(id.clone()));
                }
            });
        }
        for (id, name) in &info.allowed {
            g.row(name, Some(tr("Always accepted")), |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Remove")).clicked() {
                    out.push(Action::Revoke(id.clone()));
                }
            });
        }
    });
    out
}

/// Modal dialog centered over a dimming veil (same style as the stats link
/// dialog). `id` must be unique per dialog: it keys both the egui areas and
/// the appear animation.
pub(super) fn sheet(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    // The veil sits on the Foreground layer and swallows clicks, so nothing
    // underneath can be used while the dialog is open.
    egui::Area::new(egui::Id::new((id, "veil"))).order(egui::Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
        let r = ctx.screen_rect();
        ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((110.0 * theme::anim::appear(ctx, egui::Id::new((id, "dlg")))) as u8));
        ui.allocate_rect(r, Sense::click());
    });
    // The sheet goes one layer higher (Tooltip) and slides up 14 px while it
    // fades in.
    egui::Area::new(egui::Id::new((id, "sheet"))).order(egui::Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - theme::anim::appear(ctx, egui::Id::new((id, "dlg")))))).show(ctx, |ui| {
        theme::popup_frame()
            .multiply_with_opacity(theme::anim::appear(ctx, egui::Id::new((id, "dlg"))))
            .show(ui, |ui| {
                ui.multiply_opacity(theme::anim::appear(ctx, egui::Id::new((id, "dlg"))));
                ui.set_width(width);
                add(ui);
            });
    });
}

impl App {
    /// One of the Coach dialogs is open.
    pub(super) fn coach_modal_open(&self) -> bool {
        !self.coach.requests.is_empty() || self.coach.add.is_some() || self.coach.rename.is_some()
    }

    /// Game events to use for a video: the followed player's or my own.
    pub(super) fn events_for(&self, v: &VideoRow) -> &[GameEvent] {
        if is_remote(v) {
            &self.coach.events
        } else {
            &self.events
        }
    }

    /// Title of the current collection; for the remote one, the player's name.
    pub(super) fn coll_title(&self) -> String {
        match (&self.coll, &self.coach.remote) {
            (Coll::Remote, Some(s)) => self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone()),
            (c, _) => c.title(),
        }
    }

    /// Display name of a followed player (the one chosen by the coach, if any).
    fn peer_name(&self, id: &str) -> Option<String> {
        self.coach.peers.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone())
    }

    /// My display name, falling back to the app name when none is set.
    fn my_name(&self) -> String {
        let n = self.settings.display_name.trim();
        if n.is_empty() { util::APP_NAME.into() } else { n.to_string() }
    }

    /// Handle the network threads use to send `CoachEvent`s back to the UI.
    pub(super) fn notify(&self) -> remote::Notify {
        remote::Notify(self.shared.lock().unwrap().events_tx())
    }

    /// Loads the coach state at startup and starts the host if enabled.
    pub(super) fn coach_init(&mut self) {
        self.coach.peers = self.db.coach_peers();
        self.coach.allowed = self.db.coaches_allowed();
        self.coach.allowed = self.db.coaches_allowed();
        self.coach.code = remote::my_code();
        self.coach_configure();
        self.coaching_reload();
    }

    /// At least one coach is accepted for good (a review can be requested).
    pub(super) fn has_allowed_coach(&self) -> bool {
        !self.coach.allowed.is_empty()
    }

    /// Display name of the followed player.
    pub(super) fn remote_name(&self) -> String {
        match &self.coach.remote {
            Some(s) => self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone()),
            None => tr("Player").into(),
        }
    }

    /// My name, as the author of the notes written here.
    pub(super) fn author_name(&self) -> String {
        self.my_name()
    }

    /// Pushes the Coach settings (enabled, name, pause in game) to the host.
    pub(super) fn coach_configure(&mut self) {
        host::configure(self.notify(), self.settings.coach_enabled, &self.my_name());
        host::set_pause_in_game(self.settings.coach_pause_in_game);
    }

    /// Handles an event coming from the network threads (host or client side).
    pub(super) fn coach_event(&mut self, ev: CoachEvent) {
        match ev {
            CoachEvent::Request { id, name, mutual } => {
                if !self.coach.requests.iter().any(|(i, _, _)| *i == id) {
                    self.coach.requests.push((id, name, mutual));
                }
                // Window in the background: bring it up, except during a game (the
                // request then waits for the end of the game, or expires).
                if !window::is_visible() && !window::hidden_for_game() {
                    window::show();
                }
            }
            CoachEvent::RequestClosed { id } => {
                self.coach.requests.retain(|(i, _, _)| *i != id);
                self.live_request_closed(&id);
            }
            CoachEvent::ReviewChanged { video, by, done } => {
                self.reviews = self.db.reviews();
                self.coaching_reload(); // the review request is now closed
                if done {
                    let title = self.videos.iter().find(|v| v.uuid == video).map(|v| self.title_of(v)).unwrap_or_default();
                    self.toast(trf("{by} finished reviewing \"{title}\"", &[("by", &by), ("title", &title)]), false);
                }
            }
            CoachEvent::NotesChanged { video, by } => self.coaching_notes_event(video, by),
            CoachEvent::HomeworkJudged { video } => {
                self.reviews = self.db.reviews();
                self.coaching_notes_event(video, None);
            }
            CoachEvent::LiveRequest { id, name, uuid } => self.live_request(id, name, uuid),
            CoachEvent::ReviewAsked { from, video, title, question } => self.review_asked(from, video, title, question),
            CoachEvent::Live { from, m } => self.live_event(from, m),
            CoachEvent::SessionsChanged => {
                self.coach.sessions = host::sessions();
                self.coach.allowed = self.db.coaches_allowed();
                self.coach.peers = self.db.coach_peers();
            }
            CoachEvent::RemoteChanged => {
                self.remote_changed();
                self.live_check_link();
            }
            CoachEvent::AnnotationsChanged { video, by } => {
                self.ann.annotated = self.db.annotated_videos();
                if self.player_video.as_ref().is_some_and(|v| v.uuid == video && !is_remote(v)) {
                    self.load_annotations();
                }
                // Only one notification per video and per session; none while watching
                // the coach draw live.
                let watching = self.live.as_ref().is_some_and(|l| l.uuid == video);
                if let Some(name) = by.filter(|_| !watching) {
                    if self.ann.notified.insert(video.clone()) {
                        let title = self.videos.iter().find(|v| v.uuid == video).map(|v| self.title_of(v)).unwrap_or_default();
                        self.toast(trf("{name} is annotating \"{title}\"", &[("name", &name), ("title", &title)]), false);
                    }
                }
            }
        }
    }

    /// Coach side: the session to the followed player changed (library, notes or
    /// link status).
    fn remote_changed(&mut self) {
        let Some(s) = self.coach.remote.clone() else { return };
        let status = s.status();
        self.coach.videos = s.rows();
        self.coach.events = s.events();
        self.video_meta.borrow_mut().clear();
        self.coach.peers = self.db.coach_peers();
        self.coach.allowed = self.db.coaches_allowed();
        if self.player_video.as_ref().is_some_and(is_remote) {
            // Video moved to the trash by the player: stop showing it.
            let gone = status == Link::Connected
                && self.player_video.as_ref().is_some_and(|v| !self.coach.videos.iter().any(|r| r.uuid == v.uuid));
            if gone {
                self.close_player();
                self.toast(tr("The player removed this video").into(), false);
            } else {
                self.load_annotations();
                if let Some(uuid) = self.player_video.as_ref().map(|v| v.uuid.clone()) {
                    self.notes_changed(&uuid);
                }
            }
        }
        // Everything below only runs when the link status actually changes.
        if self.coach.last_status.as_ref() == Some(&status) {
            return;
        }
        self.coach.last_status = Some(status.clone());
        if matches!(status, Link::Connected | Link::Connecting | Link::Waiting) {
            return;
        }
        // 1.6.0 offline: a downloaded video keeps playing without the player.
        if self.player_video.as_ref().is_some_and(|v| is_remote(v) && !self.offline_playable(v)) {
            self.close_player();
        }
        // 1.6.0 offline: automatic reconnections stay silent.
        if (self.coll != Coll::Remote || self.view != View::Library) && !self.inbox_quiet(&s.id) {
            let name = self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone());
            self.toast(trf("{name}: {status}", &[("name", &name), ("status", &status.label())]), true);
        }
    }

    /// Follows the player whose code is given (or reconnects to them).
    pub(super) fn follow(&mut self, code: &str) -> Result<(), String> {
        self.follow_with(code, false)
    }

    /// Follows the player whose code is given, optionally requesting two-way
    /// sharing (enables our own host if needed and pre-allows the peer).
    fn follow_with(&mut self, code: &str, mutual: bool) -> Result<(), String> {
        let id = remote::parse_code(code).map(|k| remote::id_string(&k)).ok_or(tr("Invalid code"))?;
        if id == remote::my_code() {
            return Err(tr("That's your own code").into());
        }
        if mutual {
            if !self.settings.coach_enabled {
                self.settings.coach_enabled = true;
                self.draft.coach_enabled = true;
                let _ = self.db.save_settings(&self.settings);
                self.coach_configure();
            }
            let _ = self.db.allow_coach(&id, &short_code(&id));
            self.coach.allowed = self.db.coaches_allowed();
        }
        // Already following this player over a live link: just show the library
        // (unless two-way sharing was just requested, which needs a fresh Hello).
        if !mutual {
            if let Some(s) = &self.coach.remote {
                if s.id == id && !matches!(s.status(), Link::Lost | Link::Failed(_) | Link::Refused | Link::NoAnswer) {
                    self.go_collection(Coll::Remote);
                    return Ok(());
                }
            }
        }
        // Session already opened by the students' inbox (downloads): reuse it.
        let s = match (!mutual).then(|| self.inbox_take_session(&id)).flatten() {
            Some(s) => s,
            None if mutual => client::connect_mutual(code, self.my_name(), self.notify())?,
            None => client::connect(code, self.my_name(), self.notify())?,
        };
        self.drop_remote();
        self.coach.remote = Some(s);
        self.search.clear();
        self.go_collection(Coll::Remote);
        Ok(())
    }

    /// Lets go of the followed player and of everything loaded from them.
    fn drop_remote(&mut self) {
        if let Some(s) = self.coach.remote.take() {
            // The students' inbox may keep it (downloads in progress).
            self.inbox_release_session(s);
        }
        if self.player_video.as_ref().is_some_and(is_remote) {
            self.close_player();
        }
        self.coach.videos.clear();
        self.coach.events.clear();
        self.coach.last_status = None;
        // Remote thumbnails are cached under keys starting with "r:".
        self.thumbs.retain(|k, _| !k.starts_with("r:"));
    }

    /// Stops following and goes back to the local library.
    fn stop_following(&mut self) {
        self.drop_remote();
        self.go_collection(Coll::All);
    }

    /// Snapshot of what the settings section needs.
    pub(super) fn coach_settings_info(&self) -> SettingsInfo {
        SettingsInfo {
            code: self.coach.code.clone(),
            sessions: self.coach.sessions.clone(),
            allowed: self.coach.allowed.clone(),
            confirm_reset: self.coach.confirm_reset,
        }
    }

    /// Applies the actions returned by the settings section or the sidebar.
    pub(super) fn coach_apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Copy => {
                    self.ctx.copy_text(self.coach.code.clone());
                    self.toast(tr("Code copied: send it to your coach").into(), false);
                }
                Action::AskReset => self.coach.confirm_reset = true,
                Action::CancelReset => self.coach.confirm_reset = false,
                Action::Reset => {
                    self.coach.confirm_reset = false;
                    host::disconnect_all();
                    let _ = self.db.revoke_all_coaches();
                    remote::reset_identity();
                    self.coach.code = remote::my_code();
                    self.coach.allowed.clear();
                    if self.settings.coach_enabled {
                        // New identity: restart the endpoint with it, off the UI thread.
                        std::thread::spawn(|| {
                            let _ = remote::endpoint();
                        });
                    }
                    self.toast(tr("New code created. The old one no longer works.").into(), false);
                }
                Action::Disconnect(id) => host::disconnect(&id),
                Action::Revoke(id) => {
                    let _ = self.db.revoke_coach(&id);
                    host::disconnect(&id);
                    self.coach.allowed = self.db.coaches_allowed();
                }
            }
        }
    }

    // ---------------------------------------------------------------- Sidebar

    /// Sidebar section of Coach mode: the followed players. The coaches who
    /// follow the user are managed in Settings › Coaching only (the status card
    /// says when one is watching).
    pub(super) fn coach_sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(12.0);
        side_header(ui, tr("Coaching"));
        let current = self.coach.remote.as_ref().map(|s| s.id.clone());
        // Menu choices are collected and applied after the loop, which iterates
        // over a clone of the peers.
        let mut forget = None;
        let mut open = None;
        let mut rename = None;
        let mut profile = false;
        let badges = self.review_badges();
        for (id, name) in self.coach.peers.clone() {
            let sel = matches!(self.view, View::Library | View::Player) && self.coll == Coll::Remote && current.as_deref() == Some(id.as_str());
            let resp = side_item(ui, ic::USER, &name, None, sel);
            let asks = badges.get(&id).copied().unwrap_or(0);
            let resp = if asks > 0 {
                request_badge(ui, resp.rect, asks);
                resp.on_hover_text(if asks > 1 { trf("{asks} review requests", &[("asks", &asks)]) } else { tr("1 review request").into() })
            } else {
                resp
            };
            if resp.clicked() {
                open = Some(id.clone());
            }
            let following = current.as_deref() == Some(id.as_str());
            resp.context_menu(|ui| {
                theme::menu_style(ui);
                if following && ui.button(tr("Player profile")).clicked() {
                    profile = true;
                    ui.close_menu();
                }
                if ui.button(tr("Rename…")).clicked() {
                    rename = Some((id.clone(), name.clone()));
                    ui.close_menu();
                }
                if ui.button(tr("Forget this player")).clicked() {
                    forget = Some(id.clone());
                    ui.close_menu();
                }
            });
        }
        if side_item(ui, ic::PLUS, tr("Follow a player"), None, false).clicked() {
            self.coach.add = Some((String::new(), false, None));
        }
        if let Some(id) = open {
            if let Err(e) = self.follow(&id) {
                self.toast(e, true);
            }
        }
        if rename.is_some() {
            self.coach.rename = rename;
        }
        if profile {
            self.open_profile();
        }
        if let Some(id) = forget {
            if current.as_deref() == Some(id.as_str()) {
                self.stop_following();
            }
            let _ = self.db.forget_peer(&id);
            self.inbox_forget(&id); // 1.6.0 offline: the player's session and cache
            self.coach.peers = self.db.coach_peers();
        self.coach.allowed = self.db.coaches_allowed();
        }
    }

    /// At least one coach is connected to my videos right now.
    pub(super) fn coach_watched(&self) -> bool {
        !self.coach.sessions.is_empty()
    }

    /// Bottom of the sidebar: the coaches connected to your videos, shown as a
    /// status (like the capture state), not as a collection.
    pub(super) fn coach_status(&mut self, ui: &mut Ui) {
        let c = p();
        let names: Vec<String> = self.coach.sessions.iter().map(|(_, n)| n.clone()).collect();
        if names.is_empty() {
            return;
        }
        let watching_live = self.live.as_ref().filter(|l| !l.waiting && l.role == live::Role::Player).map(|l| l.with.clone());
        let text = match (&watching_live, names.len()) {
            (Some(n), _) => trf("Live with {name}", &[("name", n)]),
            (None, 1) => trf("{name} can see your videos", &[("name", &names[0])]),
            (None, k) => trf("{k} coaches can see your videos", &[("k", &k)]),
        };
        ui.add_space(6.0);
        let resp = ui
            .horizontal(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(icf::EYE).size(12.0).color(if watching_live.is_some() { c.red } else { c.accent }));
                ui.label(RichText::new(util::truncate(&text, 30)).size(11.5).color(c.text2));
            })
            .response
            .interact(Sense::click())
            .on_hover_text(trf("{names}\nClick to manage access", &[("names", &names.join(", "))]))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            self.open_settings_at(SettingsTab::Coach);
        }
    }

    // ---------------------------------------------------------------- The player's library

    /// Library of the followed player: toolbar with the link status, then the
    /// grid or a placeholder depending on that status.
    pub(super) fn remote_library(&mut self, ui: &mut Ui, rows: Vec<VideoRow>) {
        let c = p();
        let Some(s) = self.coach.remote.clone() else {
            self.go_collection(Coll::All);
            return;
        };
        let status = s.status();
        let (mut disconnect, mut refresh, mut retry) = (false, false, false);
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::bold(self.coll_title(), 20.0));
                ui.add_space(8.0);
                let dot = match status {
                    Link::Connected => c.green,
                    _ if status.busy() => c.text3,
                    _ => c.red,
                };
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, dot);
                ui.label(theme::secondary(status.label(), 12.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Disconnect")).clicked() {
                        disconnect = true;
                    }
                    if status == Link::Connected {
                        if theme::icon_button(ui, ic::ARROW_CLOCKWISE, false, tr("Refresh the list")).clicked() {
                            refresh = true;
                        }
                        self.coaching_library_bar(ui, &s);
                        ui.add_space(4.0);
                        theme::search_field(ui, &mut self.search, 200.0);
                    } else if !status.busy() && theme::button(ui, Kind::Primary, None, tr("Retry")).clicked() {
                        retry = true;
                    }
                });
            });
        });
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());

        if disconnect {
            self.stop_following();
            return;
        }
        if refresh {
            s.refresh();
        }
        if retry {
            let id = s.id.clone();
            if let Err(e) = self.follow(&id) {
                self.toast(e, true);
            }
            return;
        }
        match status {
            // 1.6.0 offline: last library received, downloaded videos.
            _ if status != Link::Connected && s.offline() => self.offline_library(ui, &s, rows),
            Link::Connecting | Link::Waiting => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.add(egui::Spinner::new().size(22.0));
                    ui.add_space(10.0);
                    ui.label(theme::bold(status.label(), 15.0));
                    if status == Link::Waiting {
                        ui.add_space(4.0);
                        ui.label(theme::secondary(tr("The player must accept the request on their PC."), 12.0));
                    }
                });
            }
            Link::Connected if rows.is_empty() => {
                if self.search.is_empty() {
                    empty_state(ui, ic::FILM_STRIP, tr("No videos"), tr("This player has no videos yet."));
                } else {
                    empty_state(ui, ic::MAGNIFYING_GLASS, tr("No results"), tr("Try another name."));
                }
            }
            Link::Connected => {
                let rows = self.coaching_filter(&s, rows);
                if rows.is_empty() {
                    empty_state(ui, ic::HAND_WAVING, tr("Nothing to review"), tr("No pending review request."));
                } else {
                    self.grid(ui, &rows);
                }
            }
            _ => empty_state(
                ui,
                ic::WIFI_SLASH,
                &status.label(),
                &trf("The player must have {app} open and Coach mode enabled.", &[("app", &util::APP_NAME)]),
            ),
        }
    }

    // ---------------------------------------------------------------- Dialogs

    /// Draws at most one Coach dialog per frame, by priority: live session,
    /// coaching, access request, rename, follow a player.
    pub(super) fn coach_dialogs_ui(&mut self, ctx: &egui::Context) {
        if self.live_dialog_ui(ctx) || self.coaching_dialogs_ui(ctx) {
            return;
        }
        // Access requests are answered one at a time, oldest first.
        if let Some((id, name, mutual)) = self.coach.requests.first().cloned() {
            let mut decision = None;
            sheet(ctx, "coach-request", 400.0, |ui| {
                ui.horizontal(|ui| {
                    let heading = if mutual {
                        trf("{name} wants to share videos with you", &[("name", &name)])
                    } else {
                        trf("{name} wants to see your videos", &[("name", &name)])
                    };
                    ui.label(theme::bold(heading, 16.0));
                });
                ui.add_space(6.0);
                let desc = if mutual {
                    tr("Two-way sharing: they will see your videos and you will also be able to watch theirs.")
                } else {
                    tr("They will be able to watch them from their PC, without editing or downloading them.")
                };
                ui.label(theme::secondary(desc, 12.0));
                ui.add_space(4.0);
                ui.label(theme::secondary(trf("ID: {id}", &[("id", &short_code(&id))]), 11.0));
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, Kind::Primary, None, tr("Always accept")).clicked() {
                        decision = Some(Decision::Always);
                    }
                    if theme::button(ui, Kind::Secondary, None, tr("This time")).clicked() {
                        decision = Some(Decision::Once);
                    }
                    if theme::button(ui, Kind::Destructive, None, tr("Refuse")).clicked() {
                        decision = Some(Decision::Refuse);
                    }
                });
            });
            // Escape is the safe answer: refuse.
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(Decision::Refuse);
            }
            if let Some(d) = decision {
                host::decide(&id, d);
                self.coach.requests.retain(|(i, _, _)| *i != id);
            }
            return;
        }

        if let Some((id, mut text)) = self.coach.rename.take() {
            let (mut keep, mut save) = (true, false);
            sheet(ctx, "coach-rename", 380.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::bold(tr("Rename the player"), 16.0));
                });
                ui.add_space(6.0);
                ui.label(theme::secondary(tr("Only visible to you. Empty: their own nickname."), 12.0));
                ui.add_space(12.0);
                let edit = ui.add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY).char_limit(40).margin(vec2(8.0, 6.0)));
                if ui.memory(|m| m.focused().is_none()) {
                    edit.request_focus();
                }
                // A single-line field loses focus when Enter is pressed.
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, Kind::Primary, None, tr("Save")).clicked() {
                        save = true;
                    }
                    if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                        keep = false;
                    }
                });
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                keep = false;
            }
            if save {
                if let Err(e) = self.db.rename_peer(&id, &text) {
                    self.toast(trf("Could not rename: {e}", &[("e", &e)]), true);
                }
                self.coach.peers = self.db.coach_peers();
        self.coach.allowed = self.db.coaches_allowed();
            } else if keep {
                self.coach.rename = Some((id, text));
            }
            return;
        }

        let Some((mut text, mut mutual, error)) = self.coach.add.take() else { return };
        let c = p();
        let (mut keep, mut go) = (true, false);
        sheet(ctx, "coach-add", 420.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::bold(tr("Follow a player"), 16.0));
            });
            ui.add_space(6.0);
            ui.label(theme::secondary(tr("Paste the player's code (Settings › Coaching on their PC)."), 12.0));
            ui.add_space(12.0);
            let edit = ui.add(egui::TextEdit::singleline(&mut text).hint_text(tr("Player's code")).desired_width(f32::INFINITY).margin(vec2(8.0, 6.0)));
            if !edit.has_focus() && text.is_empty() {
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::text(tr("Two-way sharing"), 13.0));
                    ui.label(theme::secondary(tr("Also share my videos with them"), 11.5));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::toggle(ui, &mut mutual);
                });
            });
            if let Some(e) = &error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(!text.trim().is_empty(), |ui| {
                    if theme::button(ui, Kind::Primary, None, tr("Connect")).clicked() {
                        go = true;
                    }
                });
                if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                    keep = false;
                }
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if go && !text.trim().is_empty() {
            match self.follow_with(&text, mutual) {
                Ok(()) => {}
                // Keep the dialog open with the error under the field.
                Err(e) => self.coach.add = Some((text, mutual, Some(e))),
            }
        } else if keep {
            self.coach.add = Some((text, mutual, error));
        }
    }
}

/// Badge with the number of pending review requests, at the right of a
/// sidebar entry.
fn request_badge(ui: &Ui, row: Rect, n: usize) {
    let c = p();
    let g = ui.painter().layout_no_wrap(n.to_string(), FontId::new(11.0, theme::bold_family()), c.on_accent);
    // Pill at least as wide as it is tall, so a single digit gives a circle.
    let w = (g.size().x + 10.0).max(18.0);
    let chip = Rect::from_center_size(row.right_center() - vec2(10.0 + w / 2.0, 0.0), vec2(w, 18.0));
    ui.painter().rect_filled(chip, Rounding::same(9.0), c.accent);
    ui.painter().galley(chip.center() - g.size() / 2.0, g, c.on_accent);
}
