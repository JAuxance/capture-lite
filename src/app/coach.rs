//! Interface du mode Coach : réglages, demandes d'accès (joueur) et
//! bibliothèque d'un joueur suivi (coach).

use super::*;
use crate::remote::client::Status as Link;
use crate::remote::host::Decision;
use crate::remote::CoachEvent;

#[derive(Default)]
pub(super) struct CoachUi {
    /// Côté coach : joueur suivi.
    pub(super) remote: Option<Arc<client::Session>>,
    pub(super) videos: Vec<VideoRow>,
    pub(super) events: Vec<GameEvent>,
    last_status: Option<Link>,
    /// Côté joueur : demandes en attente (id, nom) et coachs connectés.
    requests: Vec<(String, String)>,
    sessions: Vec<(String, String)>,
    pub(super) allowed: Vec<(String, String)>,
    /// Joueurs déjà suivis (historique).
    peers: Vec<(String, String)>,
    pub(super) code: String,
    /// Fenêtre « Suivre un joueur » : code saisi et erreur éventuelle.
    add: Option<(String, Option<String>)>,
    /// Fenêtre « Renommer » : (id du joueur, nom saisi).
    rename: Option<(String, String)>,
    confirm_reset: bool,
}

/// Ce que la section Réglages affiche.
pub(super) struct SettingsInfo {
    pub(super) code: String,
    sessions: Vec<(String, String)>,
    allowed: Vec<(String, String)>,
    confirm_reset: bool,
}

pub(super) enum Action {
    Copy,
    AskReset,
    Reset,
    CancelReset,
    Disconnect(String),
    Revoke(String),
}

fn short_code(code: &str) -> String {
    if code.len() > 16 {
        format!("{}…{}", &code[..8], &code[code.len() - 6..])
    } else {
        code.to_string()
    }
}

/// Section « Coaching » des réglages. Les actions sont appliquées après coup.
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, info: &SettingsInfo, width: f32) -> Vec<Action> {
    let mut out = Vec::new();
    let footer = format!(
        "Le coach regarde tes vidéos depuis son {}, en lecture seule, sans les télécharger. Ton PC doit rester allumé avec {} ouvert.",
        util::APP_NAME,
        util::APP_NAME
    );
    theme::group(ui, "Coaching", Some(&footer), width, |g| {
        g.row("Autoriser un coach à voir mes vidéos", Some("Tu acceptes chaque nouveau coach"), |ui| {
            theme::toggle(ui, &mut d.coach_enabled);
        });
        g.row("Nom affiché", None, |ui| {
            ui.add(egui::TextEdit::singleline(&mut d.display_name).hint_text("Ton pseudo").desired_width(180.0).char_limit(40));
        });
        if d.coach_enabled {
            g.row("Mettre en pause pendant mes parties", Some("La lecture du coach coûte très peu au jeu, mais utilise ton débit montant"), |ui| {
                theme::toggle(ui, &mut d.coach_pause_in_game);
            });
            let sub = short_code(&info.code);
            g.row("Mon code", Some(&sub), |ui| {
                if info.confirm_reset {
                    if theme::button(ui, Kind::Destructive, None, "Confirmer").clicked() {
                        out.push(Action::Reset);
                    }
                    if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                        out.push(Action::CancelReset);
                    }
                } else {
                    if theme::button(ui, Kind::Secondary, None, "Changer").on_hover_text("Nouveau code : l'ancien et les coachs autorisés ne marchent plus").clicked() {
                        out.push(Action::AskReset);
                    }
                    if theme::button(ui, Kind::Primary, Some(ic::COPY), "Copier").clicked() {
                        out.push(Action::Copy);
                    }
                }
            });
        }
        for (id, name) in &info.sessions {
            g.row(name, Some("Regarde tes vidéos"), |ui| {
                if theme::button(ui, Kind::Destructive, None, "Déconnecter").clicked() {
                    out.push(Action::Disconnect(id.clone()));
                }
            });
        }
        for (id, name) in &info.allowed {
            g.row(name, Some("Toujours accepté"), |ui| {
                if theme::button(ui, Kind::Secondary, None, "Retirer").clicked() {
                    out.push(Action::Revoke(id.clone()));
                }
            });
        }
    });
    out
}

/// Fenêtre modale centrée sur un voile (même style que le lien de stats).
pub(super) fn sheet(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    let c = p();
    egui::Area::new(egui::Id::new((id, "veil"))).order(egui::Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
        let r = ctx.screen_rect();
        ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha(110));
        ui.allocate_rect(r, Sense::click());
    });
    egui::Area::new(egui::Id::new((id, "sheet"))).order(egui::Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
        egui::Frame::none()
            .fill(if theme::is_dark() { Color32::from_rgb(0x2C, 0x2C, 0x2E) } else { Color32::WHITE })
            .rounding(Rounding::same(14.0))
            .stroke(Stroke::new(0.5_f32, c.separator))
            .shadow(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 40.0, spread: 0.0, color: c.shadow })
            .inner_margin(Margin::same(20.0))
            .show(ui, |ui| {
                ui.set_width(width);
                add(ui);
            });
    });
}

impl App {
    pub(super) fn events_for(&self, v: &VideoRow) -> &[GameEvent] {
        if is_remote(v) {
            &self.coach.events
        } else {
            &self.events
        }
    }

    pub(super) fn coll_title(&self) -> String {
        match (&self.coll, &self.coach.remote) {
            (Coll::Remote, Some(s)) => self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone()),
            (c, _) => c.title(),
        }
    }

    /// Nom affiché d'un joueur suivi (celui choisi par le coach s'il y en a un).
    fn peer_name(&self, id: &str) -> Option<String> {
        self.coach.peers.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone())
    }

    fn my_name(&self) -> String {
        let n = self.settings.display_name.trim();
        if n.is_empty() { util::APP_NAME.into() } else { n.to_string() }
    }

    pub(super) fn notify(&self) -> remote::Notify {
        remote::Notify(self.shared.lock().unwrap().events_tx())
    }

    pub(super) fn coach_init(&mut self) {
        self.coach.peers = self.db.coach_peers();
        self.coach.allowed = self.db.coaches_allowed();
        self.coach.code = remote::my_code();
        self.coach_configure();
        self.coaching_reload();
    }

    /// Au moins un coach est toujours accepté (demande de review possible).
    pub(super) fn has_allowed_coach(&self) -> bool {
        !self.coach.allowed.is_empty()
    }

    /// Nom affiché du joueur suivi.
    pub(super) fn remote_name(&self) -> String {
        match &self.coach.remote {
            Some(s) => self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone()),
            None => "Joueur".into(),
        }
    }

    /// Mon nom pour les notes écrites ici.
    pub(super) fn author_name(&self) -> String {
        self.my_name()
    }

    pub(super) fn coach_configure(&mut self) {
        host::configure(self.notify(), self.settings.coach_enabled, &self.my_name());
        host::set_pause_in_game(self.settings.coach_pause_in_game);
    }

    pub(super) fn coach_event(&mut self, ev: CoachEvent) {
        match ev {
            CoachEvent::Request { id, name } => {
                if !self.coach.requests.iter().any(|(i, _)| *i == id) {
                    self.coach.requests.push((id, name));
                }
                // Fenêtre en arrière-plan : on la montre, sauf pendant une partie
                // (la demande attend alors la fin de la partie ou expire).
                if !window::is_visible() && !window::hidden_for_game() {
                    window::show();
                }
            }
            CoachEvent::RequestClosed { id } => {
                self.coach.requests.retain(|(i, _)| *i != id);
                self.live_request_closed(&id);
            }
            CoachEvent::ReviewChanged { video, by, done } => {
                self.reviews = self.db.reviews();
                self.coaching_reload(); // la demande de review est close
                if done {
                    let title = self.videos.iter().find(|v| v.uuid == video).map(|v| self.title_of(v)).unwrap_or_default();
                    self.toast(format!("{by} a terminé l'analyse de « {title} »"), false);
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
                // Une seule notification par vidéo et par session.
                let watching = self.live.as_ref().is_some_and(|l| l.uuid == video);
                if let Some(name) = by.filter(|_| !watching) {
                    if self.ann.notified.insert(video.clone()) {
                        let title = self.videos.iter().find(|v| v.uuid == video).map(|v| self.title_of(v)).unwrap_or_default();
                        self.toast(format!("{name} annote « {title} »"), false);
                    }
                }
            }
        }
    }

    fn remote_changed(&mut self) {
        let Some(s) = self.coach.remote.clone() else { return };
        let status = s.status();
        self.coach.videos = s.rows();
        self.coach.events = s.events();
        self.coach.peers = self.db.coach_peers();
        if self.player_video.as_ref().is_some_and(is_remote) {
            // Vidéo mise à la corbeille par le joueur : on ne la montre plus.
            let gone = status == Link::Connected
                && self.player_video.as_ref().is_some_and(|v| !self.coach.videos.iter().any(|r| r.uuid == v.uuid));
            if gone {
                self.close_player();
                self.toast("Le joueur a retiré cette vidéo".into(), false);
            } else {
                self.load_annotations();
                if let Some(uuid) = self.player_video.as_ref().map(|v| v.uuid.clone()) {
                    self.notes_changed(&uuid);
                }
            }
        }
        if self.coach.last_status.as_ref() == Some(&status) {
            return;
        }
        self.coach.last_status = Some(status.clone());
        if matches!(status, Link::Connected | Link::Connecting | Link::Waiting) {
            return;
        }
        // 1.6.0 offline : une vidéo téléchargée continue sans le joueur.
        if self.player_video.as_ref().is_some_and(|v| is_remote(v) && !self.offline_playable(v)) {
            self.close_player();
        }
        // 1.6.0 offline : reconnexions automatiques sans message.
        if (self.coll != Coll::Remote || self.view != View::Library) && !self.inbox_quiet(&s.id) {
            let name = self.peer_name(&s.id).unwrap_or_else(|| s.name.lock().unwrap().clone());
            self.toast(format!("{name} : {}", status.label()), true);
        }
    }

    /// Suit le joueur dont on a le code (ou se reconnecte à lui).
    pub(super) fn follow(&mut self, code: &str) -> Result<(), String> { // 1.6.0 offline : appelé par la boîte
        let id = remote::parse_code(code).map(|k| remote::id_string(&k)).ok_or("Code invalide")?;
        if let Some(s) = &self.coach.remote {
            if s.id == id && !matches!(s.status(), Link::Lost | Link::Failed(_) | Link::Refused | Link::NoAnswer) {
                self.go_collection(Coll::Remote);
                return Ok(());
            }
        }
        // Session déjà ouverte par la boîte des élèves (téléchargements) : reprise.
        let s = match self.inbox_take_session(&id) {
            Some(s) => s,
            None => client::connect(code, self.my_name(), self.notify())?,
        };
        self.drop_remote();
        self.coach.remote = Some(s);
        self.search.clear();
        self.go_collection(Coll::Remote);
        Ok(())
    }

    fn drop_remote(&mut self) {
        if let Some(s) = self.coach.remote.take() {
            // La boîte des élèves peut la garder (téléchargements en cours).
            self.inbox_release_session(s);
        }
        if self.player_video.as_ref().is_some_and(is_remote) {
            self.close_player();
        }
        self.coach.videos.clear();
        self.coach.events.clear();
        self.coach.last_status = None;
        self.thumbs.retain(|k, _| !k.starts_with("r:"));
    }

    fn stop_following(&mut self) {
        self.drop_remote();
        self.go_collection(Coll::All);
    }

    pub(super) fn coach_settings_info(&self) -> SettingsInfo {
        SettingsInfo {
            code: self.coach.code.clone(),
            sessions: self.coach.sessions.clone(),
            allowed: self.coach.allowed.clone(),
            confirm_reset: self.coach.confirm_reset,
        }
    }

    pub(super) fn coach_apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Copy => {
                    self.ctx.copy_text(self.coach.code.clone());
                    self.toast("Code copié : envoie-le à ton coach".into(), false);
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
                        // Nouvelle identité : l'endpoint repart avec elle.
                        std::thread::spawn(|| {
                            let _ = remote::endpoint();
                        });
                    }
                    self.toast("Nouveau code créé. L'ancien ne fonctionne plus.".into(), false);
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

    // ---------------------------------------------------------------- Barre latérale

    /// « Mes coachs » : qui suit tes vidéos (accepté pour toujours, ou
    /// connecté en ce moment), avec un point vert quand il regarde.
    fn my_coaches_sidebar(&mut self, ui: &mut Ui) {
        if !self.settings.coach_enabled {
            return;
        }
        let mut list: Vec<(String, String, bool, bool)> = self.coach.sessions.iter().map(|(id, n)| (id.clone(), n.clone(), true, false)).collect();
        for (id, name) in &self.coach.allowed {
            match list.iter_mut().find(|(i, ..)| i == id) {
                Some(e) => e.3 = true,
                None => list.push((id.clone(), name.clone(), false, true)),
            }
        }
        if list.is_empty() {
            return;
        }
        let c = p();
        ui.add_space(12.0);
        side_header(ui, "Mes coachs");
        let mut actions = vec![];
        let mut settings = false;
        for (id, name, online, allowed) in list {
            let resp = side_item(ui, ic::CHALKBOARD_TEACHER, &name, None, false);
            let dot = if online { c.green } else { c.text3 };
            ui.painter().circle_filled(resp.rect.right_center() - vec2(14.0, 0.0), 3.5, dot);
            let tip = if online { "Regarde tes vidéos en ce moment" } else { "Toujours accepté · pas connecté" };
            let resp = resp.on_hover_text(tip);
            if resp.clicked() {
                settings = true;
            }
            resp.context_menu(|ui| {
                if online && ui.button("Déconnecter").clicked() {
                    actions.push(Action::Disconnect(id.clone()));
                    ui.close_menu();
                }
                if allowed && ui.button("Retirer ce coach").clicked() {
                    actions.push(Action::Revoke(id.clone()));
                    ui.close_menu();
                }
            });
        }
        self.coach_apply(actions);
        if settings {
            self.open_settings();
        }
    }

    pub(super) fn coach_sidebar(&mut self, ui: &mut Ui) {
        self.my_coaches_sidebar(ui);
        ui.add_space(12.0);
        side_header(ui, "Joueurs suivis");
        let current = self.coach.remote.as_ref().map(|s| s.id.clone());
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
                resp.on_hover_text(if asks > 1 { format!("{asks} demandes de review") } else { "1 demande de review".into() })
            } else {
                resp
            };
            if resp.clicked() {
                open = Some(id.clone());
            }
            let following = current.as_deref() == Some(id.as_str());
            resp.context_menu(|ui| {
                if following && ui.button("Fiche du joueur").clicked() {
                    profile = true;
                    ui.close_menu();
                }
                if ui.button("Renommer…").clicked() {
                    rename = Some((id.clone(), name.clone()));
                    ui.close_menu();
                }
                if ui.button("Oublier ce joueur").clicked() {
                    forget = Some(id.clone());
                    ui.close_menu();
                }
            });
        }
        if side_item(ui, ic::PLUS, "Suivre un joueur", None, false).clicked() {
            self.coach.add = Some((String::new(), None));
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
            self.inbox_forget(&id); // 1.6.0 offline : session et cache du joueur
            self.coach.peers = self.db.coach_peers();
        }
    }

    pub(super) fn coach_watched(&self) -> bool {
        !self.coach.sessions.is_empty()
    }

    /// Bas de la barre latérale : les coachs connectés à tes vidéos, comme un
    /// état (au même titre que la capture), pas comme une collection.
    pub(super) fn coach_status(&mut self, ui: &mut Ui) {
        let c = p();
        let names: Vec<String> = self.coach.sessions.iter().map(|(_, n)| n.clone()).collect();
        if names.is_empty() {
            return;
        }
        let watching_live = self.live.as_ref().filter(|l| !l.waiting && l.role == live::Role::Player).map(|l| l.with.clone());
        let text = match (&watching_live, names.len()) {
            (Some(n), _) => format!("En direct avec {n}"),
            (None, 1) => format!("{} voit tes vidéos", names[0]),
            (None, k) => format!("{k} coachs voient tes vidéos"),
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
            .on_hover_text(format!("{}\nClique pour gérer l'accès", names.join(", ")))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            self.open_settings();
        }
    }

    // ---------------------------------------------------------------- Bibliothèque du joueur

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
                    if theme::button(ui, Kind::Secondary, None, "Déconnecter").clicked() {
                        disconnect = true;
                    }
                    if status == Link::Connected {
                        if theme::icon_button(ui, ic::ARROW_CLOCKWISE, false, "Actualiser la liste").clicked() {
                            refresh = true;
                        }
                        self.coaching_library_bar(ui, &s);
                        ui.add_space(4.0);
                        theme::search_field(ui, &mut self.search, 200.0);
                    } else if !status.busy() && theme::button(ui, Kind::Primary, None, "Réessayer").clicked() {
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
            // 1.6.0 offline : dernière bibliothèque reçue, vidéos téléchargées.
            _ if status != Link::Connected && s.offline() => self.offline_library(ui, &s, rows),
            Link::Connecting | Link::Waiting => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.add(egui::Spinner::new().size(22.0));
                    ui.add_space(10.0);
                    ui.label(theme::bold(status.label(), 15.0));
                    if status == Link::Waiting {
                        ui.add_space(4.0);
                        ui.label(theme::secondary("Le joueur doit accepter la demande sur son PC.", 12.0));
                    }
                });
            }
            Link::Connected if rows.is_empty() => {
                if self.search.is_empty() {
                    empty_state(ui, ic::FILM_STRIP, "Aucune vidéo", "Ce joueur n'a pas encore de vidéo.");
                } else {
                    empty_state(ui, ic::MAGNIFYING_GLASS, "Aucun résultat", "Essaie un autre nom.");
                }
            }
            Link::Connected => {
                let rows = self.coaching_filter(&s, rows);
                if rows.is_empty() {
                    empty_state(ui, ic::HAND_WAVING, "Rien à analyser", "Aucune demande de review en attente.");
                } else {
                    self.grid(ui, &rows);
                }
            }
            _ => empty_state(
                ui,
                ic::WIFI_SLASH,
                &status.label(),
                &format!("Le joueur doit avoir {} ouvert et le mode Coach activé.", util::APP_NAME),
            ),
        }
    }

    // ---------------------------------------------------------------- Fenêtres

    pub(super) fn coach_dialogs_ui(&mut self, ctx: &egui::Context) {
        if self.live_dialog_ui(ctx) || self.coaching_dialogs_ui(ctx) {
            return;
        }
        if let Some((id, name)) = self.coach.requests.first().cloned() {
            let c = p();
            let mut decision = None;
            sheet(ctx, "coach-request", 400.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::EYE).size(20.0).color(c.accent));
                    ui.label(theme::bold(format!("{name} veut voir tes vidéos"), 16.0));
                });
                ui.add_space(6.0);
                ui.label(theme::secondary("Il pourra les regarder depuis son PC, sans les modifier ni les télécharger.", 12.0));
                ui.add_space(4.0);
                ui.label(theme::secondary(format!("Identifiant : {}", short_code(&id)), 11.0));
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, Kind::Primary, None, "Toujours accepter").clicked() {
                        decision = Some(Decision::Always);
                    }
                    if theme::button(ui, Kind::Secondary, None, "Cette fois").clicked() {
                        decision = Some(Decision::Once);
                    }
                    if theme::button(ui, Kind::Destructive, None, "Refuser").clicked() {
                        decision = Some(Decision::Refuse);
                    }
                });
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(Decision::Refuse);
            }
            if let Some(d) = decision {
                host::decide(&id, d);
                self.coach.requests.retain(|(i, _)| *i != id);
            }
            return;
        }

        if let Some((id, mut text)) = self.coach.rename.take() {
            let c = p();
            let (mut keep, mut save) = (true, false);
            sheet(ctx, "coach-rename", 380.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::PENCIL_SIMPLE).size(20.0).color(c.accent));
                    ui.label(theme::bold("Renommer le joueur", 16.0));
                });
                ui.add_space(6.0);
                ui.label(theme::secondary("Visible seulement chez toi. Vide : son propre pseudo.", 12.0));
                ui.add_space(12.0);
                let edit = ui.add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY).char_limit(40).margin(vec2(8.0, 6.0)));
                if ui.memory(|m| m.focused().is_none()) {
                    edit.request_focus();
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, Kind::Primary, None, "Enregistrer").clicked() {
                        save = true;
                    }
                    if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                        keep = false;
                    }
                });
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                keep = false;
            }
            if save {
                if let Err(e) = self.db.rename_peer(&id, &text) {
                    self.toast(format!("Renommage impossible : {e}"), true);
                }
                self.coach.peers = self.db.coach_peers();
            } else if keep {
                self.coach.rename = Some((id, text));
            }
            return;
        }

        let Some((mut text, error)) = self.coach.add.take() else { return };
        let c = p();
        let (mut keep, mut go) = (true, false);
        sheet(ctx, "coach-add", 420.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::USER_PLUS).size(20.0).color(c.accent));
                ui.label(theme::bold("Suivre un joueur", 16.0));
            });
            ui.add_space(6.0);
            ui.label(theme::secondary("Colle le code du joueur (Réglages › Coaching sur son PC).", 12.0));
            ui.add_space(12.0);
            let edit = ui.add(egui::TextEdit::singleline(&mut text).hint_text("Code du joueur").desired_width(f32::INFINITY).margin(vec2(8.0, 6.0)));
            if !edit.has_focus() && text.is_empty() {
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if let Some(e) = &error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(!text.trim().is_empty(), |ui| {
                    if theme::button(ui, Kind::Primary, None, "Se connecter").clicked() {
                        go = true;
                    }
                });
                if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                    keep = false;
                }
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if go && !text.trim().is_empty() {
            match self.follow(&text) {
                Ok(()) => {}
                Err(e) => self.coach.add = Some((text, Some(e))),
            }
        } else if keep {
            self.coach.add = Some((text, error));
        }
    }
}

/// Pastille des demandes de review en attente, à droite d'une entrée de la
/// barre latérale.
fn request_badge(ui: &Ui, row: Rect, n: usize) {
    let c = p();
    let g = ui.painter().layout_no_wrap(n.to_string(), FontId::new(11.0, theme::bold_family()), Color32::WHITE);
    let w = (g.size().x + 10.0).max(18.0);
    let chip = Rect::from_center_size(row.right_center() - vec2(10.0 + w / 2.0, 0.0), vec2(w, 18.0));
    ui.painter().rect_filled(chip, Rounding::same(9.0), c.accent);
    ui.painter().galley(chip.center() - g.size() / 2.0, g, Color32::WHITE);
}
